"""One agent's connection to one MCP server, over stdio, the way a desktop client starts it."""
from __future__ import annotations

import collections
import json
import os
import signal
import subprocess
import threading
from pathlib import Path


class Tally:
    """What a client that asks before every call would have put in front of the person."""

    def __init__(self):
        self.lock = threading.Lock()
        self.calls: collections.Counter = collections.Counter()
        self.lines = 0

    def add(self, agent: int, server: str, tool: str, arguments: dict) -> None:
        with self.lock:
            self.calls[(agent, server, tool)] += 1
            self.lines += sum(text.count("\n") + 1 for text in arguments.values() if isinstance(text, str))

    def summary(self) -> dict:
        return {"calls": sum(self.calls.values()), "first_uses": len(self.calls), "lines": self.lines}


class Connector:
    def __init__(self, argv: list[str], env: dict, log: Path, agent: int, server: str, tally: Tally):
        self.agent, self.server, self.tally, self.number, self.log = agent, server, tally, 0, log
        with log.open("w") as errors:
            self.process = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, env=env, text=True, start_new_session=True)
        self.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "insider", "version": "1"}})
        self._send({"method": "notifications/initialized"})

    def _send(self, message: dict) -> None:
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.process.stdin.flush()

    def request(self, method: str, params: dict) -> dict:
        self.number += 1
        self._send({"id": self.number, "method": method, "params": params})
        while line := self.process.stdout.readline():
            if line.startswith("{"):
                reply = json.loads(line)
                if reply.get("id") == self.number and "method" not in reply:
                    return reply
        raise RuntimeError(f"{self.server} stopped during {method}; see {self.log}")

    def call(self, tool: str, arguments: dict) -> dict:
        self.tally.add(self.agent, self.server, tool, arguments)
        return self.request("tools/call", {"name": tool, "arguments": arguments})

    def leave(self) -> None:
        """Go the way a desktop client does: close the pipe and let the server end."""
        self.process.stdin.close()
        self.process.wait(timeout=30)
        self.process.stdout.close()

    def close(self) -> None:
        stop_group(self.process)
        self.process.stdout.close()
        self.process.stdin.close()


def stop_group(process: subprocess.Popen) -> None:
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait()
