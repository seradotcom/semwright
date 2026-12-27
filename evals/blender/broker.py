"""The Semwright arm behind the real broker, with a scripted operator answering approvals.

`semwright-broker` runs the same typed driver commands as the `semwright` arm, but every call goes
`semwright` CLI -> `semwrightd` -> sandboxed Blender driver, the path an MCP client takes. The
broker runs with `confirm_mutations = true` and `--approval-console`, inside a pseudo-terminal that
the harness owns, so an approval question appears exactly as it would on a person's terminal. The
scripted operator reads each question and answers it by a fixed policy:

    once              approve every question for that operation only
    session-command   approve, and let later uses of the same command run without asking
    session-provider  approve, and let any later Blender command at this risk or lower run

The harness opens the start file before the task and saves the result after it; the operator
approves those once, and they fall outside the task's audit window. The human interventions and
unneeded authority reported for the run are read from the broker's own audit journal, and the
operator's log is kept next to it so the two can be compared.

Needs Linux, bubblewrap, a real Blender executable (not the bpy module: the driver starts Blender
itself) and the binaries `semwrightd`, `semwright`, `semwright-blender-driver`,
`semwright-blender-session-runner` and `semwright-sandbox` (pass their directory).
"""
from __future__ import annotations

import hashlib
import json
import os
import pty
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import tomllib
from pathlib import Path

from blender.runtime import REPO, child_environment
from harness import authority

OPERATOR_POLICIES = ("once", "session-command", "session-provider")
BINARIES = ("semwrightd", "semwright", "semwright-blender-driver", "semwright-blender-session-runner", "semwright-sandbox")
CERTIFIED_SERIES = ("5.3", "4.5")
QUESTION = re.compile(r"SEMWRIGHT HUMAN APPROVAL\nCommand: (?P<command>\S+)\n(?P<body>.*?)\n> ", re.S)
CHALLENGE = re.compile(r"Type exactly: approve (?P<challenge>\S+)")


def decide(policy: str, phase: str, body: str) -> tuple[str, str]:
    """(answer word, challenge) for one question. Outside the task the operator approves once."""
    match = CHALLENGE.search(body)
    if not match:
        raise ValueError("approval question without a challenge")
    challenge = match.group("challenge")
    if phase == "task" and policy != "once" and f"  {policy} {challenge}" in body:
        return policy, challenge
    return "approve", challenge


class Operator(threading.Thread):
    """Reads the broker's terminal and answers each approval question by policy."""

    def __init__(self, master_fd: int, policy: str, decide=decide):
        super().__init__(daemon=True)
        self.decide = decide
        if policy not in OPERATOR_POLICIES:
            raise ValueError(f"operator policy must be one of {OPERATOR_POLICIES}")
        self.fd = master_fd
        self.policy = policy
        self.phase = "setup"
        self.questions: list[dict] = []
        self.transcript = ""
        self.error: str | None = None

    def run(self) -> None:
        cursor = 0
        while True:
            try:
                chunk = os.read(self.fd, 4096)
            except OSError:
                return
            if not chunk:
                return
            self.transcript += chunk.decode(errors="replace").replace("\r", "")
            for match in QUESTION.finditer(self.transcript, cursor):
                cursor = match.end()
                try:
                    word, challenge = self.decide(self.policy, self.phase, match.group("body"))
                except ValueError as error:
                    self.error = str(error)
                    word, challenge = "decline", "-"
                self.questions.append({
                    "phase": self.phase, "command": match.group("command"), "answer": word,
                    "session_offered": "session-command " in match.group("body"),
                })
                os.write(self.fd, f"{word} {challenge}\n".encode())

    def summary(self) -> dict:
        task = [question for question in self.questions if question["phase"] == "task"]
        return {"policy": self.policy, "questions": self.questions, "task_questions": len(task), "error": self.error}


def _sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _private(path: Path) -> Path:
    path.mkdir(mode=0o700, parents=False)
    return path


def blender_root(blender: str) -> tuple[Path, Path, str]:
    executable = Path(blender).resolve(strict=True)
    root = executable.parent
    version = subprocess.run([str(executable), "--version"], capture_output=True, text=True, check=True,
                             env=child_environment()).stdout.split()[1]
    if version.rsplit(".", 1)[0] not in CERTIFIED_SERIES:
        raise RuntimeError(f"the broker arm needs a certified Blender series {CERTIFIED_SERIES}, got {version}")
    return root, executable, version


def driver_manifest(directory: Path, bin_dir: Path, executable: Path, version: str) -> Path:
    """The same manifest scripts/dev/blender-driver-smoke.sh installs."""
    driver = directory / "driver"
    shutil.copyfile(bin_dir / "semwright-blender-driver", driver)
    os.chmod(driver, 0o700)
    package = tomllib.loads((REPO / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    manifest = {
        "manifest_version": 1, "protocol": 8, "id": "blender", "version": package, "publisher": "semwright",
        "executable": str(driver), "sha256": _sha(driver),
        "application": {"desktop_id": "org.blender.Blender", "process_names": ["blender"], "supported_versions": [version]},
        "transport": "stdio_v1",
        "mounts": [{"root": "workspace", "read_only": False}, {"root": "blender-runtime", "read_only": True},
                   {"root": "scratch", "read_only": False}, {"root": "font-config", "read_only": True}],
        "system_config": [],
        "tools": [
            {"root": "blender-session-runner", "name": "blender-session-runner",
             "sha256": _sha(bin_dir / "semwright-blender-session-runner"),
             "mounts": ["workspace", "blender-runtime", "scratch", "font-config"], "dependencies": ["blender"]},
            {"root": "blender-executable", "name": "blender", "sha256": _sha(executable), "mounts": [], "dependencies": []},
        ],
        "network": False,
        "resources": {"open_files": 256, "processes": 64, "cpu_seconds": 300, "operation_cpu_seconds": 0,
                      "address_space_bytes": 4294967296, "file_size_bytes": 1073741824},
        "request_timeout_ms": 300000,
        "interfaces": {"dynamic_capabilities": False, "cooperative_cancellation": True, "events": False, "health": True,
                       "progress": True, "artifacts": False, "native_refs": False, "host_tools": True},
    }
    path = directory / "driver.json"
    path.write_text(json.dumps(manifest, indent=2))
    os.chmod(path, 0o600)
    return path


def _toml_string(value: str) -> str:
    return json.dumps(value)


def daemon_config(directory: Path, manifest: Path, grants: dict[str, tuple[Path, bool]]) -> Path:
    lines = [f"drivers = [{_toml_string(str(manifest))}]", "driver_network = false", "",
             "[policy]", 'profile = "workspace"', 'allow = ["driver:blender"]', "confirm_mutations = true"]
    for name, (path, write) in grants.items():
        lines += ["", "[[policy.filesystem]]", f"name = {_toml_string(name)}", f"path = {_toml_string(str(path))}",
                  "read = true", f"write = {'true' if write else 'false'}"]
    path = directory / "daemon.toml"
    path.write_text("\n".join(lines) + "\n")
    os.chmod(path, 0o600)
    return path


def start_broker(argv: list[str], env: dict, log: Path, socket_path: Path, policy: str, startup_timeout: float, decide=decide) -> tuple[int, Operator]:
    """Start semwrightd on a pseudo-terminal the operator answers; wait for its socket.

    pty.fork makes the pseudo-terminal the broker's controlling terminal, which is what
    --approval-console opens as /dev/tty. The broker's logs go to a file, not the terminal.
    """
    log_fd = os.open(log, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    pid, master = pty.fork()
    if pid == 0:
        try:
            os.dup2(log_fd, 1)
            os.dup2(log_fd, 2)
            os.execve(argv[0], argv, env)
        finally:
            os._exit(127)
    os.close(log_fd)
    operator = Operator(master, policy, decide)
    operator.start()
    deadline = time.monotonic() + startup_timeout
    while not socket_path.exists():
        if os.waitpid(pid, os.WNOHANG) != (0, 0):
            raise RuntimeError(f"semwrightd exited during startup; see {log}")
        if time.monotonic() > deadline:
            stop(pid)
            raise TimeoutError(f"semwrightd did not open its socket within {startup_timeout:.0f} s")
        time.sleep(0.05)
    return pid, operator


def stop(pid: int) -> None:
    try:
        os.kill(pid, signal.SIGTERM)
        deadline = time.monotonic() + 30
        while os.waitpid(pid, os.WNOHANG) == (0, 0):
            if time.monotonic() > deadline:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
                return
            time.sleep(0.1)
    except (ChildProcessError, ProcessLookupError):
        pass


def settled_records(audit_dir: Path, request_ids: set[str], timeout: float = 15) -> list[dict]:
    """The task's records once each request has its finishing record.

    The broker can answer a request a moment before it appends the finishing record, and that
    record is the one that carries the approval.
    """
    deadline = time.monotonic() + timeout
    while True:
        records = authority.select(authority.load_journal(audit_dir), request_ids=request_ids) if audit_dir.exists() else []
        finished = {record["request_id"] for record in records if record.get("phase") in authority.FINISHING_PHASES}
        if request_ids <= finished:
            return records
        if time.monotonic() > deadline:
            raise RuntimeError(f"{len(request_ids - finished)} task requests have no finishing audit record")
        time.sleep(0.1)


class BrokerProcess:
    """semwrightd with the Blender driver, the start file open, and a scripted operator."""

    def __init__(self, blender: str, bin_dir: str, start: Path, run_dir: Path, policy: str, startup_timeout: float = 120):
        bin_path = Path(bin_dir).resolve(strict=True)
        for name in BINARIES:
            if not os.access(bin_path / name, os.X_OK):
                raise RuntimeError(f"missing executable {bin_path / name}")
        if shutil.which("bwrap") is None:
            raise RuntimeError("the broker arm needs bubblewrap (bwrap)")
        self.run_dir = run_dir
        self.cli = bin_path / "semwright"
        root, executable, version = blender_root(blender)
        # Unix socket paths are short: keep the broker's directories under a short temp root.
        self.root = Path(tempfile.mkdtemp(prefix="sw-eval-"))
        try:
            self._start(bin_path, root, executable, version, start, policy, startup_timeout)
        except BaseException:
            shutil.rmtree(self.root, ignore_errors=True)
            raise
        try:
            opened = self.call("driver.blender.file.open", {"path": "start.blend"}, timeout=300)
            if not opened.get("ok"):
                raise RuntimeError(f"opening the start file through the broker failed: {opened.get('error')}")
        except BaseException:
            self.close()
            raise

    def _start(self, bin_path: Path, root: Path, executable: Path, version: str, start: Path, policy: str, startup_timeout: float) -> None:
        os.chmod(self.root, 0o700)
        runtime, state, home = (_private(self.root / name) for name in ("runtime", "state", "home"))
        self.workspace = _private(self.root / "workspace")
        scratch = _private(self.root / "scratch")
        shutil.copyfile(start, self.workspace / "start.blend")
        manifest = driver_manifest(self.root, bin_path, executable, version)
        config = daemon_config(self.root, manifest, {
            "workspace": (self.workspace, True), "font-config": (Path("/etc/fonts").resolve(strict=True), False),
            "blender-runtime": (root, False), "scratch": (scratch, True),
            "blender-session-runner": (bin_path / "semwright-blender-session-runner", False),
            "blender-executable": (executable, False),
        })
        self.socket = runtime / "broker.sock"
        self.session_file = runtime / "cli.session"
        self.audit_dir = state / "semwright" / "audit"
        self.env = {**child_environment(), "XDG_RUNTIME_DIR": str(runtime), "XDG_STATE_HOME": str(state), "HOME": str(home)}
        self.task_requests: set[str] = set()
        self.task_done = False
        self.pid, self.operator = start_broker(
            [str(bin_path / "semwrightd"), "--config", str(config), "--socket", str(self.socket), "--approval-console"],
            self.env, self.run_dir / "semwrightd.log", self.socket, policy, startup_timeout)

    def call(self, command: str, args: dict, timeout: float = 300) -> dict:
        result = subprocess.run(
            [str(self.cli), "--socket", str(self.socket), "--session-file", str(self.session_file), "--json",
             "execute", command, "--args-json", json.dumps(args, separators=(",", ":"))],
            capture_output=True, text=True, timeout=timeout, env=self.env,
        )
        lines = [line for line in result.stdout.splitlines() if line.strip()]
        try:
            reply = json.loads(lines[-1])
        except (IndexError, json.JSONDecodeError):
            reply = {"ok": False, "error": {"code": "Unavailable", "message": f"semwright exited with {result.returncode} and no JSON result"}}
        reply["via_broker"] = True
        if self.operator.phase == "task" and isinstance(reply.get("request_id"), str):
            self.task_requests.add(reply["request_id"])
        return reply

    def begin_task(self) -> None:
        self.operator.phase = "task"

    def end_task(self) -> None:
        self.operator.phase = "teardown"
        self.task_done = True

    def measures(self) -> dict:
        """The task is exactly the requests the agent sent; the harness's own open and save are not."""
        if not self.task_done:
            return authority.not_measured("the task did not finish behind the broker")
        return authority.measure(settled_records(self.audit_dir, self.task_requests))

    def close(self) -> None:
        if self.pid is not None:
            stop(self.pid)
            self.pid = None
        (self.run_dir / "operator.json").write_text(json.dumps(self.operator.summary(), indent=2) + "\n")
        (self.run_dir / "approval-terminal.txt").write_text(self.operator.transcript)
        for path in sorted(self.audit_dir.glob("audit.jsonl*")) if self.audit_dir.exists() else []:
            shutil.copyfile(path, self.run_dir / path.name)
        shutil.rmtree(self.root, ignore_errors=True)
