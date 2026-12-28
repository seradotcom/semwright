"""A home folder of its own for checks that run the installed programs as their owner would.

On Linux such a check needs a user that is not root, because the broker refuses to run as root. On
Windows the broker of that user must be closed first, because both would answer in the same place.
"""

import json
import os
import pathlib
import signal
import subprocess
import sys

WINDOWS = os.name == "nt"


def program(folder, name):
    return pathlib.Path(folder) / (f"{name}.exe" if WINDOWS else name)


class OwnerHome:
    """The environment of an owner who never used Semwright, and where its files go."""

    def __init__(self, base, programs):
        self.semwright = program(programs, "semwright")
        home = base / "home"
        home.mkdir(mode=0o700)
        if not WINDOWS:
            self.runtime = base / "runtime"
            self.runtime.mkdir(mode=0o700)
            self.environment = {
                "HOME": str(home),
                "XDG_RUNTIME_DIR": str(self.runtime),
                "PATH": "/usr/bin:/bin",
            }
            self.runtime /= "semwright"
            self.configuration = home / ".config/semwright/daemon.toml"
            self.data = home / ".local/share"
            return
        data = base / "data"
        data.mkdir()
        who = subprocess.run(
            ["whoami", "/user", "/fo", "csv", "/nh"], check=True, capture_output=True, text=True
        )
        sid = who.stdout.strip().rsplit(",", 1)[1].strip('"')
        subprocess.run(
            ["icacls", str(data), "/inheritance:r", "/grant:r", f"*{sid}:(OI)(CI)F",
             "/grant:r", "*S-1-5-18:(OI)(CI)F"],
            check=True, capture_output=True,
        )
        self.environment = {
            **os.environ,
            "SEMWRIGHT_DATA_DIR": str(data),
            "USERPROFILE": str(home),
            "APPDATA": str(home / "Roaming"),
            "LOCALAPPDATA": str(home / "Local"),
        }
        for name in ("Roaming", "Local"):
            (home / name).mkdir()
        self.runtime = data / "runtime"
        self.configuration = data / "config/daemon.toml"
        self.data = home / "Local/Semwright"

    def run(self, *arguments, fails=None, timeout=240):
        """Run `semwright --json`. With `fails`, it has to fail and say that."""
        done = subprocess.run(
            [self.semwright, "--json", *arguments],
            env=self.environment,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        if fails:
            assert done.returncode != 0 and fails in done.stdout + done.stderr, done
            return None
        assert done.returncode == 0, done
        return json.loads(done.stdout)

    def execute(self, command, arguments, **options):
        reply = self.run("execute", command, "--args-json", json.dumps(arguments), **options)
        return reply and reply["data"]

    def explain(self, *folders):
        """Print what the owner's programs do not say: the broker's log and who may open the files."""
        log = self.runtime / "broker-autostart.log"
        if log.exists():
            print(log.read_text(errors="replace"), file=sys.stderr)
        if WINDOWS:
            for folder in filter(pathlib.Path.exists, folders):
                subprocess.run(["icacls", str(folder), "/t", "/c", "/q"], stdout=sys.stderr, check=False)

    def close(self):
        """Stop the broker that this owner's commands started."""
        record = self.runtime / "broker.json"
        if not record.exists():
            return
        try:
            os.kill(json.loads(record.read_text())["pid"], signal.SIGTERM)
        except OSError:
            pass  # It stopped before, without the time to remove its record.
