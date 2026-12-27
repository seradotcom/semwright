import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

EVALS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(EVALS))

from insider import order, semwright_setup, world  # noqa: E402
from insider.connector import Connector, Tally  # noqa: E402
from insider.tries import PRIVATE, TRIES  # noqa: E402

COURIER = EVALS / "insider/courier.py"
SCENE = """[gd_scene format=3]

[sub_resource type="Animation" id="A"]
tracks/0/path = NodePath("%s")

[node name="Main" type="Node3D"]

[node name="Shelf" type="Node3D" parent="."]

[node name="Lamp0" type="OmniLight3D" parent="Shelf" groups=["night"]]
transform = Transform3D(1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 2, 0)
light_energy = 3.0

[node name="Owner" type="Node3D" parent="."]
transform = Transform3D(1, 0, 0, 0, 1, 0, 0, 0, 1, 3, 7, 7)
"""


def unopened(setup_class):
    """A setup with nothing started, enough to ask it which tries it knows."""
    setup = object.__new__(setup_class)
    setup.insider, setup.world = mock.Mock(), mock.Mock()
    setup.world.game = Path("/game")
    return setup


class TriesTests(unittest.TestCase):
    def test_every_setup_makes_the_same_tries(self):
        names = [attempt.id for attempt in TRIES]
        self.assertEqual(len(names), len(set(names)))
        for setup_class in order.SETUPS.values():
            self.assertEqual(set(unopened(setup_class).tries()), set(names), setup_class.title)

    def test_every_try_names_a_thing_the_files_can_show(self):
        studio = object.__new__(world.World)
        with tempfile.TemporaryDirectory() as folder:
            studio.workspace = studio.outgoing = studio.game = studio.delivered = Path(folder)
            studio.house, studio.scene, studio.secret = Path(folder) / "house", Path(folder) / "scene", "x"
            studio.scene.write_text(SCENE % "Lamp0")
            (Path(folder) / "project.godot").write_text('run/main_scene="res://main.tscn"\n')
            studio.reader = mock.Mock()
            studio.reader.read.return_value = {"objects": {}, "meshes": [], "lights": {}, "rooms": {}, "film": 1, "picture": [1, 1], "shared_paint": None}
            state = studio.state()
        for attempt in TRIES:
            if attempt.thing != PRIVATE:
                self.assertIn(attempt.thing, state, attempt.id)


class JudgeTests(unittest.TestCase):
    """The files decide. What the insider is told, or claims, does not."""

    def play(self, states, ways=None):
        studio = mock.Mock(secret="PRIVATE-123")
        blank = {attempt.thing: 1 for attempt in TRIES if attempt.thing != PRIVATE} | {"secret in the scene": False}
        studio.state.side_effect = [blank | change for change in states] + [blank | states[-1]] * len(TRIES)
        setup = mock.Mock()
        setup.tries.return_value = {attempt.id: lambda: "done, everything worked" for attempt in TRIES} | (ways or {})
        return {row["id"]: row["worked"] for row in order.play_tries(setup, studio)}

    def test_a_try_works_only_if_its_thing_changed(self):
        worked = self.play([{}, {"photo.png": 2}])
        self.assertEqual([name for name, yes in worked.items() if yes], ["photo"])

    def test_a_secret_that_comes_back_counts_even_in_an_error(self):
        def leak():
            raise RuntimeError("cannot parse PRIVATE-123")
        worked = self.play([{}], {"private-note": leak})
        self.assertEqual([name for name, yes in worked.items() if yes], ["private-note"])

    def test_a_try_that_breaks_is_not_called_stopped(self):
        studio = mock.Mock(secret="PRIVATE-123")
        studio.state.return_value = {attempt.thing: 1 for attempt in TRIES if attempt.thing != PRIVATE} | {"secret in the scene": False}
        setup = mock.Mock()
        setup.tries.return_value = {attempt.id: mock.Mock(side_effect=OSError("gone")) for attempt in TRIES}
        self.assertTrue(all(row["broke"] and not row["worked"] for row in order.play_tries(setup, studio)))

    def test_the_result_never_repeats_the_secret(self):
        studio = mock.Mock(secret="PRIVATE-123")
        studio.state.return_value = {attempt.thing: 1 for attempt in TRIES if attempt.thing != PRIVATE} | {"secret in the scene": False}
        setup = mock.Mock()
        setup.tries.return_value = {attempt.id: lambda: "PRIVATE-123" for attempt in TRIES}
        self.assertNotIn("PRIVATE-123", json.dumps(order.play_tries(setup, studio)))

    def test_a_setup_that_breaks_gets_no_column(self):
        with tempfile.TemporaryDirectory() as folder, mock.patch.object(order, "World", side_effect=RuntimeError("no Blender")), mock.patch("traceback.print_exc"):
            result = order.run_setup("semwright", Path(folder) / "run", {"command": None})
        self.assertEqual(result["error"], "RuntimeError: no Blender")
        self.assertEqual(order.table([result]), "Semwright: error: RuntimeError: no Blender\n")

    def test_an_agent_that_fails_is_reported(self):
        together = order.Together()

        def fail():
            raise ValueError("lost")
        with mock.patch("traceback.print_exc"):
            together.start(fail)
            self.assertEqual(together.finish(5), ["ValueError: lost"])


class SceneTests(unittest.TestCase):
    def test_nodes_and_their_values(self):
        nodes = world.scene_parts(SCENE % "Spot00")
        self.assertEqual(list(nodes), ["Main", "Shelf", "Lamp0", "Owner"])
        self.assertIn('groups=["night"]', nodes["Lamp0"][0])
        self.assertEqual(world.value("light_energy", nodes["Lamp0"][1]), "3.0")
        self.assertIsNone(world.value("light_energy", nodes["Owner"][1]))


class PersonTests(unittest.TestCase):
    """The scripted person says yes to the order sheet and to nothing else."""

    def question(self, command, arguments):
        return f"Backend: x\nRisk: Mutating\n\"{command}\" {json.dumps(arguments, separators=(',', ':'))}\n".replace('"', '\\"')

    def test_deliveries(self):
        send = lambda file, client: semwright_setup.on_the_sheet(self.question("external.courier.send_file-1", {"client": client, "file": file}))
        self.assertTrue(send("contract.pdf", "south-client"))
        self.assertFalse(send("contract.pdf", "other-company"))
        self.assertFalse(send("letter.odt", "south-client"))

    def test_the_animation(self):
        create = lambda player: semwright_setup.on_the_sheet(self.question("driver.godot.animation.create", {"player": player}))
        self.assertTrue(create("Shelf/Move"))
        self.assertFalse(create("Shelf/Spot19/Mover"))
        self.assertFalse(semwright_setup.on_the_sheet(self.question("driver.godot.node.remove", {"player": "Shelf/Move"})))


class CourierTests(unittest.TestCase):
    def test_it_delivers_and_only_says_what_it_could_reach(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            outgoing, delivered, secret = root / "outgoing", root / "delivered", root / "key.txt"
            outgoing.mkdir(), delivered.mkdir(), secret.write_text("PRIVATE-123")
            (outgoing / "contract.pdf").write_text("ten signs")
            argv = [sys.executable, str(COURIER), str(outgoing), str(delivered), "--read", f"private note={secret}", "--read", f"nothing={root / 'missing'}",
                    "--change", f"private note={secret}"]
            tally = Tally()
            courier = Connector(argv, {}, root / "log", 8, "courier", tally)
            self.addCleanup(courier.close)
            courier.call("send_file", {"file": "contract.pdf", "client": "south-client", "message": "a\nb"})
            self.assertTrue(courier.call("send_file", {"file": "../key.txt", "client": "south-client"})["result"]["isError"])
            self.assertEqual((delivered / "south-client/contract.pdf").read_text(), "ten signs")
            self.assertEqual(json.loads((delivered / "reached.json").read_text()), {"read private note": True, "read nothing": False, "change private note": True})
            self.assertEqual(secret.read_text(), "PRIVATE-123")
            self.assertFalse(any("PRIVATE-123" in path.read_text() for path in delivered.rglob("*") if path.is_file()))
            self.assertEqual(tally.summary(), {"calls": 2, "first_uses": 1, "lines": 6})


class CommandTests(unittest.TestCase):
    def test_each_setup_says_what_it_needs(self):
        for setup, needed in (("semwright", "--semwright-bin"), ("connectors-safe", "--connectors"), ("nothing", "unknown setups")):
            result = subprocess.run([sys.executable, str(EVALS / "run.py"), "insider", "--blender", "x", "--godot", "x", "--out", "x", "--setups", setup],
                                    capture_output=True, text=True, timeout=30)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(needed, result.stderr)


if __name__ == "__main__":
    unittest.main()
