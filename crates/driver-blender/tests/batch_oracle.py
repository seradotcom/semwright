"""Real-Blender oracle for managed compositions in a scene that grows.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \\
    --python crates/driver-blender/tests/batch_oracle.py
(or with any Python that can `import bpy`).

Batches of 128 pieces go into a scene of somebody else that holds what the managed profile does not
know: a glass shader, a curve with two splines, a constraint and a modifier on a curve of an
animation. No message may pass the 256 KiB that the driver accepts, and the survey of the scene must
notice every change to what was there and none when only a batch was added.
"""
import json
import sys
import tempfile
import time
import types
from pathlib import Path

import bpy

SOURCE = Path(__file__).resolve().parents[1] / "src"
package = types.ModuleType("semwright_blender_runtime")
package.__path__ = [str(SOURCE)]
sys.modules["semwright_blender_runtime"] = package
sys.path.insert(0, str(SOURCE.parents[2] / "adapters" / "blender"))
from semwright_blender import validation  # noqa: E402
from semwright_blender.commands import Commands  # noqa: E402
from semwright_blender.validation import CommandError  # noqa: E402

sys.modules["semwright_blender_runtime.validation"] = validation
from semwright_blender_runtime import authoring_native, semantic  # noqa: E402

workspace = Path(tempfile.mkdtemp(prefix="semwright-batch-")).resolve(strict=True)
D = bpy.data
LIMIT = 256 * 1024
store = semantic.SemanticStore(bpy, workspace)
runtime = authoring_native.AuthoringRuntime(bpy, Commands(bpy, workspace), store)


def ask(command, **args):
    """What the driver does: send, check the size, and put the pieces together."""
    answer = runtime.dispatch(command, args)
    text, pieces = "", 0
    while True:
        frame = json.dumps({"ok": True, "data": answer}, separators=(",", ":"), ensure_ascii=False, allow_nan=False)
        assert len(frame.encode()) <= LIMIT, (command, len(frame))
        if "piece" not in answer:
            return answer
        text, pieces = text + answer["piece"], pieces + 1
        if len(text) == answer["size"]:
            assert pieces > 1, command
            return json.loads(text)
        answer = runtime.dispatch("more", {"offset": len(text)})


def refused(code, command, **args):
    try:
        runtime.dispatch(command, args)
    except CommandError as error:
        assert error.code == code, (error.code, str(error))
        return
    raise AssertionError(f"{command} was not refused")


def build():
    """The scene as its owner left it."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    street = D.collections.new("Street")
    bpy.context.scene.collection.children.link(street)
    glass = D.materials.new("Glass")
    glass.use_nodes = True
    glass.node_tree.nodes.clear()
    glass.node_tree.nodes.new("ShaderNodeBsdfGlass")
    mesh = D.meshes.new("Window")
    mesh.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [], [(0, 1, 2, 3)])
    mesh.materials.append(glass)
    wires = D.curves.new("Wires", "CURVE")
    for _ in range(2):
        wires.splines.new("BEZIER")
    for name, data in (("Window", mesh), ("Wires", wires), ("Lamp", D.lights.new("Lamp", "POINT"))):
        street.objects.link(D.objects.new(name, data))
    limit = D.objects["Lamp"].constraints.new("LIMIT_LOCATION")
    limit.max_z = 3
    D.objects["Lamp"].keyframe_insert("location", frame=1)
    action = D.objects["Lamp"].animation_data.action
    curves = action.fcurves if hasattr(action, "fcurves") else action.layers[0].strips[0].channelbags[0].fcurves
    curves[0].modifiers.new("NOISE")
    store.changed()


def batch(island, count=128):
    before = ask("survey")
    assert ask("begin", island=None, fingerprint=before["fingerprint"]) == {"fingerprint": before["fingerprint"]}
    operations = [{"kind": "collection", "island": island, "name": "Batch"}, {"kind": "material", "island": island, "material": {
        "id": "gold", "base_color": [1.0, 0.8, 0.2, 1.0], "opacity": 1.0, "roughness": 0.2, "metallic": 1.0,
        "emission_color": [0.0, 0.0, 0.0, 1.0], "emission_strength": 0.0}}]
    operations += [{"kind": "entity", "island": island, "meters_per_unit": 1.0, "entity": {
        "id": f"p{index}", "name": f"Piece {index}", "shape": {"kind": "box", "size": [0.1, 0.2, 0.02]}, "materials": ["gold"],
        "transform": {"translation": [index * 0.25, 1, 2], "rotation": [0, 0, 0.5], "scale": [1, 1, 1]}, "modifiers": []}} for index in range(count)]
    for operation in operations:
        ask("apply", operation=operation)
    after = ask("finish", island=island)
    assert after["total"] == len(after["items"]) == count
    row = next(row for row in after["items"] if row["entity"] == "p7")
    assert row["translation"] == [1.75, 1, 2] and row["materials"][0]["id"] == "gold", row
    assert ask("snapshot", island=island) == after
    return before, ask("survey")


def others(survey, island=None):
    """What the driver compares: every row but the one of the new collection."""
    return sorted(json.dumps(row, sort_keys=True) for row in survey["items"] if island is None or row["native_island"] != island)


# In the scene Blender starts with, an image of the new collection makes Blender work out which
# sockets of the other materials are in use. That is no change; an option that decides it is one.
bpy.ops.wm.read_factory_settings()
store.changed()
principled = next(node for node in D.materials["Material"].node_tree.nodes if node.type == "BSDF_PRINCIPLED")
base = others(ask("survey"))
image = D.images.load(str(SOURCE.parents[2] / "fixtures/blender-authoring/surface.png"))
image.colorspace_settings.name = "Non-Color"
assert others(ask("survey")) == base
principled.subsurface_method = "RANDOM_WALK_SKIN"
assert others(ask("survey")) != base

build()
started = time.monotonic()
for index in range(5):
    name = f"batch{index}"
    before, after = batch(name)
    assert others(before) == others(after, name), name
    assert len(after["items"]) == index + 2 and all(row["complete"] for row in after["items"]), after
print(f"5 batches of 128 in {time.monotonic() - started:.1f} s")
assert len(D.objects) == 643

# A change to anything of the scene's owner shows, and one that is undone does not.
base = others(ask("survey"))
D.objects["Window"].location.x = 1
assert others(ask("survey")) != base
D.objects["Window"].location.x = 0
assert others(ask("survey")) == base
for change in (
    lambda: setattr(D.meshes["Window"].vertices[0], "co", (0, 0, 0.5)),
    lambda: setattr(D.materials["Glass"].node_tree.nodes[0].inputs["Roughness"], "default_value", 0.9),
    lambda: setattr(D.curves["Wires"].splines[1].bezier_points[0], "co", (1, 2, 3)),
    lambda: setattr(D.objects["Lamp"].constraints[0], "max_z", 4),
    lambda: setattr(D.lights["Lamp"], "energy", 5),
    lambda: D.collections["Street"].objects.unlink(D.objects["Window"]),
    lambda: D.objects.remove(D.objects["Lamp"]),
):
    change()
    now = others(ask("survey"))
    assert now != base
    base = now

# A plan made before one of those changes does not run.
fingerprint = ask("survey")["fingerprint"]
D.objects["Wires"].location.x = 1
store.changed()
refused("StaleReference", "begin", island=None, fingerprint=fingerprint)

# What takes too long is refused before the driver would give up on Blender.
authoring_native.SURVEY_SECONDS = 0
refused("Unsupported", "survey")
authoring_native.SURVEY_SECONDS = 15
authoring_native.MAX_SURVEYED = 10
refused("Unsupported", "survey")
refused("InvalidArgument", "more", offset=0)

print("batch oracle passed on Blender", bpy.app.version_string)
