"""Owner-scoped broker supervision with real MCP stdio and no replacement."""

import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import queue
import subprocess
import sys
import time
import unittest
import uuid

import tests.python.test_windows_mcp_handle_handoff as mcp_fixture


@unittest.skipUnless(sys.platform == "win32", "Windows process handles required")
class BrokerSupervisor(unittest.TestCase):
    setUp = mcp_fixture.McpHandleHandoff.setUp
    stop_processes = mcp_fixture.McpHandleHandoff.stop_processes
    broker = mcp_fixture.McpHandleHandoff.broker
    start_reader = mcp_fixture.McpHandleHandoff.start_reader
    send = mcp_fixture.McpHandleHandoff.send
    rpc = mcp_fixture.McpHandleHandoff.rpc
    initialize = mcp_fixture.McpHandleHandoff.initialize

    def private_root(self, name):
        path = Path(self.temp.name) / name
        path.mkdir()
        subprocess.run(
            ["icacls", str(path), "/inheritance:r", "/grant:r",
             f"*{self.sid}:(OI)(CI)F", "/grant:r", "*S-1-5-18:(OI)(CI)F"],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        return path

    def supervisor(self, pipe, data):
        env = os.environ.copy()
        env.pop("SEMWRIGHT_BROKER_PROCESS_HANDLE", None)
        if data is None:
            env.pop("SEMWRIGHT_DATA_DIR", None)
        else:
            env["SEMWRIGHT_DATA_DIR"] = str(data)
        command = [sys.executable, str(self.root / "scripts" / "windows" / "supervise-mcp-broker.py"),
                   "--daemon", str(self.daemon), "--mcp", str(self.mcp),
                   "--socket", pipe, "--fake"]
        process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=env, close_fds=True, bufsize=0,
        )
        self.processes.append(process)
        return process

    def broker_process_handle(self, pipe):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.WaitNamedPipeW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD]
        kernel.WaitNamedPipeW.restype = wintypes.BOOL
        kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                                      wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
        kernel.CreateFileW.restype = wintypes.HANDLE
        kernel.GetNamedPipeServerProcessId.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.ULONG)]
        kernel.GetNamedPipeServerProcessId.restype = wintypes.BOOL
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        kernel.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
        kernel.TerminateProcess.restype = wintypes.BOOL
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel.CloseHandle.restype = wintypes.BOOL
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if kernel.WaitNamedPipeW(pipe, 100):
                break
            time.sleep(0.03)
        else:
            self.fail("fixture broker pipe was not ready")
        connected = kernel.CreateFileW(pipe, 0xC0000000, 0, None, 3, 0, None)
        self.assertNotEqual(connected, ctypes.c_void_p(-1).value, "pipe open failed")
        try:
            pid = wintypes.ULONG()
            self.assertTrue(kernel.GetNamedPipeServerProcessId(connected, ctypes.byref(pid)))
            process = kernel.OpenProcess(0x00100000 | 0x1000 | 1, False, pid.value)
            self.assertTrue(process, "broker process handle unavailable")
        finally:
            kernel.CloseHandle(connected)
        def cleanup_owned_fixture():
            try:
                if kernel.WaitForSingleObject(process, 0) == 258:
                    kernel.TerminateProcess(process, 1)
                    kernel.WaitForSingleObject(process, 5000)
            finally:
                kernel.CloseHandle(process)

        self.addCleanup(cleanup_owned_fixture)
        return kernel, process, pid.value

    def test_supervisor_forwards_real_mcp_and_stops_only_its_broker(self):
        pipe = rf"\\.\pipe\semwright-test-supervisor-{uuid.uuid4()}"
        process = self.supervisor(pipe, self.private_root("supervised"))
        lines = self.initialize(process)
        result = self.rpc(process, lines, 2, "tools/call", {"name": "semwright_doctor", "arguments": {}})
        self.assertTrue(result["structuredContent"]["ok"], result)
        kernel, broker_handle, _ = self.broker_process_handle(pipe)
        kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        process.stdin.close()
        self.assertEqual(process.wait(timeout=15), 0)
        self.assertEqual(kernel.WaitForSingleObject(broker_handle, 5000), 0,
                         "the exact broker owned by the supervisor must stop")

    def test_existing_broker_is_not_replaced_or_modified(self):
        existing, pipe = self.broker("existing")
        _, _, original_pid = self.broker_process_handle(pipe)
        self.assertEqual(original_pid, existing.pid)
        data = self.private_root("unused")
        process = self.supervisor(pipe, data)
        stdout, stderr = process.communicate(input=b"", timeout=15)
        self.assertNotEqual(process.returncode, 0)
        self.assertEqual(stdout, b"")
        self.assertIn(b"pipe already exists", stderr.lower())
        self.assertIsNone(existing.poll(), "existing broker must remain running")
        self.assertFalse(any((data / child).exists() for child in ("runtime", "state", "config", "cache")))
        _, _, after_pid = self.broker_process_handle(pipe)
        self.assertEqual(after_pid, original_pid)

    def test_second_supervisor_does_not_start_another_broker(self):
        pipe = rf"\\.\pipe\semwright-test-supervisor-{uuid.uuid4()}"
        first = self.supervisor(pipe, self.private_root("first"))
        lines = self.initialize(first)
        result = self.rpc(first, lines, 2, "tools/call", {"name": "semwright_doctor", "arguments": {}})
        self.assertTrue(result["structuredContent"]["ok"], result)
        _, _, original_pid = self.broker_process_handle(pipe)
        second_data = self.private_root("second")
        second = self.supervisor(pipe, second_data)
        stdout, stderr = second.communicate(input=b"", timeout=15)
        self.assertNotEqual(second.returncode, 0)
        self.assertEqual(stdout, b"")
        self.assertIn(b"another supervisor", stderr.lower())
        self.assertFalse(any((second_data / child).exists() for child in ("runtime", "state", "config", "cache")))
        result = self.rpc(first, lines, 3, "tools/call", {"name": "semwright_doctor", "arguments": {}})
        self.assertTrue(result["structuredContent"]["ok"], result)
        _, _, after_pid = self.broker_process_handle(pipe)
        self.assertEqual(after_pid, original_pid)

    def test_missing_data_root_is_refused_without_mcp_stdout(self):
        pipe = rf"\\.\pipe\semwright-test-supervisor-{uuid.uuid4()}"
        process = self.supervisor(pipe, None)
        stdout, stderr = process.communicate(input=b"", timeout=15)
        self.assertNotEqual(process.returncode, 0)
        self.assertEqual(stdout, b"")
        self.assertIn(b"semwright_data_dir", stderr.lower())

    def test_abrupt_supervisor_exit_stops_its_broker_and_mcp(self):
        pipe = rf"\\.\pipe\semwright-test-supervisor-{uuid.uuid4()}"
        process = self.supervisor(pipe, self.private_root("abrupt"))
        lines = self.initialize(process)
        result = self.rpc(process, lines, 2, "tools/call", {"name": "semwright_doctor", "arguments": {}})
        self.assertTrue(result["structuredContent"]["ok"], result)
        kernel, broker_handle, _ = self.broker_process_handle(pipe)
        kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
        kernel.WaitForSingleObject.restype = wintypes.DWORD
        process.kill()
        process.wait(timeout=10)
        self.assertEqual(kernel.WaitForSingleObject(broker_handle, 5000), 0,
                         "the owned broker survived supervisor termination")
        for _ in range(20):
            try:
                line = lines.get(timeout=5)
            except queue.Empty:
                self.fail("an MCP descendant still holds stdout after supervisor termination")
            if not line:
                break
        else:
            self.fail("MCP stdout did not close after supervisor termination")


if __name__ == "__main__":
    unittest.main()
