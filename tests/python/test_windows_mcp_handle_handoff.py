"""Windows MCP stdio and explicitly inherited broker-process capability."""

import csv
import json
import os
from pathlib import Path
import queue
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
import uuid


@unittest.skipUnless(sys.platform == "win32", "Windows process handles required")
class McpHandleHandoff(unittest.TestCase):
    def setUp(self):
        import _winapi

        self.winapi = _winapi
        self.root = Path(__file__).resolve().parents[2]
        target = Path(os.environ.get("CARGO_TARGET_DIR", self.root / "target"))
        if not target.is_absolute():
            target = self.root / target
        self.bin_dir = target / "debug"
        self.launcher = self.root / "scripts" / "windows" / "launch-mcp-with-broker.py"
        self.mcp = self.bin_dir / "semwright-mcp.exe"
        self.daemon = self.bin_dir / "semwrightd.exe"
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.processes = []
        self.addCleanup(self.stop_processes)
        self.sid = next(csv.reader([subprocess.check_output(
            ["whoami", "/user", "/fo", "csv", "/nh"], text=True
        ).strip()]))[-1]

    def stop_processes(self):
        for process in reversed(self.processes):
            if process.stdin is not None and not process.stdin.closed:
                process.stdin.close()
            if process.stdin is not None and process.poll() is None:
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
            if process.poll() is None:
                process.kill()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
            for stream in (process.stdin, process.stdout, process.stderr):
                if stream is not None and not stream.closed:
                    stream.close()

    def broker(self, name):
        data = Path(self.temp.name) / name
        data.mkdir()
        subprocess.run(
            ["icacls", str(data), "/inheritance:r", "/grant:r",
             f"*{self.sid}:(OI)(CI)F", "/grant:r", "*S-1-5-18:(OI)(CI)F"],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        pipe = rf"\\.\pipe\semwright-test-mcp-handoff-{uuid.uuid4()}"
        env = os.environ.copy()
        env.pop("SEMWRIGHT_BROKER_PROCESS_HANDLE", None)
        env["SEMWRIGHT_DATA_DIR"] = str(data)
        process = subprocess.Popen(
            [str(self.daemon), "--fake", "--socket", pipe], env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, close_fds=True,
        )
        self.processes.append(process)
        return process, pipe

    def wrapper(self, broker, pipe):
        current = self.winapi.GetCurrentProcess()
        inherited = self.winapi.DuplicateHandle(
            current, int(broker._handle), current, 0x00100000 | 0x1000, True, 0
        )
        try:
            startup = subprocess.STARTUPINFO()
            startup.lpAttributeList = {"handle_list": [inherited]}
            env = os.environ.copy()
            env["SEMWRIGHT_BROKER_PROCESS_HANDLE"] = format(inherited, "x")
            process = subprocess.Popen(
                [sys.executable, str(self.launcher), "--mcp", str(self.mcp), "--socket", pipe],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env=env, startupinfo=startup, close_fds=True, bufsize=0,
            )
            self.processes.append(process)
            return process
        finally:
            self.winapi.CloseHandle(inherited)

    def start_reader(self, process):
        lines = queue.Queue()

        def read_output():
            while True:
                line = process.stdout.readline(1_048_577)
                lines.put(line)
                if not line:
                    return

        threading.Thread(target=read_output, daemon=True).start()
        return lines

    def send(self, process, message):
        process.stdin.write(json.dumps(message, separators=(",", ":")).encode() + b"\n")
        process.stdin.flush()

    def rpc(self, process, lines, request_id, method, params):
        self.send(process, {"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        for _ in range(20):
            try:
                line = lines.get(timeout=15)
            except queue.Empty:
                self.fail("MCP response timed out")
            if not line:
                detail = process.stderr.read().decode(errors="replace") if process.poll() is not None else ""
                self.fail(f"MCP stdout closed before response: {detail}")
            self.assertLessEqual(len(line), 1_048_576)
            response = json.loads(line)
            if response.get("id") == request_id:
                self.assertNotIn("error", response)
                return response["result"]
        self.fail("MCP response ID was not received")

    def initialize(self, process):
        lines = self.start_reader(process)
        result = self.rpc(process, lines, 1, "initialize", {
            "protocolVersion": "2025-11-25", "capabilities": {},
            "clientInfo": {"name": "stdio-handoff-fixture", "version": "1"},
        })
        self.assertEqual(result["serverInfo"]["name"], "semwright")
        self.send(process, {"jsonrpc": "2.0", "method": "notifications/initialized"})
        return lines

    def test_real_broker_handle_survives_launcher_and_mcp_stdio(self):
        daemon, pipe = self.broker("real")
        process = self.wrapper(daemon, pipe)
        lines = self.initialize(process)
        for request_id in (2, 3):
            result = self.rpc(process, lines, request_id, "tools/call", {
                "name": "semwright_doctor", "arguments": {},
            })
            self.assertTrue(result["structuredContent"]["ok"], result)
        self.assertIsNone(daemon.poll(), "trusted broker must remain alive")

    def test_different_broker_is_denied_through_real_mcp(self):
        trusted, _ = self.broker("trusted")
        other, other_pipe = self.broker("other")
        process = self.wrapper(trusted, other_pipe)
        lines = self.initialize(process)
        result = self.rpc(process, lines, 2, "tools/call", {
            "name": "semwright_doctor", "arguments": {},
        })
        self.assertFalse(result["structuredContent"]["ok"], result)
        self.assertEqual(result["structuredContent"]["error"]["code"], "PermissionDenied")
        self.assertIsNone(trusted.poll())
        self.assertIsNone(other.poll())

    def test_missing_authority_fails_without_writing_mcp_stdout(self):
        env = os.environ.copy()
        env.pop("SEMWRIGHT_BROKER_PROCESS_HANDLE", None)
        result = subprocess.run(
            [sys.executable, str(self.launcher), "--mcp", str(self.mcp),
             "--socket", r"\\.\pipe\semwright-test-missing-authority"],
            input=b"", stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=env, timeout=15, check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"trusted broker process handle", result.stderr.lower())

    def test_malformed_authority_fails_without_writing_mcp_stdout(self):
        for value in ("not-hex", "0", "f" * (2 * struct.calcsize("P"))):
            with self.subTest(value=value):
                env = os.environ.copy()
                env["SEMWRIGHT_BROKER_PROCESS_HANDLE"] = value
                result = subprocess.run(
                    [sys.executable, str(self.launcher), "--mcp", str(self.mcp),
                     "--socket", r"\\.\pipe\semwright-test-invalid-authority"],
                    input=b"", stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                    env=env, timeout=15, check=False,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")
                self.assertIn(b"trusted broker process handle", result.stderr.lower())

    def test_terminated_broker_handle_is_refused_before_mcp_stdio(self):
        daemon, pipe = self.broker("terminated")
        daemon.terminate()
        daemon.wait(timeout=10)
        process = self.wrapper(daemon, pipe)
        stdout, stderr = process.communicate(input=b"", timeout=15)
        self.assertNotEqual(process.returncode, 0)
        self.assertEqual(stdout, b"")
        self.assertIn(b"no longer live", stderr.lower())

    def test_broker_exit_stops_mcp_even_while_host_keeps_stdin_open(self):
        daemon, pipe = self.broker("broker-exit")
        process = self.wrapper(daemon, pipe)
        lines = self.initialize(process)
        result = self.rpc(process, lines, 2, "tools/call", {
            "name": "semwright_doctor", "arguments": {},
        })
        self.assertTrue(result["structuredContent"]["ok"], result)
        daemon.terminate()
        daemon.wait(timeout=10)
        try:
            code = process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            self.fail("MCP launcher did not stop after its broker exited")
        self.assertNotEqual(code, 0)
        for _ in range(20):
            try:
                line = lines.get(timeout=5)
            except queue.Empty:
                self.fail("an MCP descendant still holds stdout open")
            if not line:
                break
        else:
            self.fail("MCP stdout did not close after broker exit")

    def test_abrupt_launcher_exit_does_not_leave_mcp_stdout_open(self):
        daemon, pipe = self.broker("launcher-exit")
        process = self.wrapper(daemon, pipe)
        lines = self.initialize(process)
        result = self.rpc(process, lines, 2, "tools/call", {
            "name": "semwright_doctor", "arguments": {},
        })
        self.assertTrue(result["structuredContent"]["ok"], result)
        process.kill()
        process.wait(timeout=10)
        self.assertIsNone(daemon.poll(), "launcher must not own or terminate the broker")
        for _ in range(20):
            try:
                line = lines.get(timeout=5)
            except queue.Empty:
                self.fail("an MCP descendant still holds stdout open after launcher exit")
            if not line:
                break
        else:
            self.fail("MCP stdout did not close after launcher exit")


if __name__ == "__main__":
    unittest.main()
