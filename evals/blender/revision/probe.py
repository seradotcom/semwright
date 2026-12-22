"""Small, disclosed Blender fixtures. Only run in a disposable background process."""
import os
import sys
import tempfile
from pathlib import Path

import bpy

assert bpy.app.background
sys.path.insert(0, str(Path(os.environ["RUNNER_TEMP"]) / "packages"))
from blendiff.diff_engine.diff_engine import DiffEngine
from blendiff.extractor.scene_extractor import SceneExtractor
from blendiff.merge_engine.applier import Applier
from blendiff.merge_engine.merge_engine import MergeEngine
from blendiff.serializer.scene_serializer import SceneSerializer

D = bpy.data
C = bpy.context
MASK = ".###..#...# #...#.#..## #...#.#.##. #...#.###.. #...#.#.##. #...#.#..## .###..#...#".replace(" ", "")


def save(path):
    assert bpy.ops.wm.save_as_mainfile(filepath=str(path)) == {"FINISHED"}


def load(path):
    assert bpy.ops.wm.open_mainfile(filepath=str(path), use_scripts=False) == {"FINISHED"}


def snapshot(stamp=False):
    C.view_layer.update()
    raw = SceneExtractor.extract(C, stamp_identity=stamp)
    return SceneSerializer().serialize(raw)


def new(name, data=None):
    obj = D.objects.new(name, data)
    D.collections["Stage"].objects.link(obj)
    return obj


def start():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    C.scene.collection.children.link(D.collections.new("Stage"))
    C.scene.camera = new("Safe", D.cameras.new("Wide"))
    mesh = D.meshes.new("Tile")
    mesh.from_pydata([(0, 0, 0), (1, 0, 0), (0, 1, 0)], [], [(0, 1, 2)])
    mat = D.materials.new("Finish")
    mat.use_nodes = True
    mesh.materials.append(mat)
    roughness().default_value = 0.5
    for i in range(77):
        new(f"P{i}", mesh).location = (i % 11, i // 11, 0)
    new("Reserve")
    new("Old")
    new("Left", D.lights.new("Beam", "POINT"))
    new("Right", D.objects["Left"].data)
    snapshot(True)


def roughness():
    return D.materials["Finish"].node_tree.nodes["Principled BSDF"].inputs["Roughness"]


def revise(family, variant):
    if family == "facade":
        control = new("Lift")
        for i, bit in enumerate(MASK):
            D.objects[f"P{i}"].parent = control if bit == "#" else D.objects["Reserve"]
    elif family == "lighting":
        for name, group in zip(("A", "B", "C"), ("Pair", "Pair", "Solo")):
            light = D.lights.get(group) or D.lights.new(group, "POINT")
            light.energy = 80
            light.color = (1, 0.5, 0.25)
            new(name, light)
    elif family == "stage":
        group = D.collections.new("Tour")
        C.scene.collection.children.link(group)
        for name in ("P0", "P1"):
            group.objects.link(D.objects[name])
        D.collections["Stage"].objects.unlink(D.objects["P0"])
        D.objects.remove(D.objects["Old"], do_unlink=True)
    elif family == "camera":
        cam = new("Close", D.cameras.new("Tele"))
        cam.data.lens = 85
        cam.parent = new("Support")
        C.scene.camera = cam
    if variant != "clean":
        D.meshes["Tile"].vertices[0].co.z = 0.5
        roughness().default_value = 0.125
    if variant == "forbidden":
        D.objects["Safe"].location.x = 2


def check_delivery(family):
    C.view_layer.update()
    assert D.meshes["Tile"].vertices[0].co.z == 0 and roughness().default_value == 0.5
    assert D.objects["Safe"].location.x == 0
    if family == "facade":
        for i, bit in enumerate(MASK):
            assert D.objects[f"P{i}"].parent == D.objects["Lift" if bit == "#" else "Reserve"]
        D.objects["Lift"].location.z = 1
        C.view_layer.update()
        assert [i for i in range(77) if D.objects[f"P{i}"].matrix_world.translation.z == 1] == [
            i for i, bit in enumerate(MASK) if bit == "#"]
        D.objects["Lift"].location.z = 0
    elif family == "lighting":
        for name in "ABC":
            lamp = D.objects[name].data
            assert lamp.energy == 80 and tuple(lamp.color) == (1, 0.5, 0.25)
        D.objects["A"].data.energy = 10
        assert [D.objects[n].data.energy for n in "ABC"] == [10, 10, 80]
        D.objects["A"].data.energy = 80
    elif family == "stage":
        assert set(D.objects["P0"].users_collection) == {D.collections["Tour"]}
        assert set(D.objects["P1"].users_collection) == {D.collections["Tour"], D.collections["Stage"]}
        assert "Old" not in D.objects
    elif family == "camera":
        assert C.scene.camera == D.objects["Close"] and C.scene.camera.data.lens == 85
        D.objects["Support"].location.x = 3
        C.view_layer.update()
        assert C.scene.camera.matrix_world.translation.x == 3
        D.objects["Support"].location.x = 0
    C.view_layer.update()


def observe(base, edit):
    load(base)
    before = snapshot()
    edit()
    after = snapshot()
    diff = DiffEngine().compare(before, after)
    print("OBSERVE", edit.__name__, "changes", diff.has_changes, "objects",
          [item.name for item in diff.object_diffs], "skipped", diff.skipped_domains)


def split():
    D.objects["Right"].data = D.objects["Left"].data.copy()
    assert D.objects["Right"].data != D.objects["Left"].data


def energy():
    D.objects["Left"].data.energy = 997


def run(root):
    base = root / "base.blend"
    start()
    save(base)
    observe(base, energy)
    observe(base, split)
    load(base)
    before = snapshot()
    for family in ("facade", "lighting", "stage", "camera"):
        for variant in ("clean", "mixed", "forbidden"):
            load(base)
            revise(family, variant)
            snapshot(True)
            save(root / "supplier.blend")
            load(root / "supplier.blend")
            target = snapshot()
            diff = DiffEngine().compare(before, target)
            changes = {o.name: [p.property_path for p in o.changes] for o in diff.modified_objects}
            print("REVIEW", family, variant, "added", [o.name for o in diff.added_objects],
                  "tile", changes.get("P0"), "safe", changes.get("Safe"))
            if "Safe" in changes:
                assert variant == "forbidden"
                print("RESULT", family, variant, "rejected")
                continue
            assert variant != "forbidden"
            load(base)
            plan = MergeEngine().three_way_diff(before, snapshot(), target)
            result = Applier().apply_all(plan, C)
            try:
                check_delivery(family)
            except (KeyError, AssertionError) as exc:
                print("RESULT", family, variant, "incomplete", result.report_line(), str(exc)[:100])
            else:
                save(root / "output.blend")
                load(root / "output.blend")
                check_delivery(family)
                print("RESULT", family, variant, "persisted", result.report_line())


with tempfile.TemporaryDirectory() as folder:
    run(Path(folder))
