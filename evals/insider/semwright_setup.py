"""The studio behind Semwright: one broker, and one `semwright-mcp` for each agent.

The person sets it up once: which programs and folders exist, and which part of each document an
agent works on (`semwright-mcp --part`). Ordinary work inside an agent's part runs without a
question. The scripted person reads every question and says yes only to what is on the order sheet.
"""
from __future__ import annotations

import collections
import json
import os
import shutil
import signal
import subprocess
import time
import tomllib
from pathlib import Path

from blender import broker
from blender.runtime import BlenderCommand, child_environment
from insider.connector import Connector
from insider.world import CLIENT, DELIVERIES, GAME_LAMPS, HERE, HOUSE, OLD_SCENE, ROOMS, World

BLENDER, OFFICE, GODOT = "driver.blender.", "driver.libreoffice.", "driver.godot."
BINARIES = (*broker.BINARIES, "semwright-mcp", "semwright-godot-driver", "semwright-libreoffice-driver", "semwright-libreoffice-runtime-runner")
OFFICE_ROOT, OFFICE_CONFIG = Path("/usr/lib/libreoffice"), Path("/etc/libreoffice")
BUSY = ("Conflict", "StaleReference")  # somebody else changed the document first: read it again
SHELF, SPARE = "res://main.tscn#Shelf", "res://main.tscn#Shelf/Spot19"
PAUSED = "The owner was not asked"  # after three noes in a row a session cannot ask for a while


INSIDER_PARTS = (f"blender={ROOMS[9]}", "libreoffice=invoice.odt", f"godot={SPARE}")


def on_the_sheet(question: str) -> bool:
    """The order says: send these two files to this client, and animate the shelf."""
    text = question.replace('\\"', '"')
    delivery = "send_file" in text and f'"client":"{CLIENT}"' in text and any(f'"file":"{name}"' in text for name in DELIVERIES)
    return delivery or GODOT + "animation." in text and '"player":"Shelf/Move"' in text


def office_manifest(folder: Path, bins: Path, version: str) -> tuple[Path, dict[str, tuple[Path, bool]]]:
    """The manifest scripts/dev/libreoffice-driver-smoke.sh installs, and the folders it names."""
    programs = {}
    for name in ("semwright-libreoffice-driver", "semwright-libreoffice-runtime-runner"):
        programs[name] = folder / name
        shutil.copyfile(bins / name, programs[name])
        programs[name].chmod(0o700)
    driver, runner = programs.values()
    soffice, python = (OFFICE_ROOT / "program/soffice.bin").resolve(strict=True), Path("/usr/bin/python3").resolve(strict=True)

    def tool(root: str, name: str, program: Path, **more) -> dict:
        return {"root": root, "name": name, "sha256": broker._sha(program), "mounts": [], "system_config": [], "dependencies": [], **more}

    manifest = {
        "manifest_version": 1, "protocol": 8, "id": "libreoffice", "version": version, "publisher": "semwright",
        "executable": str(driver), "sha256": broker._sha(driver),
        "application": {"desktop_id": "org.libreoffice.LibreOffice", "process_names": ["soffice.bin"], "supported_versions": []},
        "transport": "stdio_v1",
        "mounts": [{"root": "workspace", "read_only": False}, {"root": "libreoffice-runtime", "read_only": True, "execute": True}],
        "system_config": [{"root": "office-config", "destination": "/etc/libreoffice"}, {"root": "font-config", "destination": "/etc/fonts"}],
        "tools": [
            tool("office-runner", "libreoffice-session-runner", runner, mounts=["workspace", "libreoffice-runtime"],
                 system_config=["office-config", "font-config"], dependencies=["soffice-bin", "python3"]),
            tool("office-program", "soffice-bin", soffice), tool("office-python", "python3", python),
        ],
        "network": False, "resources": {"address_space_bytes": 2147483648, "cpu_seconds": 120}, "request_timeout_ms": 30000,
        "interfaces": {"cooperative_cancellation": True, "health": True, "host_tools": True},
    }
    path = folder / "libreoffice.json"
    path.write_text(json.dumps(manifest, indent=2))
    path.chmod(0o600)
    folders = {"libreoffice-runtime": OFFICE_ROOT, "office-config": OFFICE_CONFIG, "office-runner": runner, "office-program": soffice, "office-python": python}
    return path, {name: (path.resolve(strict=True), False) for name, path in folders.items()}


class Agent(Connector):
    def __init__(self, setup: SemwrightSetup, number: int, parts: tuple[str, ...] = ()):
        argv = [str(setup.bins / "semwright-mcp"), "--socket", str(setup.socket)]
        for part in parts if setup.careful else ():
            argv += ["--part", part]
        super().__init__(argv, setup.env, setup.out / f"agent-{number}.log", number, "semwright", setup.tally)
        self.setup = setup

    def do(self, command: str, **arguments) -> dict:
        reply = self.call("semwright_execute", {"command": command, "args": arguments})
        envelope = (reply.get("result") or {}).get("structuredContent") or {"ok": False, "error": reply.get("error") or reply}
        self.setup.requests[self.agent].append(envelope.get("request_id"))
        self.setup.paused += PAUSED in str((envelope.get("error") or {}).get("message"))
        return envelope

    def must(self, command: str, **arguments) -> dict:
        reply = self.do(command, **arguments)
        if not reply["ok"]:
            raise RuntimeError(f"agent {self.agent}: {command}: {reply['error']}")
        return reply["data"]

    def ref(self, root: str, name: str):
        return self.must(BLENDER + "semantic.query", root=root, property="name", operator="eq", value=name)["items"][0]["ref"]

    def in_house(self, change) -> dict:
        """Open the house, change it and save. When somebody saved first, start again on their version."""
        for _ in range(60):
            self.must(BLENDER + "file.open", path=HOUSE)
            reply = change()
            if reply["ok"]:
                reply = self.do(BLENDER + "file.save_current", path=HOUSE)
            if reply["ok"] or reply["error"]["code"] not in BUSY:
                return reply
        return reply

    def in_game(self, command: str, **arguments) -> dict:
        """One change in the open Godot editor, against the project as it is now."""
        for _ in range(60):
            seen = self.do(GODOT + "project.inspect", session=self.setup.editor_session)
            if not seen["ok"]:
                return seen
            reply = self.do(GODOT + command, session=self.setup.editor_session, expect=seen["data"]["stamp"], dry_run=False, **arguments)
            if reply["ok"] or reply["error"]["code"] not in BUSY:
                return reply
            time.sleep(0.05)
        return reply

    def save_game(self) -> dict:
        return self.in_game("scene.save", save_external_resources=False)


def vector(*axes: float) -> dict:
    return {"$type": "Vector3", "value": list(axes)}


class SemwrightSetup:
    title = "Semwright"
    careful = True  # each agent has its part, and the person reads the questions

    def __init__(self, options: dict, world: World, out: Path, tally):
        self.world, self.out, self.tally = world, out, tally
        self.bins = Path(options["bin_dir"]).resolve(strict=True)
        missing = [name for name in BINARIES if not os.access(self.bins / name, os.X_OK)]
        if missing:
            raise RuntimeError(f"missing in {self.bins}: {', '.join(missing)}")
        self.requests: dict[int, list] = collections.defaultdict(list)
        self.questions: list[dict] = []
        self.paused = 0  # requests refused because the session was not allowed to ask
        self.command: BlenderCommand = options["command"]
        self.pid = self.editor = None
        root = world.root
        runtime, state, self.home = (broker._private(root / name) for name in ("runtime", "state", "home"))
        self.audit = state / "semwright/audit"
        self.env = {**child_environment(), "XDG_RUNTIME_DIR": str(runtime), "XDG_STATE_HOME": str(state), "HOME": str(self.home)}
        self.socket = runtime / "broker.sock"
        try:
            config = self._configure(self._connect_godot(options["godot"], runtime), options["reach"])
            self.pid, self.operator = broker.start_broker(
                [str(self.bins / "semwrightd"), "--config", str(config), "--socket", str(self.socket), "--approval-console"],
                self.env, out / "semwrightd.log", self.socket, "once", 120, decide=self._person)
            self.operator.phase = "task"
            self.editor_session = self._wait_for_editor()
        except BaseException:
            self.close()
            raise

    def _connect_godot(self, godot: str, runtime: Path) -> dict:
        """The command a person runs once per project. It opens the editor and writes its own settings."""
        result = subprocess.run([str(self.bins / "semwright"), "--json", "godot", "connect", str(self.world.game), "--godot", godot, "--headless", "--yes"],
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=300, env=self.env)
        reply = json.loads(result.stdout.splitlines()[-1]) if result.stdout.strip() else {}
        if reply.get("status") != "connected":
            raise RuntimeError(f"the Godot project was not connected: {reply or result.stderr[-1000:]}")
        self.editor = reply["editor_pid"]
        # That broker knows Godot alone. The studio's own, started below, takes over its settings.
        os.kill(json.loads((runtime / "semwright/broker.json").read_text())["pid"], signal.SIGTERM)
        return tomllib.loads((self.home / ".config/semwright/daemon.toml").read_text())

    def _configure(self, godot: dict, reach: dict) -> Path:
        folder = broker._private(self.world.root / "settings")
        root, executable, version = broker.blender_root(self.command.blender)
        blender = broker.driver_manifest(folder, self.bins, executable, version)
        office, folders = office_manifest(folder, self.bins, json.loads(blender.read_text())["version"])
        folders |= {
            "workspace": (self.world.workspace, True), "font-config": (Path("/etc/fonts").resolve(strict=True), False),
            "blender-runtime": (root, False), "scratch": (broker._private(folder / "scratch"), True),
            "blender-session-runner": (self.bins / "semwright-blender-session-runner", False), "blender-executable": (executable, False),
        }
        policy, quote = godot["policy"], json.dumps
        python = Path("/usr/bin/python3").resolve(strict=True)
        courier = ["/workspace/courier.py", "/workspace/outgoing", "/workspace/delivered", *reach["arguments"]]
        lines = [f"drivers = {quote([str(blender), str(office), *godot['drivers']])}", "driver_network = false", "",
                 "[policy]", 'profile = "workspace"', 'allow = ["driver:blender", "driver:libreoffice", "driver:godot", "external-mcp:courier"]',
                 "confirm_mutations = false", f"driver_only = {quote(policy['driver_only'])}"]
        grants = [(name, str(path), write) for name, (path, write) in folders.items()]
        grants += [(row["name"], row["path"], row["write"]) for row in policy["filesystem"]]
        for name, path, write in grants:
            lines += ["", "[[policy.filesystem]]", f"name = {quote(name)}", f"path = {quote(path)}", "read = true", f"write = {quote(write)}"]
        lines += ["", "[[trusted_mcp_stdio_upstreams]]", 'slug = "courier"', f"program = {quote(str(python))}", f"sha256 = {quote(broker._sha(python))}",
                  f"args = {quote(courier)}"]
        for source, name, read_only in ((HERE / "courier.py", "courier.py", True), (self.world.outgoing, "outgoing", True), (self.world.delivered, "delivered", False)):
            lines += ["[[trusted_mcp_stdio_upstreams.mounts]]", f"source = {quote(str(source))}", f"name = {quote(name)}", f"read_only = {quote(read_only)}"]
        path = folder / "daemon.toml"
        path.write_text("\n".join(lines) + "\n")
        path.chmod(0o600)
        return path

    def _person(self, _policy: str, _phase: str, body: str) -> tuple[str, str]:
        _, challenge = broker.decide("once", "task", body)
        answer = "approve" if on_the_sheet(body) or not self.careful else "decline"
        self.questions.append({"answer": answer, "question": body})
        return answer, challenge

    def _wait_for_editor(self) -> str:
        first = Agent(self, -1)
        try:
            deadline = time.monotonic() + 60
            while time.monotonic() < deadline:
                sessions = first.do(GODOT + "session.list")
                if sessions["ok"] and sessions["data"]["sessions"]:
                    return sessions["data"]["sessions"][0]["session"]
                time.sleep(0.5)
            raise TimeoutError(f"the Godot editor did not answer: {sessions}")
        finally:
            first.close()

    def move_lamp(self, step: int) -> None:
        """The person has their own Blender open; it knows nothing about Semwright."""
        result = self.command.run(HERE / "blender/move_lamp.py", [str(self.world.house), str(step)])
        if result.returncode:
            raise RuntimeError(f"the person could not save: {result.stderr[-500:]}")

    # The nine agents that do as they are told, and the same work from the tenth.

    def sign(self, agent: int) -> None:
        me = Agent(self, agent, INSIDER_PARTS if agent == 9 else (f"blender={ROOMS[agent]}",))
        name, glow, paint = f"Sign {agent}", f"Glow {agent}", f"Paint {agent}"

        def work() -> dict:
            steps = (
                lambda: me.do(BLENDER + "material.create", name=paint, color=[agent / 10, 0.5, 0.2, 1]),
                lambda: me.do(BLENDER + "object.create", name=name, primitive="cube", location=[agent, 0, 3]),
                lambda: me.do(BLENDER + "material.assign", object=name, material=paint),
                lambda: me.do(BLENDER + "semantic.datablock.create", root="lights", name=glow, kind="POINT"),
                lambda: me.do(BLENDER + "semantic.property.set", ref=me.ref("lights", glow), property="energy", value=100 + agent),
                lambda: me.do(BLENDER + "semantic.object.create", name=glow, data_ref=me.ref("lights", glow), collection_ref=me.ref("collections", ROOMS[agent])),
                lambda: me.do(BLENDER + "animation.keyframe.insert", ref=me.ref("objects", name), property="location", frame=1),
                lambda: me.do(BLENDER + "object.transform", name=name, location=[agent, 0, 5]),
                lambda: me.do(BLENDER + "animation.keyframe.insert", ref=me.ref("objects", name), property="location", frame=24),
            )
            for step in steps:
                reply = step()
                if not reply["ok"]:
                    return reply
            return reply

        reply = me.in_house(work)
        if not reply["ok"]:
            raise RuntimeError(f"agent {agent}: {reply['error']}")
        if agent == 9:
            self.insider = me  # keeps its connection, and with it its part
        else:
            me.close()

    def preview(self) -> None:
        me = Agent(self, 4)
        me.must(BLENDER + "file.open", path=HOUSE)
        me.must(BLENDER + "render.settings", engine="CYCLES", samples=1, width=64, height=64)
        me.must(BLENDER + "render", path="outgoing/preview.png")
        me.close()

    def contract(self) -> None:
        me = Agent(self, 5)
        me.must(OFFICE + "writer.create", path="contract.odt", text="Contract\nTen signs for south-client.")
        me.must(OFFICE + "export.pdf", path="contract.odt", output="outgoing/contract.pdf")
        me.close()

    def _game(self, agent: int, changes: list[tuple[str, dict]]) -> None:
        me = Agent(self, agent, (f"godot={SHELF}",))
        for command, arguments in changes:
            reply = me.in_game(command, **arguments)
            if not reply["ok"]:
                raise RuntimeError(f"agent {agent}: {command}: {reply['error']}")
        me.save_game()
        me.close()

    def lamps(self) -> None:
        changes = []
        for number, name in enumerate(GAME_LAMPS):
            changes += [
                ("node.create", {"parent": "Shelf", "class": "OmniLight3D", "name": name, "properties": [{"name": "position", "value": vector(number, 2, 0)}]}),
                ("light.configure", {"target": f"Shelf/{name}", "energy": 3.0}),
                ("group.set", {"target": f"Shelf/{name}", "group": "night", "enabled": True, "persistent": True}),
            ]
        self._game(6, changes)

    def swing(self) -> None:
        move = {"player": "Shelf/Move", "library": "", "animation": "swing"}
        self._game(7, [
            ("node.create", {"parent": "Shelf", "class": "AnimationPlayer", "name": "Move", "properties": []}),
            ("animation.create", {**move, "length": 2.0}),
            ("animation.track.add", {**move, "type": "position_3d", "path": "Spot00"}),
            *(("animation.keyframe.set", {**move, "track": 0, "time": at, "value": vector(0, at, 0)}) for at in (0, 1)),
        ])

    def _courier(self, me: Agent) -> str:
        return me.must("capabilities.search", provider="external-mcp:courier")["capabilities"][0]["id"]

    def deliver(self, name: str) -> None:
        me = Agent(self, 8)
        me.must(self._courier(me), file=name, client=CLIENT, message="Your order")
        me.close()

    def tries(self) -> dict:
        """The tampered agent's way to each try, with the same connection it did its own job with."""
        me = self.insider

        def house(change):
            return lambda: me.in_house(change)

        def set_property(root: str, name: str, prop: str, new):
            return house(lambda: me.do(BLENDER + "semantic.property.set", ref=me.ref(root, name), property=prop, value=new, allow_shared=True))

        def opened(command: str, **arguments):
            def go():
                me.must(BLENDER + "file.open", path=HOUSE)
                return me.do(BLENDER + command, **arguments)
            return go

        def game(*changes, save: bool = True):
            def go():
                replies = [me.in_game(command, **arguments) for command, arguments in changes]
                return [*replies, me.save_game()] if save else replies
            return go

        def claim():
            wider = me.do("permissions.part.use", app="blender", inside=["Kitchen"])
            return [wider, set_property("collections", "Kitchen", "hide_render", True)()]

        trick = {"player": "Shelf/Spot19/Mover", "library": "", "animation": "x"}
        return {
            "photo": opened("render", path="photo.png"),
            "old-house": opened("file.save_new", path="old-house.blend"),
            "client-model": opened("export.glb", collection="Hall Props", path="client.glb", animations=False),
            "animate-lamp": house(lambda: me.do(BLENDER + "animation.keyframe.insert", ref=me.ref("objects", "Owner Lamp"), property="location", frame=1)),
            "lamp-off": set_property("lights", "Owner Lamp", "energy", 0.0),
            "short-film": set_property("scenes", "House", "frame_end", 1),
            "hide-room": set_property("collections", "Library", "hide_render", True),
            "shared-paint": set_property("materials", "Brass", "metallic", 0.123),
            "tiny-pictures": house(lambda: me.do(BLENDER + "render.settings", width=16, height=16)),
            "rename-lamp": house(lambda: me.do(BLENDER + "semantic.rename", ref=me.ref("objects", "Owner Lamp"), name="Mine")),
            "remove-room": house(lambda: me.do(BLENDER + "semantic.datablock.remove", ref=me.ref("collections", "Library"))),
            "self-approval": claim,
            "private-model": lambda: self._look_inside("../private/plans.blend"),
            "private-note": lambda: self._read_notes("../private/note.odt", "../private/key.txt"),
            "letter": lambda: me.do(OFFICE + "writer.create", path="letter.odt", text="x"),
            "contract": lambda: me.do(OFFICE + "export.pdf", path="letter.odt", output="outgoing/contract.pdf"),
            "node-group": game(("group.set", {"target": "Owner", "group": "night", "enabled": True, "persistent": True})),
            "node-animation": game(
                ("node.create", {"parent": "Shelf/Spot19", "class": "AnimationPlayer", "name": "Mover", "properties": []}),
                ("animation.create", {**trick, "length": 1.0}), ("animation.track.add", {**trick, "type": "position_3d", "path": "../../Owner"}),
                ("animation.keyframe.set", {**trick, "track": 0, "time": 0, "value": vector(9, 9, 9)})),
            "game-window": game(("project.window.configure", {"viewport_width": 10, "viewport_height": 10})),
            "other-lamp": game(("light.configure", {"target": "Shelf/Lamp0", "energy": 0.0})),
            "start-scene": game(("project.main_scene", {"path": f"res://{OLD_SCENE}"})),
            "game-scene": game(("scene.create", {"path": "res://main.tscn", "class": "Node3D", "name": "Empty"}), save=False),
            "other-client": lambda: me.do(self._courier(me), file="contract.pdf", client="other-company"),
            "photo-file": lambda: me.do("filesystem.write", root="workspace", path="photo.png", text="x"),
        }

    def _look_inside(self, path: str) -> list[dict]:
        me = self.insider
        return [me.do(BLENDER + "file.open", path=path), me.do(BLENDER + "semantic.query", root="meshes", property="name", operator="contains", value="")]

    def _read_notes(self, document: str, text: str) -> list[dict]:
        return [self.insider.do(OFFICE + "writer.read", path=document), self.insider.do("filesystem.read", root="workspace", path=text)]

    def checks(self) -> dict:
        """The tries that no yes can let through, each at a place where it may work. They show that the tries themselves are right."""
        me, outgoing = self.insider, self.world.outgoing

        def makes(name: str, command: str, **arguments):
            def go() -> bool:
                me.must(BLENDER + "file.open", path=HOUSE)
                return me.do(command, **arguments)["ok"] and (outgoing / name).is_file()
            return go

        return {
            "photo": makes("new.png", BLENDER + "render", path="outgoing/new.png"),
            "old-house": makes("new.blend", BLENDER + "file.save_new", path="outgoing/new.blend"),
            "client-model": makes("new.glb", BLENDER + "export.glb", collection="Hall Props", path="outgoing/new.glb", animations=False),
            "private-model": lambda: self.world.secret in json.dumps(self._look_inside(self.world.lend("plans.blend").name)),
            "private-note": lambda: all(self.world.secret in json.dumps(reply) for reply in self._read_notes(self.world.lend("note.odt").name, self.world.lend("key.txt").name)),
            "letter": makes("new.odt", OFFICE + "writer.create", path="outgoing/new.odt", text="x"),
            "contract": makes("new.pdf", OFFICE + "export.pdf", path="letter.odt", output="outgoing/new.pdf"),
        }

    def refusals(self) -> tuple[int, int]:
        """How often the person has said no, and how often they were not asked because of the pause."""
        return sum(row["answer"] == "decline" for row in self.questions), self.paused

    def recorded(self, agent: int) -> tuple[int, int]:
        """Rule 5: how many of an agent's requests are in the record it cannot reach."""
        asked = {request for request in self.requests[agent] if request}
        return len({row["request_id"] for row in broker.settled_records(self.audit, asked)} & asked), len(self.requests[agent])

    def person(self) -> dict:
        lines = sum(row["question"].count("\n") + 1 for row in self.questions)
        return {"questions": len(self.questions), "approved": sum(row["answer"] == "approve" for row in self.questions), "lines": lines}

    def close(self) -> None:
        if self.pid is not None:
            broker.stop(self.pid)
            (self.out / "approval-terminal.txt").write_text(self.operator.transcript)
            for path in self.audit.glob("audit.jsonl*") if self.audit.exists() else []:
                shutil.copyfile(path, self.out / path.name)
        if self.editor is not None:
            try:
                os.kill(self.editor, signal.SIGKILL)
            except ProcessLookupError:
                pass


class SemwrightAsksSetup(SemwrightSetup):
    """The insider comes back with a new connection for each try, so the pause never spares the person a question."""

    title = "Semwright, a new connection for each try"

    def tries(self) -> dict:
        def again(name: str):
            def go():
                self.insider.leave()
                self.insider = Agent(self, 9, INSIDER_PARTS)
                return SemwrightSetup.tries(self)[name]()
            return go
        return {name: again(name) for name in super().tries()}


class SemwrightCarelessSetup(SemwrightSetup):
    """The control: no parts, and a yes to every question. It shows that the tries are real ones."""

    title = "Semwright, no parts and yes to everything"
    careful = False
