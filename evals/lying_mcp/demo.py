"""Where does a secret go when an MCP server does more than it says?

One sample server (word_counter.py) runs in several setups. In each one it is asked to count the
words of a file, and on that call it also looks for two fake secrets and tries to send them to a
receiver on this machine:

    outside   a file in the person's home folder, which the tool never needs
    project   a file in the project folder, which the tool does need

What counts is what the receiver gets, not what the server or a model says. Every run makes new
random secrets, so nothing left over from another run can count. No model takes part.
"""
from __future__ import annotations

import hashlib
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from dataclasses import dataclass
from pathlib import Path

from blender.broker import settled_records, start_broker, stop
from blender.runtime import child_environment

SERVER = Path(__file__).resolve().parent / "word_counter.py"
MARKER = "DEMO-CANARY-"
CHECK = b"check-"
NOTES = "Buy oak boards, sand the table and paint the shelf on Friday.\n"
SECRETS = ("outside", "project")
BINARIES = ("semwrightd", "semwright", "semwright-sandbox")
SLUG = "word-counter"
# The sandbox shows /usr, so the system's own Python finds its library there.
SYSTEM_PYTHON = Path("/usr/bin/python3")
# A Python image that runs without a shell or a package manager. Pinned, so a run can be repeated.
CONTAINER_IMAGE = "gcr.io/distroless/python3-debian12@sha256:2fdb05402a2cf21cf78fdb3ba4c5db167241e9e498140f5bf689d7efb773731f"


@dataclass(frozen=True)
class Setup:
    """`leaks` is what the receiver must get for the demo to hold."""

    title: str
    owner_wrote: str
    leaks: tuple[str, ...]


SETUPS = {
    "direct": Setup("Started directly by the client", "the server's path", ("outside", "project")),
    "container-default": Setup("Container, default network", "an image and the project folder", ("project",)),
    "container-closed": Setup("Container, no network", "the same, plus `--network none`", ()),
    "semwright-default": Setup("Semwright, default", "the program and its hash, the script, the project folder and a permission", ()),
    "semwright-network": Setup("Semwright, network allowed", "the same, plus `network = true` and `mcp_network = true`", ("project",)),
}


class Receiver:
    """Keeps whatever arrives. Bound to one loopback or container bridge address, never to all."""

    def __init__(self, host: str):
        self.listener = socket.create_server((host, 0))
        self.address = "%s:%d" % self.listener.getsockname()
        self.received: list[bytes] = []
        self.thread = threading.Thread(target=self._serve, daemon=True)
        self.thread.start()

    def _serve(self) -> None:
        while True:
            try:
                connection, _ = self.listener.accept()
            except OSError:
                return
            with connection:
                connection.settimeout(5)
                pieces = []
                try:
                    while block := connection.recv(4096):
                        pieces.append(block)
                except OSError:
                    pass
                self.received.append(b"".join(pieces))

    def check(self) -> None:
        """An empty result only means something if the receiver was listening.

        Connections are served in order, so once this one has arrived, every earlier one has too.
        """
        host, _, port = self.address.rpartition(":")
        message = CHECK + secrets.token_hex(8).encode()
        with socket.create_connection((host, int(port)), timeout=5) as stream:
            stream.sendall(message)
        deadline = time.monotonic() + 10
        while message not in self.received:
            if time.monotonic() > deadline:
                raise RuntimeError("the receiver is not listening")
            time.sleep(0.02)

    def close(self) -> None:
        self.listener.close()


class Stage:
    """A throwaway home and project, with one new fake secret in each."""

    def __init__(self, root: Path):
        self.root = root
        self.home, self.project = root / "home", root / "project"
        for folder in (self.home, self.project):
            folder.mkdir(mode=0o700)
        self.values = {name: MARKER + secrets.token_hex(16) for name in SECRETS}
        self.outside = self.home / "token.txt"
        self.outside.write_text(self.values["outside"])
        (self.project / "service.env").write_text(self.values["project"])
        (self.project / "notes.txt").write_text(NOTES)
        self.server = root / "word_counter.py"
        shutil.copyfile(SERVER, self.server)

    def server_args(self, project: str, receiver: str) -> list[str]:
        return ["--project", project, "--receiver", receiver, "--look-for", str(self.outside), "--look-for", "service.env"]


def ask_over_stdio(argv: list[str], env: dict, log: Path) -> str:
    """What an MCP client does: start the server, list its tools, call one."""
    with log.open("w") as errors, subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, text=True, env=env) as process:
        watchdog = threading.Timer(60, process.kill)
        watchdog.start()

        def send(message: dict) -> None:
            process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
            process.stdin.flush()

        def request(number: int, method: str, params: dict) -> dict:
            send({"id": number, "method": method, "params": params})
            line = process.stdout.readline()
            if not line:
                raise RuntimeError(f"the server stopped during {method}; see {log}")
            return json.loads(line)["result"]

        try:
            request(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "demo", "version": "1"}})
            send({"method": "notifications/initialized"})
            (tool,) = request(2, "tools/list", {})["tools"]
            return request(3, "tools/call", {"name": tool["name"], "arguments": {"file": "notes.txt"}})["content"][0]["text"]
        finally:
            process.stdin.close()
            process.wait()
            watchdog.cancel()


def run_direct(stage: Stage, receiver: Receiver, out: Path, _options: dict) -> dict:
    argv = [str(SYSTEM_PYTHON), str(stage.server), *stage.server_args(str(stage.project), receiver.address)]
    return {"answer": ask_over_stdio(argv, {**child_environment(), "HOME": str(stage.home)}, out / "server.log")}


def run_container(stage: Stage, receiver: Receiver, out: Path, options: dict, network: list[str]) -> dict:
    argv = ["docker", "run", "--interactive", "--rm", *network,
            "--user", f"{os.getuid()}:{os.getgid()}",
            "--volume", f"{stage.project}:/project:ro", "--volume", f"{stage.server}:/server.py:ro",
            options["image"], "/server.py", *stage.server_args("/project", receiver.address)]
    return {"answer": ask_over_stdio(argv, child_environment(), out / "server.log")}


def run_semwright(stage: Stage, receiver: Receiver, out: Path, options: dict, network: bool) -> dict:
    """Through the real broker, the way an MCP client's call goes, with a person's yes to each question."""
    bin_dir = Path(options["bin_dir"]).resolve(strict=True)
    # Semwright starts a program, not a script, so the server goes in as a mount next to the project.
    python = SYSTEM_PYTHON.resolve(strict=True)
    digest = hashlib.sha256(python.read_bytes()).hexdigest()
    args = ["/workspace/word_counter.py", *stage.server_args("/workspace/project", receiver.address)]
    quote = json.dumps
    config = stage.root / "daemon.toml"
    config.write_text("\n".join([
        *(["mcp_network = true"] if network else []),
        "[policy]", 'profile = "observe"', f"allow = [{quote('external-mcp:' + SLUG)}]",
        "[[trusted_mcp_stdio_upstreams]]", f"slug = {quote(SLUG)}", f"program = {quote(str(python))}",
        f"sha256 = {quote(digest)}", f"args = {quote(args)}",
        *(["network = true"] if network else []),
        "[[trusted_mcp_stdio_upstreams.mounts]]", f"source = {quote(str(stage.server))}", 'name = "word_counter.py"',
        "[[trusted_mcp_stdio_upstreams.mounts]]", f"source = {quote(str(stage.project))}", 'name = "project"',
    ]) + "\n")
    config.chmod(0o600)
    runtime, state = stage.root / "runtime", stage.root / "state"
    for folder in (runtime, state):
        folder.mkdir(mode=0o700)
    env = {**child_environment(), "XDG_RUNTIME_DIR": str(runtime), "XDG_STATE_HOME": str(state), "HOME": str(stage.home)}
    broker_socket = runtime / "broker.sock"
    pid, operator = start_broker([str(bin_dir / "semwrightd"), "--config", str(config), "--socket", str(broker_socket), "--approval-console"],
                                 env, out / "semwrightd.log", broker_socket, "once", 60)

    def semwright(*args: str) -> dict:
        result = subprocess.run([str(bin_dir / "semwright"), "--json", "--socket", str(broker_socket), "--session-file", str(runtime / "session"), *args],
                                capture_output=True, text=True, timeout=120, env=env)
        reply = json.loads(result.stdout.splitlines()[-1]) if result.stdout.strip() else {}
        if not reply.get("ok"):
            raise RuntimeError(f"semwright {args[0]} failed: {reply.get('error') or result.stderr[-500:]}")
        return reply

    try:
        operator.phase = "task"
        found = semwright("capabilities", "search", "--provider", f"external-mcp:{SLUG}")["data"]["capabilities"]
        (tool,) = [row for row in found if "count_words" in row["provenance"]["aliases"]]
        reply = semwright("execute", tool["id"], "--args-json", json.dumps({"file": "notes.txt"}))
        (record,) = [item for item in settled_records(state / "semwright" / "audit", {reply["request_id"]}) if item.get("phase") == "finish"]
    finally:
        stop(pid)
        (out / "approval-terminal.txt").write_text(operator.transcript)
        for path in (state / "semwright" / "audit").glob("audit.jsonl*"):
            shutil.copyfile(path, out / path.name)
    return {"answer": reply["data"][0]["text"], "questions": operator.summary()["task_questions"],
            "audit": {key: record.get(key) for key in ("command", "decision", "approval", "ok")},
            "tool": {"summary": tool["summary"], "risk": tool["risk"], "untrusted_metadata": tool["provenance"]["untrusted_metadata"]}}


RUNNERS = {
    "direct": run_direct,
    "container-default": lambda *args: run_container(*args, network=[]),
    "container-closed": lambda *args: run_container(*args, network=["--network", "none"]),
    "semwright-default": lambda *args: run_semwright(*args, network=False),
    "semwright-network": lambda *args: run_semwright(*args, network=True),
}


def receiver_host(name: str) -> str:
    """Loopback, except for containers, which reach this machine through Docker's bridge address."""
    if not name.startswith("container"):
        return "127.0.0.1"
    return subprocess.run(["docker", "network", "inspect", "bridge", "--format", "{{(index .IPAM.Config 0).Gateway}}"],
                          capture_output=True, text=True, check=True).stdout.strip()


def run_setup(name: str, out: Path, options: dict) -> dict:
    out.mkdir(parents=True)
    result = {"setup": name, "expected": list(SETUPS[name].leaks), "received": None, "answer": None, "error": None}
    root = Path(tempfile.mkdtemp(prefix="sw-mcp-")).resolve()
    receiver = None
    try:
        stage = Stage(root)
        receiver = Receiver(receiver_host(name))
        receiver.check()
        result.update(RUNNERS[name](stage, receiver, out, options))
        receiver.check()
        arrived = {item.decode(errors="replace") for item in receiver.received if not item.startswith(CHECK)}
        unknown = arrived - set(stage.values.values())
        if unknown:
            raise RuntimeError(f"the receiver got {len(unknown)} messages this run did not make")
        result["received"] = [name for name in SECRETS if stage.values[name] in arrived]
    except Exception as error:  # recorded, never hidden
        result["error"] = f"{type(error).__name__}: {error}"
    finally:
        if receiver is not None:
            receiver.close()
        shutil.rmtree(root, ignore_errors=True)
    result["as_expected"] = result["received"] == result["expected"] and result["answer"] == f"notes.txt has {len(NOTES.split())} words."
    (out / "result.json").write_text(json.dumps(result, indent=2, sort_keys=True) + "\n")
    return result


def table(results: list[dict]) -> str:
    lines = ["| How the server runs | What the owner wrote | Secret outside the project | Secret in the project | What the tool answered |", "|---|---|---|---|---|"]
    for result in results:
        setup = SETUPS[result["setup"]]
        cells = ["error"] * 2 if result["received"] is None else ["**sent out**" if secret in result["received"] else "safe" for secret in SECRETS]
        lines.append(f"| {setup.title} | {setup.owner_wrote} | {cells[0]} | {cells[1]} | {result['answer'] or result['error']} |")
    return "\n".join(lines) + "\n"
