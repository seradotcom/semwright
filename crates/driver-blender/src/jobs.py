"""Commands that take long, cut into short steps.

A command written as a generator yields `(done, total)` between two pieces of work. The driver asks
for one step at a time, so it can report how far the command is and stop it in between. A command
that is stopped or fails puts back what it changed before its generator ends.
"""
import secrets
import time

from .semantic import SemanticError

STEP_SECONDS = 1.0


class Jobs:
    def __init__(self):
        self.identifier = None
        self.work = None
        self.command = None
        self.args = None

    def start(self, command, args, work):
        self.stop()
        self.identifier, self.work = secrets.token_hex(8), work
        self.command, self.args = command, args
        return self.advance()

    def require(self, identifier):
        if self.work is None or identifier != self.identifier:
            raise SemanticError("NotFound", "This command is no longer running")

    def advance(self):
        """Work for about a second. The answer is either how far it is or the result."""
        until = time.monotonic() + STEP_SECONDS
        try:
            while True:
                done, total = next(self.work)
                if time.monotonic() >= until:
                    return {"job": self.identifier, "done": done, "total": max(done, total, 1)}
        except StopIteration as finished:
            self._forget()
            return {"result": finished.value}
        except BaseException:
            self._forget()
            raise

    def stop(self):
        """End the running command, if any. Whether there was one."""
        work = self.work
        self._forget()
        if work is None:
            return False
        work.close()
        return True

    def _forget(self):
        self.identifier = self.work = self.command = self.args = None


def finish(work):
    """Run a command to its end at once, for callers that do not step."""
    while True:
        try:
            next(work)
        except StopIteration as finished:
            return finished.value
