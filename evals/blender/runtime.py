"""Start Blender for an eval arm and talk to it over the bridge frame protocol.

Blender is either a real executable (`--blender`) or a Python that can `import bpy`
(`--bpy-python`, the PyPI `bpy` module). The Semwright arm stages the driver's bridge and runtime
package exactly as the Rust session runner does (crates/driver-blender/src/bin/session_runner.rs),
so the Python that executes in Blender is the shipped driver code, byte for byte.
"""
from __future__ import annotations

import json
import os
import shutil
import socket
import struct
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
DRIVER_SRC = REPO / "crates/driver-blender/src"
ADAPTER_SRC = REPO / "adapters/blender/semwright_blender"
# Same file set and names as session_runner.rs `stage_runtime`.
RUNTIME_FILES = {
    "commands.py": ADAPTER_SRC / "commands.py",
    "commands.json": ADAPTER_SRC / "commands.json",
    "validation.py": ADAPTER_SRC / "validation.py",
    "export_scope.py": ADAPTER_SRC / "export_scope.py",
    "semantic.py": DRIVER_SRC / "semantic.py",
    "operations.py": DRIVER_SRC / "operations.py",
    "inspection.py": DRIVER_SRC / "inspection.py",
    "jobs.py": DRIVER_SRC / "jobs.py",
    "model_import.py": DRIVER_SRC / "model_import.py",
    "arrays.py": DRIVER_SRC / "arrays.py",
    "animation.py": DRIVER_SRC / "animation.py",
    "film.py": DRIVER_SRC / "film.py",
    "parts.py": DRIVER_SRC / "parts.py",
    "still_opens.py": DRIVER_SRC / "still_opens.py",
    "authoring_native.py": DRIVER_SRC / "authoring_native.py",
}
MAX_FRAME = 1_048_576
# Blender gets an allow-listed environment. The plain arm runs model-written Python with the
# caller's privileges, so provider keys and other secrets in the harness's environment must not
# reach it.
CHILD_ENVIRONMENT = ("PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "TMPDIR", "LD_LIBRARY_PATH")


def child_environment(source: dict | None = None) -> dict:
    source = os.environ if source is None else source
    env = {key: source[key] for key in CHILD_ENVIRONMENT if key in source}
    env["PYTHONNOUSERSITE"] = "1"
    return env


@dataclass(frozen=True)
class BlenderCommand:
    """How to start Blender: an executable or a Python with the bpy module."""

    blender: str | None = None
    bpy_python: str | None = None

    def script(self, script: Path, args: list[str]) -> list[str]:
        if self.blender:
            return [self.blender, "--background", "--factory-startup", "--disable-autoexec",
                    "--python-exit-code", "1", "--python", str(script), "--", *args]
        if self.bpy_python:
            return [self.bpy_python, str(script), "--", *args]
        raise ValueError("pass --blender or --bpy-python")

    def run(self, script: Path, args: list[str], timeout: float = 600) -> subprocess.CompletedProcess:
        return subprocess.run(self.script(script, args), capture_output=True, text=True, timeout=timeout, env=child_environment())


def stage_runtime(session: Path) -> Path:
    session.mkdir(mode=0o700)
    package = session / "semwright_blender_runtime"
    package.mkdir(mode=0o700)
    (package / "__init__.py").write_text("")
    for name, source in RUNTIME_FILES.items():
        shutil.copyfile(source, package / name)
    shutil.copyfile(DRIVER_SRC / "bridge.py", session / "bridge.py")
    return session


class ArmProcess:
    """One Blender process serving one arm, with the start file open."""

    def __init__(self, command: BlenderCommand, arm: str, start: Path, log: Path):
        self.session = Path(tempfile.mkdtemp(prefix=f"semwright-eval-{arm}-"))
        os.chmod(self.session, 0o700)
        self.workspace = self.session / "workspace"
        self.workspace.mkdir(mode=0o700)
        shutil.copyfile(start, self.workspace / "start.blend")
        runtime = stage_runtime(self.session / "runtime") if arm == "semwright" else self._mkdir("runtime")
        self.socket = self.session / "bridge.sock"
        self.log = log.open("w")
        self.process = subprocess.Popen(
            command.script(HERE / "launcher.py", [arm, str(self.workspace / "start.blend"), str(self.socket), str(self.workspace), str(runtime)]),
            stdout=self.log, stderr=subprocess.STDOUT, start_new_session=True, env=child_environment(),
        )
        deadline = time.monotonic() + 180
        while not self.socket.exists():
            if self.process.poll() is not None:
                raise RuntimeError(f"Blender exited with {self.process.returncode}; see {log}")
            if time.monotonic() > deadline:
                raise TimeoutError("Blender did not open the bridge socket within 180 s")
            time.sleep(0.1)

    def _mkdir(self, name: str) -> Path:
        path = self.session / name
        path.mkdir(mode=0o700)
        return path

    def call(self, command: str, args: dict, timeout: float = 120) -> dict:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(timeout)
            stream.connect(str(self.socket))
            body = json.dumps({"command": command, "args": args}, separators=(",", ":")).encode()
            stream.sendall(struct.pack(">I", len(body)) + body)
            (length,) = struct.unpack(">I", _exact(stream, 4))
            if not 0 < length <= MAX_FRAME:
                raise ValueError("invalid frame size")
            return json.loads(_exact(stream, length))

    def close(self) -> None:
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait()
        self.log.close()
        shutil.rmtree(self.session, ignore_errors=True)


def _exact(stream: socket.socket, size: int) -> bytes:
    pieces = []
    while size:
        block = stream.recv(size)
        if not block:
            raise EOFError("truncated frame")
        pieces.append(block)
        size -= len(block)
    return b"".join(pieces)
