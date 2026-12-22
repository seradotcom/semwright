"""Test-only barrier around an actual supervisor preflight."""

import importlib.util
import msvcrt
import os
from pathlib import Path
import queue
import sys
import threading
import time


root = Path(__file__).resolve().parents[2]
scripts = root / "scripts" / "windows"
sys.path.insert(0, str(scripts))
spec = importlib.util.spec_from_file_location("supervisor_fixture", scripts / "supervise-mcp-broker.py")
supervisor = importlib.util.module_from_spec(spec)
spec.loader.exec_module(supervisor)
original_absent = supervisor.pipe_absent
original_wait = supervisor.wait_for_owned_broker


def gated_absent(kernel, pipe):
    absent = original_absent(kernel, pipe)
    if absent:
        ready = msvcrt.open_osfhandle(int(os.environ["SEMWRIGHT_TEST_RACE_READY"], 16), os.O_WRONLY)
        release = msvcrt.open_osfhandle(int(os.environ["SEMWRIGHT_TEST_RACE_RELEASE"], 16), os.O_RDONLY)
        try:
            os.write(ready, b"R")
            replies = queue.Queue()
            threading.Thread(target=lambda: replies.put(os.read(release, 1)), daemon=True).start()
            if replies.get(timeout=25) != b"G":
                raise RuntimeError("race fixture was not released")
        finally:
            os.close(ready)
            os.close(release)
    return absent


def delayed_owned_broker(kernel, pipe, broker):
    # Give the real contender a bounded chance to reach startup effects before
    # the supervisor notices the already-bound peer. This creates no data itself.
    root = Path(os.environ["SEMWRIGHT_DATA_DIR"])
    deadline = time.monotonic() + 20
    while broker.poll() is None and time.monotonic() < deadline:
        if any((root / name).exists() for name in ("runtime", "state", "config", "cache")):
            break
        time.sleep(0.01)
    return original_wait(kernel, pipe, broker)


supervisor.pipe_absent = gated_absent
supervisor.wait_for_owned_broker = delayed_owned_broker
raise SystemExit(supervisor.main())
