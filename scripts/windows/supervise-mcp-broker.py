"""Run one explicitly selected broker and forward its process handle to MCP."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from owned_lifecycle_job import OwnedLifecycleJob


HANDLE_ENV = "SEMWRIGHT_BROKER_PROCESS_HANDLE"
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
SYNCHRONIZE = 0x00100000


def windows_kernel():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateMutexW.argtypes = [wintypes.LPVOID, wintypes.BOOL, wintypes.LPCWSTR]
    kernel.CreateMutexW.restype = wintypes.HANDLE
    kernel.ReleaseMutex.argtypes = [wintypes.HANDLE]
    kernel.ReleaseMutex.restype = wintypes.BOOL
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    kernel.CloseHandle.restype = wintypes.BOOL
    kernel.WaitNamedPipeW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD]
    kernel.WaitNamedPipeW.restype = wintypes.BOOL
    kernel.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                                   wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    kernel.CreateFileW.restype = wintypes.HANDLE
    kernel.GetNamedPipeServerProcessId.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.ULONG)]
    kernel.GetNamedPipeServerProcessId.restype = wintypes.BOOL
    kernel.WaitForMultipleObjects.argtypes = [wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE),
                                              wintypes.BOOL, wintypes.DWORD]
    kernel.WaitForMultipleObjects.restype = wintypes.DWORD
    return kernel


def pipe_available(kernel, pipe, timeout):
    ctypes.set_last_error(0)
    if kernel.WaitNamedPipeW(pipe, timeout):
        return True
    error = ctypes.get_last_error()
    if error in (2, 121, 231):
        return False
    raise OSError(error, "Broker pipe status could not be checked")


def pipe_absent(kernel, pipe):
    ctypes.set_last_error(0)
    if kernel.WaitNamedPipeW(pipe, 1):
        return False
    error = ctypes.get_last_error()
    if error == 2:
        return True
    if error in (121, 231):
        return False
    raise OSError(error, "Broker pipe status could not be checked")


def wait_for_owned_broker(kernel, pipe, broker):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if broker.poll() is not None:
            raise RuntimeError("The owned broker exited before becoming ready")
        if not pipe_available(kernel, pipe, 100):
            time.sleep(0.03)
            continue
        connected = kernel.CreateFileW(pipe, 0xC0000000, 0, None, 3, 0, None)
        if connected == ctypes.c_void_p(-1).value:
            error = ctypes.get_last_error()
            if error in (2, 121, 231):
                continue
            raise OSError(error, "Broker pipe could not be inspected")
        try:
            observed = wintypes.ULONG()
            if not kernel.GetNamedPipeServerProcessId(connected, ctypes.byref(observed)):
                raise OSError(ctypes.get_last_error(), "Broker pipe process could not be inspected")
            if observed.value != broker.pid or broker.poll() is not None:
                raise RuntimeError("Broker pipe is not owned by the spawned process")
            return
        finally:
            kernel.CloseHandle(connected)
    raise TimeoutError("The owned broker did not become ready")


def stop_owned(process):
    if process is not None and process.poll() is None:
        process.terminate()
        process.wait(timeout=10)


def run(argv=None):
    if sys.platform != "win32":
        raise RuntimeError("Broker supervision requires Windows")
    import _winapi

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--mcp", required=True, type=Path)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--config", type=Path)
    parser.add_argument("--fake", action="store_true", help="Use deterministic fake backends")
    args = parser.parse_args(argv)
    root = os.environ.get("SEMWRIGHT_DATA_DIR")
    if not root or not Path(root).is_absolute() or not Path(root).is_dir():
        raise ValueError("SEMWRIGHT_DATA_DIR must name an existing absolute private directory")
    for executable in (args.daemon, args.mcp):
        if not executable.is_absolute() or not executable.is_file() or executable.suffix.lower() != ".exe":
            raise ValueError("Selected executables must be existing absolute .exe paths")
    if args.config is not None and not args.config.is_absolute():
        raise ValueError("Broker configuration path must be absolute")
    if not re.fullmatch(r"\\\\\.\\pipe\\semwright-[A-Za-z0-9_-]{1,190}", args.socket):
        raise ValueError("Broker pipe must be an explicit local Semwright name")

    kernel = windows_kernel()
    lock_name = "Global\\SemwrightBroker-" + hashlib.sha256(args.socket.lower().encode("ascii")).hexdigest()
    mutex = kernel.CreateMutexW(None, False, lock_name)
    if not mutex:
        raise OSError(ctypes.get_last_error(), "Broker supervisor lock unavailable")
    owned = False
    broker = None
    mcp = None
    job = None
    try:
        lock_result = _winapi.WaitForSingleObject(mutex, 0)
        if lock_result != _winapi.WAIT_OBJECT_0:
            if lock_result == 0x80:
                kernel.ReleaseMutex(mutex)
                raise RuntimeError("The broker supervisor lock was abandoned; inspect before retrying")
            raise RuntimeError("Another supervisor already controls this pipe")
        owned = True
        if not pipe_absent(kernel, args.socket):
            raise RuntimeError("Broker pipe already exists; no broker was started")

        # Join before either child starts; descendants inherit this lifecycle job.
        job = OwnedLifecycleJob()
        env = {key: value for key, value in os.environ.items() if key.casefold() != HANDLE_ENV.casefold()}
        command = [str(args.daemon), "--socket", args.socket]
        if args.config is not None:
            command.extend(["--config", str(args.config)])
        if args.fake:
            command.append("--fake")
        broker = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=sys.stderr.buffer, close_fds=True)
        wait_for_owned_broker(kernel, args.socket, broker)

        current = _winapi.GetCurrentProcess()
        inherited = _winapi.DuplicateHandle(current, int(broker._handle), current,
                                             PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, True, 0)
        try:
            startup = subprocess.STARTUPINFO()
            startup.lpAttributeList = {"handle_list": [inherited]}
            child_env = env.copy()
            child_env[HANDLE_ENV] = format(inherited, "x")
            wrapper = Path(__file__).with_name("launch-mcp-with-broker.py")
            mcp = subprocess.Popen(
                [sys.executable, str(wrapper), "--mcp", str(args.mcp), "--socket", args.socket],
                stdin=sys.stdin.buffer, stdout=sys.stdout.buffer, stderr=sys.stderr.buffer,
                env=child_env, startupinfo=startup, close_fds=True,
            )
        finally:
            _winapi.CloseHandle(inherited)

        handles = (wintypes.HANDLE * 2)(int(broker._handle), int(mcp._handle))
        result = kernel.WaitForMultipleObjects(2, handles, False, 0xFFFFFFFF)
        if result == 0:
            try:
                mcp.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
            raise RuntimeError("The owned broker exited before the MCP client")
        if result != 1:
            raise OSError(ctypes.get_last_error(), "Supervisor child wait failed")
        return mcp.wait()
    finally:
        try:
            stop_owned(mcp)
        finally:
            try:
                stop_owned(broker)
            finally:
                try:
                    if job is not None:
                        job.release_if_only_current_process()
                finally:
                    if owned:
                        kernel.ReleaseMutex(mutex)
                    kernel.CloseHandle(mutex)


def main():
    try:
        return run()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"supervise-mcp-broker: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
