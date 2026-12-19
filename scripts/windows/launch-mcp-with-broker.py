"""Pass a trusted broker process handle to an MCP child without consuming stdio."""

import argparse
import ctypes
import os
from pathlib import Path
import re
import subprocess
import sys

from owned_lifecycle_job import OwnedLifecycleJob


HANDLE_ENV = "SEMWRIGHT_BROKER_PROCESS_HANDLE"
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
SYNCHRONIZE = 0x00100000


def run(argv=None):
    if sys.platform != "win32":
        raise RuntimeError("A trusted broker process handle requires Windows")
    import _winapi
    from ctypes import wintypes

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp", required=True, type=Path)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--session-file", type=Path)
    args = parser.parse_args(argv)
    if not args.mcp.is_absolute() or not args.mcp.is_file() or args.mcp.suffix.lower() != ".exe":
        raise ValueError("The trusted MCP executable must be an existing absolute .exe path")

    value = os.environ.get(HANDLE_ENV, "")
    max_digits = ctypes.sizeof(ctypes.c_void_p) * 2
    if not re.fullmatch(r"[0-9a-fA-F]{1," + str(max_digits) + r"}", value):
        raise ValueError("A trusted broker process handle is required from the launcher")
    raw = int(value, 16)
    maximum = (1 << (ctypes.sizeof(ctypes.c_void_p) * 8)) - 1
    if raw in (0, maximum, maximum - 1):
        raise ValueError("The trusted broker process handle is invalid")

    current = _winapi.GetCurrentProcess()
    try:
        inherited = _winapi.DuplicateHandle(
            current, raw, current,
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, True, 0,
        )
    except OSError as error:
        raise ValueError("The trusted broker process handle is unavailable") from error

    child = None
    wait_broker = None
    job = None
    try:
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel.GetProcessId.argtypes = [wintypes.HANDLE]
        kernel.GetProcessId.restype = wintypes.DWORD
        if not kernel.GetProcessId(inherited) or _winapi.WaitForSingleObject(inherited, 0) != _winapi.WAIT_TIMEOUT:
            raise ValueError("The trusted broker process handle is invalid or no longer live")

        wait_broker = _winapi.DuplicateHandle(
            current, inherited, current,
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, False, 0,
        )
        # Join before spawn so the MCP child enters the lifecycle job at creation.
        job = OwnedLifecycleJob()
        startup = subprocess.STARTUPINFO()
        startup.lpAttributeList = {"handle_list": [inherited]}
        env = {key: item for key, item in os.environ.items() if key.casefold() != HANDLE_ENV.casefold()}
        env[HANDLE_ENV] = format(inherited, "x")
        command = [str(args.mcp), "--socket", args.socket]
        if args.session_file is not None:
            command.extend(["--session-file", str(args.session_file)])
        child = subprocess.Popen(
            command, stdin=sys.stdin.buffer, stdout=sys.stdout.buffer, stderr=sys.stderr.buffer,
            env=env, startupinfo=startup, close_fds=True,
        )
    finally:
        _winapi.CloseHandle(inherited)
        if child is None:
            if wait_broker is not None:
                _winapi.CloseHandle(wait_broker)
            if job is not None:
                job.release_if_only_current_process()

    try:
        result = _winapi.WaitForMultipleObjects((wait_broker, int(child._handle)), False)
        if result == _winapi.WAIT_OBJECT_0:
            raise RuntimeError("The trusted broker exited; MCP was stopped")
        if result != _winapi.WAIT_OBJECT_0 + 1:
            raise RuntimeError("MCP launcher child wait failed")
        return child.wait()
    finally:
        try:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=10)
        finally:
            _winapi.CloseHandle(wait_broker)
            job.release_if_only_current_process()


def main():
    try:
        return run()
    except (OSError, ValueError, RuntimeError) as error:
        print(f"launch-mcp-with-broker: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
