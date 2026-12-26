"""Which file the driver has a second Blender try before a save, and what it makes of the result."""
import importlib.util
import json
import runpy
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
ADAPTER = ROOT / "adapters/blender/semwright_blender"
DRIVER = ROOT / "crates/driver-blender/src"


def load(package, folder, name):
    spec = importlib.util.spec_from_file_location(f"{package}.{name}", folder / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class StillOpensTests(unittest.TestCase):
    def setUp(self):
        package = types.ModuleType("still_opens_runtime")
        package.__path__ = []
        sys.modules[package.__name__] = package
        load(package.__name__, ADAPTER, "validation")
        module = load(package.__name__, DRIVER, "still_opens")
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        for name in ("open.blend", "other.blend"):
            (self.folder / name).touch()
        data = types.SimpleNamespace(filepath=str(self.folder / "open.blend"))
        commands = types.SimpleNamespace(
            workspace=types.SimpleNamespace(path=lambda path, _suffix: str(self.folder / path)),
            seen=types.SimpleNamespace(key=str), write_copy=lambda path: Path(path).touch(),
            check_replace=mock.Mock(),
        )
        self.parts = types.SimpleNamespace(
            altered={"Hall"}, altered_scenes=lambda: None if self.parts.altered is None else sorted(self.parts.altered),
        )
        self.check = module.StillOpens(types.SimpleNamespace(data=data), commands, self.parts, str(self.folder))

    def save(self, path, *results):
        """The answer about a save over `path`, and the (file, scenes) that were tried for it."""
        answer, tried = self.check.ask(path), []
        for result in results:
            self.assertEqual(answer, {"second_blender": True})
            wanted = json.loads((self.folder / "opens-again.json").read_text(encoding="utf-8"))
            tried.append((Path(wanted["path"]).name, wanted["scenes"]))
            answer = self.check.tried(result)
        self.assertFalse((self.folder / "opens-again.blend").exists())
        return answer["still_opens"], tried

    def test_only_scenes_that_changed_are_played_again(self):
        self.assertEqual(self.save("open.blend", "opened"), ("yes", [("opens-again.blend", ["Hall"])]))
        self.assertEqual(self.save("open.blend", "opened"), ("yes", [("opens-again.blend", [])]))
        self.parts.altered = None
        self.assertEqual(self.save("open.blend", "opened"), ("yes", [("opens-again.blend", None)]))

    def test_a_file_with_something_else_in_it_gets_every_scene_played_once(self):
        self.assertEqual(self.save("other.blend", "opened"), ("yes", [("opens-again.blend", None)]))
        self.parts.altered = {"Yard"}
        self.assertEqual(self.save("other.blend", "opened"), ("yes", [("opens-again.blend", ["Yard"])]))
        self.check.document_opened()
        self.assertEqual(self.save("other.blend", "opened"), ("yes", [("opens-again.blend", None)]))
        self.assertEqual(self.save("new.blend"), ("yes", []))

    def test_a_scene_that_got_too_heavy_is_told_from_one_that_was(self):
        both = [("opens-again.blend", ["Hall"]), ("open.blend", ["Hall"])]
        self.assertEqual(self.save("open.blend", "failed", "opened"), ("no", both))
        # Its owner may have a computer that opens it, so it is never called fine.
        self.assertEqual(self.save("open.blend", "failed", "failed"), ("unknown", both))
        self.assertEqual(self.save("open.blend", "failed"), ("unknown", both[:1]))
        self.assertEqual(self.save("open.blend", "opened"), ("yes", both[:1]))

    def test_a_save_that_will_be_refused_is_not_tried(self):
        self.check.commands.check_replace.side_effect = InterruptedError
        with self.assertRaises(InterruptedError):
            self.check.ask("open.blend", replace=True)
        self.check.commands.check_replace.assert_called_once_with(str(self.folder / "open.blend"), True)
        self.assertFalse((self.folder / "opens-again.json").exists())

    def test_a_blender_that_did_not_start_says_nothing(self):
        self.assertEqual(self.save("open.blend", "unknown")[0], "unknown")
        self.assertEqual(self.save("open.blend", "failed", "unknown")[0], "unknown")
        self.assertEqual(self.save("open.blend", "failed", "opened")[0], "no")


class OpensAgainTests(unittest.TestCase):
    def left_by(self, opens):
        """What the second Blender leaves for a project it reports a problem with."""
        data = types.SimpleNamespace(filepath="", actions=[], scenes=[])

        def open_mainfile(filepath, **_):
            data.filepath = filepath if opens else ""
            raise RuntimeError("Error: Failed to read blend file")
        bpy = types.SimpleNamespace(
            data=data, ops=types.SimpleNamespace(wm=types.SimpleNamespace(open_mainfile=open_mainfile)))
        with tempfile.TemporaryDirectory() as folder:
            request = Path(folder) / "request.json"
            request.write_text(json.dumps({"path": "/project.blend", "scenes": None}), encoding="utf-8")
            with mock.patch.dict(sys.modules, bpy=bpy), \
                    mock.patch.object(sys, "argv", ["blender", "--", str(request), folder]):
                try:
                    runpy.run_path(str(DRIVER / "opens_again.py"))
                except RuntimeError:
                    self.assertFalse(opens)
            request.unlink()
            return sorted(path.name for path in Path(folder).iterdir())

    def test_a_project_that_opened_with_a_reported_problem_counts_as_open(self):
        self.assertEqual(self.left_by(opens=True), ["opened", "started"])
        self.assertEqual(self.left_by(opens=False), ["started"])


if __name__ == "__main__":
    unittest.main()
