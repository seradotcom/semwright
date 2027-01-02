"""Real-Blender oracle for what a planned change does to data that it does not name.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/consequences_oracle.py
(or with any Python that can `import bpy`).

A lamp hangs from a table and a camera looks at a vase. Nothing that is stored in the lamp changes
when the table moves, so only the places that Blender works out can show it.
"""
import importlib
import sys
import types
from pathlib import Path

import bpy

ROOT = Path(__file__).resolve().parents[3]
DRIVER = ROOT / "crates" / "driver-blender" / "src"
PACKAGE = types.ModuleType("consequences_runtime")
PACKAGE.__path__ = [str(DRIVER), str(ROOT / "adapters" / "blender" / "semwright_blender")]
sys.modules[PACKAGE.__name__] = PACKAGE
Consequences = importlib.import_module("consequences_runtime.consequences").Consequences

D = bpy.data


def add(name, data=None, parent=None, place=(0, 0, 0), collection=None):
    item = D.objects.new(name, data)
    (collection or bpy.context.scene.collection).objects.link(item)
    item.parent, item.location = parent, place
    return item


def places(look, focus):
    answer = look.observe(focus)
    return {row["name"]: row for row in answer["places"]}, answer["gaps"]


def spot(row):
    return [row["matrix"][index] for index in (3, 7, 11)]


bpy.ops.wm.read_factory_settings(use_empty=True)
mesh = D.meshes.new("Block")
mesh.from_pydata([(0, 0, 0), (1, 0, 0), (0, 1, 0)], [], [(0, 1, 2)])
wood = D.materials.new("Wood")
mesh.materials.append(wood)
table = add("Table", mesh)
add("Lamp", mesh, table, (0, 0, 1))
add("Rug", mesh, place=(5, 0, 0))
vase = add("Vase", mesh, place=(0, 5, 0))
camera = add("Camera", D.cameras.new("Camera"), place=(0, -5, 0))
camera.constraints.new("TRACK_TO").target = vase
store = D.collections.new("Store")
bpy.context.scene.collection.children.link(store)
add("Spare", mesh, table, (0, 0, 2), store)
store.hide_viewport = True
bounce = add("Bounce", mesh)
bounce.keyframe_insert("location", frame=1)
bounce.location.z = 4
bounce.keyframe_insert("location", frame=bpy.context.scene.frame_end)

look = Consequences(bpy)
found = look.references()
pairs = {(found["ids"][a]["name"], found["ids"][b]["name"]) for a, b in found["uses"]}
assert found["complete"]
for pair in (("Lamp", "Table"), ("Camera", "Vase"), ("Block", "Wood"), ("Table", "Block"), ("Store", "Spare")):
    assert pair in pairs, (pair, sorted(pairs))

focus = ["Table", "Lamp", "Spare", "Camera", "Bounce"]
before, gaps = places(look, focus)
assert gaps == [], gaps
assert spot(before["Lamp"]) == [0, 0, 1] and before["Lamp"]["shown"]
assert spot(before["Spare"]) == [0, 0, 2], "a hidden Object in focus has a place too"
assert not before["Spare"]["shown"], "and it is still reported as hidden"
assert before["Bounce"]["later"] and before["Rug"]["shape"] is None
again, _ = places(look, focus)
assert {name: row["matrix"] for name, row in again.items()} == {name: row["matrix"] for name, row in before.items()}

table.location.x = 3
camera.constraints.clear()
mesh.vertices[1].co.x = 2
bounce.animation_data_clear()
after, _ = places(look, focus)
assert spot(after["Lamp"]) == [3, 0, 1] and spot(after["Spare"]) == [3, 0, 2]
assert spot(after["Rug"]) == spot(before["Rug"])
assert spot(after["Camera"]) == spot(before["Camera"]) and after["Camera"]["matrix"] != before["Camera"]["matrix"]
assert after["Lamp"]["shape"] != before["Lamp"]["shape"]
assert after["Bounce"]["later"] != before["Bounce"]["later"]


def nodes(name, source, kind="GeometryNodeObjectInfo"):
    tree = D.node_groups.new(name, "GeometryNodeTree")
    tree.interface.new_socket("Geometry", in_out="OUTPUT", socket_type="NodeSocketGeometry")
    node, out = tree.nodes.new(kind), tree.nodes.new("NodeGroupOutput")
    if source is not None:
        node.inputs["Object"].default_value = source
        node.transform_space = "RELATIVE"
        node.inputs["As Instance"].default_value = True
    tree.links.new(node.outputs["Geometry"], out.inputs[0])
    return tree


def what_is_drawn():
    """Nothing of these has a place of its own that changes: a part that moves inside an instanced
    collection, an Object that nodes instance, the target of a bone, hair and points."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    block = D.meshes.new("Block")
    block.from_pydata([(0, 0, 0), (1, 0, 0), (0, 1, 0)], [], [(0, 1, 2)])
    kit = D.collections.new("Kit")
    part = add("Part", block, collection=kit)
    sign = add("Sign")
    sign.instance_type, sign.instance_collection = "COLLECTION", kit
    target = add("Target", block)
    scatter = add("Scatter", block)
    scatter.modifiers.new("Nodes", "NODES").node_group = nodes("Copy", target)
    rig = add("Rig", D.armatures.new("Rig"))
    bpy.context.view_layer.objects.active = rig
    bpy.ops.object.mode_set(mode="EDIT")
    bone = rig.data.edit_bones.new("Arm")
    bone.tail = (0, 0, 1)
    bpy.ops.object.mode_set(mode="OBJECT")
    rig.pose.bones["Arm"].constraints.new("DAMPED_TRACK").target = target
    strands = D.hair_curves.new("Hair")
    strands.add_curves([3, 4])
    hair = add("Hair", strands)
    beads = add("Beads", block)
    tree = nodes("Beads", None, "GeometryNodePoints")
    beads.modifiers.new("Nodes", "NODES").node_group = tree
    add("Smoke", D.volumes.new("Smoke"))
    still = add("Still", block)
    still.modifiers.new("Nodes", "NODES").node_group = nodes("Still", sign)
    look = Consequences(bpy)
    focus = [item.name for item in D.objects if item != hair]
    before, gaps = places(look, [*focus, hair.name])
    assert len(gaps) == (1 if hasattr(part, "evaluated_geometry") else 2), gaps
    assert any("volumes" in gap and "Smoke" in gap for gap in gaps), gaps
    bpy.context.scene.frame_set(1)
    again, _ = places(look, [*focus, hair.name])
    assert again == before, [(before[name], again[name]) for name in before if before[name] != again[name]]

    def differ(names, key):
        bpy.context.scene.frame_set(1)
        after, _ = places(look, [*focus, hair.name])
        for name in names:
            assert after[name][key] and after[name][key] != before[name][key], (name, key)
            assert after[name]["matrix"] == before[name]["matrix"], name
        return after

    part.location.y = 2
    before = differ(["Sign"], "drawn")
    target.location.x = 4
    before = differ(["Scatter", "Rig"], "drawn")
    strands.attributes["position"].data[1].vector = (0, 0, 3)
    strands.update_tag()
    before = differ(["Hair"], "shape")
    if hasattr(part, "evaluated_geometry"):
        tree.nodes[0].inputs["Count"].default_value = 5
        before = differ(["Beads"], "shape")
    part.hide_viewport = True
    before = differ(["Sign"], "drawn")
    block.vertices[1].co.x = 7
    differ(["Scatter", "Sign"], "drawn")


def between_frames():
    """A cup that swings and comes back by frame 48 is where it was at the start, middle and end."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    cup = add("Cup")
    for frame, at in ((1, 0), (24, 2), (48, 0)):
        cup.location.x = at
        cup.keyframe_insert("location", frame=frame)
    look = Consequences(bpy)
    found = look.key_frames()
    assert found["complete"] and list(found["actions"].values()) == [[1, 24, 48]], found
    later = look.observe(["Cup"], [24, 9000])["places"][0]["later"]
    assert sorted(later) == ["125", "24", "250"] and later["24"] != later["250"], later


def draws_nothing():
    """Deleting the only part of a collection leaves its instance with nothing to draw, and the
    first part of an empty one is the first thing that its instance draws."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    block = D.meshes.new("Block")
    block.from_pydata([(0, 0, 0), (1, 0, 0), (0, 1, 0)], [], [(0, 1, 2)])
    kit, spare = D.collections.new("Kit"), D.collections.new("Spare")
    part = add("Part", block, collection=kit)
    for name, collection in (("Sign", kit), ("Empty sign", spare)):
        sign = add(name)
        sign.instance_type, sign.instance_collection = "COLLECTION", collection
    look = Consequences(bpy)
    focus = ["Sign", "Empty sign"]
    before, gaps = places(look, focus)
    assert gaps == [] and before["Sign"]["drawn"] and before["Empty sign"]["drawn"], (before, gaps)
    D.objects.remove(part)
    add("First", block, collection=spare)
    after, gaps = places(look, focus)
    assert gaps == [], gaps
    for name in focus:
        assert after[name]["drawn"] and after[name]["drawn"] != before[name]["drawn"], name


def odd_keys():
    """A script can write a key at a frame that no whole number in the plan can hold."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    cup = add("Cup")
    for frame in (1, 24, 48):
        cup.keyframe_insert("location", frame=frame)
    action = cup.animation_data.action
    curves = action.layers[0].strips[0].channelbags[0].fcurves if hasattr(action, "layers") else action.fcurves
    for curve in curves:
        for frame in (1e30, -1e30, float("inf"), 9000):
            curve.keyframe_points.insert(frame, 1)
    found = Consequences(bpy).key_frames()
    assert found["complete"] and list(found["actions"].values()) == [[1, 24, 48]], found


what_is_drawn()
between_frames()
draws_nothing()
odd_keys()
print("consequences oracle passed on Blender", bpy.app.version_string)
