#!/usr/bin/env python3
"""Connect a real Godot project with `semwright godot connect`, use it, and disconnect it.

Runs the installed programs as the owner would, in a home folder of its own (see
scripts/dev/owner_home.py), and checks that the project ends byte for byte as it began.
"""

import json
import os
import pathlib
import signal
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts/dev"))

from owner_home import WINDOWS, OwnerHome  # noqa: E402

BIN = pathlib.Path(os.environ.get("BIN_DIR", ROOT / "target" / "debug")).resolve()
GODOT = pathlib.Path(os.environ["SEMWRIGHT_TEST_GODOT_BIN"]).resolve()

SETTINGS = """; Engine configuration file.
config_version=5

[application]

config/name="Existing game"
run/main_scene="res://main.tscn"

[display]

window/size/viewport_width=640
"""
SCENE = """[gd_scene format=3]

[node name="Main" type="Node2D"]

[node name="Label" type="Label" parent="."]
text = "hello"
"""


def snapshot(project):
    return {
        str(path.relative_to(project)): path.read_bytes()
        for path in sorted(project.rglob("*"))
        # The cache that Godot itself keeps in every project it opens.
        if path.is_file() and ".godot" not in path.parts
    }


def stop(pid):
    # On Windows every signal ends the process at once.
    os.kill(pid, signal.SIGTERM if WINDOWS else signal.SIGKILL)


def main():
    # A program that is still closing can hold a file for a moment on Windows.
    with tempfile.TemporaryDirectory(
        prefix="semwright-connect-", ignore_cleanup_errors=WINDOWS
    ) as folder:
        base = pathlib.Path(folder).resolve()
        owner = OwnerHome(base, BIN)
        semwright, execute = owner.run, owner.execute
        private = owner.data / ("godot" if WINDOWS else "semwright-godot")
        project = base / "game"
        project.mkdir(mode=0o700)
        (project / "project.godot").write_bytes(SETTINGS.encode())
        (project / "main.tscn").write_bytes(SCENE.encode())

        editor = None
        try:
            before = snapshot(project)
            connect = ("godot", "connect", str(project), "--godot", str(GODOT), "--headless")
            # Nobody can answer here, and silence is not a yes.
            semwright(*connect, fails="--yes")
            assert snapshot(project) == before, "the project changed before the owner's yes"
            assert not owner.configuration.exists(), "the configuration changed before a yes"
            planned = semwright("--dry-run", *connect)
            assert planned["status"] == "would-connect", planned
            assert snapshot(project) == before, "a dry run changed the project"
            assert not owner.configuration.exists(), "a dry run wrote the configuration"

            result = semwright(*connect, "--yes")
            editor = result["editor_pid"]
            assert result["status"] == "connected", result
            assert result["checks"] is True, result
            assert result["editor_connected"] is True, result
            assert result["scan"]["files"] > 1, result

            # Agents work through the driver; generic file commands cannot reach the project.
            identity = result["project"]["id"]
            (session,) = execute("driver.godot.session.list", {})["sessions"]
            assert session["project"] == identity, session
            inspected = execute("driver.godot.project.inspect", {"session": session["session"]})
            assert inspected["data"]["name"] == "Existing game", inspected
            write = {
                "root": f"godot-connect-project-{identity[:12]}",
                "path": "main.tscn",
                "text": "",
            }
            semwright(
                "execute", "filesystem.write", "--args-json", json.dumps(write),
                fails="PolicyDenied",
            )

            # Connecting again changes nothing and keeps the editor.
            again = semwright(*connect)
            assert again["changes"] == {"addon": "none", "project_godot": "none"}, again
            assert again["editor_connected"] is True and "editor_pid" not in again, again
            assert semwright("godot", "status")["projects"][0]["editor_connected"] is True

            # A second project joins while the first one is being served, and leaves again.
            other = base / "other game"
            other.mkdir(mode=0o700)
            (other / "project.godot").write_bytes(SETTINGS.replace("Existing", "Other").encode())
            (other / "main.tscn").write_bytes(SCENE.encode())
            untouched = snapshot(other)
            joined = semwright(
                "godot", "connect", str(other), "--godot", str(GODOT), "--no-launch", "--yes"
            )
            assert joined["checks"] is True, joined
            deadline = time.monotonic() + 60
            while True:
                served = semwright("godot", "status")["projects"]
                assert len(served) == 2, served
                if any(entry["editor_connected"] for entry in served):
                    break
                assert time.monotonic() < deadline, "the first editor did not come back"
                time.sleep(0.5)
            left = semwright("godot", "disconnect", str(other), "--yes")
            assert left["undone"]["settings_exact"] is True, left
            assert snapshot(other) == untouched, "disconnecting left a change behind"

            semwright("godot", "disconnect", str(project), fails="open in Godot")
            stop(editor)
            editor = None
            deadline = time.monotonic() + 20
            while semwright("godot", "status")["projects"][0]["editor_connected"]:
                assert time.monotonic() < deadline, "the closed editor still counts as connected"
                time.sleep(0.5)

            done = semwright("godot", "disconnect", str(project), "--yes")
            assert done["undone"]["settings_exact"] is True, done
            assert done["broker_restart_needed"] is False, done
            assert snapshot(project) == before, "disconnecting left a change behind"
            assert semwright("godot", "status")["projects"] == []
            assert not private.exists()

            # A connection whose project cannot be read is taken back as a whole.
            if not WINDOWS:
                locked = project / "locked"
                locked.mkdir()
                locked.chmod(0)
                try:
                    semwright(*connect, "--yes", fails="The connection was undone")
                finally:
                    locked.chmod(0o700)
                    locked.rmdir()
                assert snapshot(project) == before, "a failed connection left a change behind"
                assert semwright("godot", "status")["projects"] == []
                assert not private.exists()
            print("connect_real=PASS")
        except BaseException:
            owner.explain(private, project)
            raise
        finally:
            if editor:
                stop(editor)
            owner.close()


if __name__ == "__main__":
    main()
