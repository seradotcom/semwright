#!/usr/bin/env python3
"""Connect a folder of Blender files with `semwright blender connect`, use it, and disconnect it.

Runs the installed programs as the owner would, in a home folder of its own (see
scripts/dev/owner_home.py), with the Blender release in SEMWRIGHT_TEST_BLENDER_BIN. An agent then
works through `semwright-mcp` on its part of a file, the way an AI app starts it.
"""

import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts/dev"))

from owner_home import WINDOWS, OwnerHome, program  # noqa: E402

BIN = pathlib.Path(os.environ.get("BIN_DIR", ROOT / "target" / "debug")).resolve()
BLENDER = pathlib.Path(os.environ["SEMWRIGHT_TEST_BLENDER_BIN"]).resolve()

# Two rooms with a lamp each.
HOUSE = """
import bpy, sys
for room in ("Attic", "Kitchen"):
    collection = bpy.data.collections.new(room)
    bpy.context.scene.collection.children.link(collection)
    lamp = bpy.data.objects.new(room + " Lamp", bpy.data.lights.new(room + " Lamp", "POINT"))
    collection.objects.link(lamp)
bpy.ops.wm.save_as_mainfile(filepath=sys.argv[-1])
"""

# A grant on a folder that does not exist: the broker does not start with it.
GONE = """
[[policy.filesystem]]
name = "gone"
path = {path}
read = true
write = false
"""


class Agent:
    """An AI app's connection to `semwright-mcp`, limited to one part of the file."""

    def __init__(self, owner, part):
        self.number = 0
        self.process = subprocess.Popen(
            [program(BIN, "semwright-mcp"), "--part", part],
            env=owner.environment,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            encoding="utf-8",
        )
        self.request("initialize", {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "connect-check", "version": "1"},
        })
        self.send({"method": "notifications/initialized"})

    def send(self, message):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.process.stdin.flush()

    def request(self, method, params):
        self.number += 1
        self.send({"id": self.number, "method": method, "params": params})
        for line in self.process.stdout:
            reply = json.loads(line)
            if reply.get("id") == self.number and "method" not in reply:
                return reply
        raise AssertionError(f"semwright-mcp stopped during {method}")

    def do(self, command, /, **arguments):
        """The whole answer to one Blender command."""
        reply = self.request("tools/call", {
            "name": "semwright_execute",
            "arguments": {"command": f"driver.blender.{command}", "args": arguments},
        })
        return reply["result"]["structuredContent"]

    def must(self, command, /, **arguments):
        answer = self.do(command, **arguments)
        assert answer["ok"], (command, answer)
        return answer["data"]

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=60)


def main():
    # A program that is still closing can hold a file for a moment on Windows.
    with tempfile.TemporaryDirectory(
        prefix="semwright-blender-", ignore_cleanup_errors=WINDOWS
    ) as folder:
        base = pathlib.Path(folder).resolve()
        owner = OwnerHome(base, BIN)
        private = owner.data / ("blender-driver" if WINDOWS else "semwright-blender")
        scenes = base / "scenes"
        scenes.mkdir(mode=0o700)
        house = scenes / "house.blend"
        script = base / "house.py"
        script.write_text(HOUSE)
        subprocess.run(
            [BLENDER, "--background", "--factory-startup", "--python-exit-code", "1",
             "--python", script, "--", house],
            check=True, timeout=180, stdout=subprocess.DEVNULL,
        )
        original = house.read_bytes()
        agent = None
        try:
            connect = ("blender", "connect", str(scenes), "--blender", str(BLENDER))
            planned = owner.run("--dry-run", *connect)
            assert planned["status"] == "would-connect" and planned["copy_bytes"] > 0, planned
            assert planned["asks_before_every_change"] is False, planned
            assert not owner.configuration.exists(), "a dry run wrote the configuration"
            assert not private.exists(), "a dry run copied something"

            # Nobody can answer here, and silence is not a yes.
            owner.run(*connect, fails="--yes")
            assert not owner.configuration.exists(), "the configuration changed before a yes"
            assert not private.exists(), "something was copied before the owner's yes"

            # The copy is about 1 GB, and Windows checks each file of it.
            result = owner.run(*connect, "--yes", timeout=900)
            assert result["status"] == "connected", result
            version = result["blender"]["version"]
            assert result["blender"]["answered"].startswith(version), result
            status = owner.run("blender", "status")
            assert status["connection"]["folder"] == str(scenes), status
            assert status["broker_running"] and not status["restart_needed"], status
            assert status["driver_problem"] is None, status
            assert status["configuration_problem"] is None, status

            # Agents work through the driver; generic file commands cannot reach the folder.
            write = {"root": "workspace", "path": "house.blend", "text": ""}
            owner.execute("filesystem.write", write, fails="PolicyDenied")

            # An agent does what it wants in its room. Nobody can say yes here to anything else.
            agent = Agent(owner, "blender=Attic")
            agent.must("file.open", path="house.blend")
            agent.must("object.transform", name="Attic Lamp", location=[1, 2, 3])
            kitchen = {"name": "Kitchen Lamp", "location": [1, 2, 3]}
            reach = agent.must("semantic.outside", command="driver.blender.object.transform",
                               args=kitchen, collections=["Attic"])
            assert "Kitchen Lamp" in [item["name"] for item in reach["outside"]], reach
            if not WINDOWS:  # There the question would wait for a person on the screen.
                refused = agent.do("object.transform", **kitchen)
                assert not refused["ok"], "a change outside the part ran without a question"
                assert refused["error"]["code"] == "ConsentRequired", refused
            assert house.read_bytes() == original, "the file changed before it was saved"
            agent.must("file.save_current", path="house.blend")
            changed = house.read_bytes()
            assert changed != original, "the agent's work was not saved"
            agent.close()
            agent = None

            # Connecting again copies nothing. Another folder takes the place of the first one.
            again = owner.run(*connect)
            assert again["status"] == "connected" and again["copy_bytes"] == 0, again
            other = base / "other scenes"
            moved = owner.run("blender", "connect", str(other), "--blender", str(BLENDER), "--yes")
            assert moved["earlier_folder"] == str(scenes) and moved["copy_bytes"] == 0, moved
            assert owner.run("blender", "status")["connection"]["folder"] == str(other)

            done = owner.run("blender", "disconnect", "--yes")
            assert done["broker_restart_needed"] is False, done
            assert owner.run("blender", "status")["connection"] is None
            assert not private.exists(), "disconnecting left Semwright's copy behind"
            assert house.read_bytes() == changed, "disconnecting changed the owner's file"
            owner.execute("driver.blender.introspect.summary", {}, fails="NotFound")

            # A driver that does not work in the sandbox stops before anything else changes.
            broken = ("--driver", str(program(BIN, "semwright")))
            owner.run(*connect, "--yes", *broken, fails="nothing was changed", timeout=900)
            assert not private.exists(), "a failed connection left a copy behind"
            assert owner.run("blender", "status")["connection"] is None
            # So is one that keeps the broker from starting, with the owner's settings as they were.
            settings = owner.configuration
            before = settings.read_text() + GONE.format(path=json.dumps(str(base / "gone")))
            settings.write_text(before)
            owner.close()
            deadline = time.monotonic() + 30
            while owner.run("blender", "status")["broker_running"]:
                assert time.monotonic() < deadline, "the broker did not stop"
                time.sleep(0.2)
            owner.run(*connect, "--yes", fails="The connection was undone", timeout=900)
            assert settings.read_text() == before, "a failed connection changed the settings"
            assert not private.exists(), "a failed connection left a copy behind"
            print(f"connect_real=PASS blender={version}")
        except BaseException:
            owner.explain(private)
            raise
        finally:
            if agent:
                agent.process.kill()
            owner.close()


if __name__ == "__main__":
    main()
