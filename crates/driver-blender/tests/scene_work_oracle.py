"""Real-Blender oracle for the commands on whole models and whole movements.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/scene_work_oracle.py
(or with any Python that can `import bpy`).
"""
import hashlib
import json
import math
import struct
import sys
import tempfile
import types
import zlib
from pathlib import Path

import bpy
import numpy
from mathutils import Matrix, Quaternion, Vector

ROOT = Path(__file__).resolve().parents[1]
package = types.ModuleType("semwright_blender_runtime")
package.__path__ = [str(ROOT / "src"), str(ROOT.parents[1] / "adapters/blender/semwright_blender")]
sys.modules["semwright_blender_runtime"] = package
from semwright_blender_runtime import animation, arrays, commands, film, jobs, model_import, semantic  # noqa: E402
from semwright_blender_runtime.validation import CommandError  # noqa: E402

base = Path(tempfile.mkdtemp(prefix="semwright-work-")).resolve(strict=True)
workspace, private = base / "workspace", base / "private"
workspace.mkdir()
private.mkdir()
calls = commands.Commands(bpy, workspace)
store = semantic.SemanticStore(bpy, workspace)
files = arrays.Numbers(store, calls.workspace, commands.publish_new)
models = model_import.ModelImport(bpy, store, str(private))
bulk = arrays.BulkMesh(bpy, store, files)
moves = animation.Animation(bpy, store, files)
movie = film.Film(bpy, calls)
done = jobs.finish


def ref(name, root="objects"):
    return store._ref(root, name)


def refused(code, work):
    try:
        result = work()
        if isinstance(result, types.GeneratorType):
            done(result)
    except (semantic.SemanticError, CommandError) as error:
        assert error.code == code, (error.code, code, str(error))
        return
    raise AssertionError(f"expected {code}")


def state():
    """Everything in the document, to see that a command that failed changed nothing."""
    return {
        root: sorted(item.name for item in getattr(bpy.data, root))
        for root in ("objects", "meshes", "armatures", "actions", "collections", "images", "materials", "scenes", "sounds", "cameras", "lights")
    }


def near(first, second, tolerance=1e-4):
    return all(abs(a - b) <= tolerance for a, b in zip(first, second, strict=True))


def tube(name, x=0.0, rings=21, sides=12, height=2.0):
    """A standing tube with a ring of points for each step of its height."""
    points = [
        (x + 0.15 * math.cos(2 * math.pi * side / sides), 0.15 * math.sin(2 * math.pi * side / sides), height * ring / (rings - 1))
        for ring in range(rings) for side in range(sides)
    ]
    faces = [
        (ring * sides + side, ring * sides + (side + 1) % sides, (ring + 1) * sides + (side + 1) % sides, (ring + 1) * sides + side)
        for ring in range(rings - 1) for side in range(sides)
    ]
    faces += [tuple(reversed(range(sides))), tuple(range((rings - 1) * sides, rings * sides))]
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata(points, [], faces)
    item = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(item)
    return item


bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

# --- A skeleton from a list, bound with automatic weights ------------------------------------------
bones = [
    {"name": "root", "head": [0, 0, 0], "tail": [0, 0, 1]},
    {"name": 'up"per', "head": [0, 0, 1], "tail": [0, 0, 2], "parent": "root", "connected": True, "roll": 0.3},
]
before = state()
refused("InvalidArgument", lambda: moves.armature_build("Rig", list(reversed(bones))))
refused("Conflict", lambda: moves.armature_build("Rig", [bones[0], bones[0]]))
refused("InvalidArgument", lambda: moves.armature_build("Rig", [{**bones[0], "tail": [0, 0, 0]}]))
assert state() == before
built = moves.armature_build("Rig", bones)
assert built["bones"] == 2 and bpy.data.objects["Rig"].data.bones['up"per'].parent.name == "root"
body = tube("Body")
described = moves.armature_describe(ref("Rig"), 1, 5)
assert described["total"] == 2 and described["bones"][0]["parent"] == "root" and not described["truncated"], described
assert near(described["bones"][0]["head"], (0, 0, 1))

# A piece far inside nothing: heat cannot reach a point without a face, and the answer says so.
bound = done(moves.armature_bind(ref("Rig"), [ref("Body")]))
assert bound["meshes"][0]["without_weight"] == 0, bound
refused("Conflict", lambda: moves.armature_bind(ref("Rig"), [ref("Body")]))
plain = tube("Plain", x=3.0)
half = moves.armature_bind(ref("Rig"), [ref("Plain")], "KEEP_WEIGHTS")
next(half)
half.close()
assert plain.parent is None and not plain.modifiers and near(plain.matrix_world.translation, (0, 0, 0)), "a stopped bind stays"
bound = done(moves.armature_bind(ref("Rig"), [ref("Plain")], "KEEP_WEIGHTS"))
assert bound["meshes"][0]["without_weight"] == len(plain.data.vertices) and len(bound["meshes"][0]["examples"]) == 16



# What a mesh follows and its own place come back when a bind is stopped, and stay when it is not.
def placed(item):
    return {
        "parent": (item.parent and item.parent.name, item.parent_type, item.parent_bone),
        "inverse": [value for row in item.matrix_parent_inverse for value in row],
        **{key: list(getattr(item, key)) for key in ("location", "rotation_euler", "rotation_quaternion", "rotation_axis_angle", "scale")},
        "mode": item.rotation_mode, "groups": [group.name for group in item.vertex_groups], "active": item.vertex_groups.active_index,
        "modifiers": [modifier.type for modifier in item.modifiers],
    }


def world(item):
    bpy.context.view_layer.update()
    return [value for row in item.matrix_world for value in row]


shear = Matrix(((1, 0.6, 0, 0.2), (0, 1, 0, 0), (0, 0, 2, 0.1), (0, 0, 0, 1)))
for method in ("AUTOMATIC", "ENVELOPE", "KEEP_WEIGHTS"):
    for hangs in ("BONE", "OBJECT", None):
        hung = tube("Hung")
        hung.vertex_groups.new(name="first")
        hung.vertex_groups.new(name="second")
        hung.vertex_groups.active_index = 1
        if hangs:
            hung.parent, hung.parent_type = bpy.data.objects["Rig"], hangs
            hung.parent_bone = 'up"per' if hangs == "BONE" else ""
            hung.matrix_parent_inverse = shear
        # A whole turn and a scale below zero do not survive a way through the world matrix.
        hung.location, hung.rotation_euler, hung.scale = (0.1, 0.2, 0.3), (7.0, 0, 0.5), (1, -1, 1.5)
        was, stood = placed(hung), world(hung)
        half = moves.armature_bind(ref("Rig"), [ref("Hung")], method)
        next(half)
        assert hung.modifiers and hung.parent_type == "OBJECT"
        half.close()
        assert placed(hung) == was, (method, hangs, was, placed(hung))
        assert near(world(hung), stood), (method, hangs)
        done(moves.armature_bind(ref("Rig"), [ref("Hung")], method))
        now = placed(hung)
        assert now["parent"] == ("Rig", "OBJECT", "") and [one.type for one in hung.modifiers] == ["ARMATURE"], now
        assert all(now[key] == was[key] for key in ("location", "rotation_euler", "scale")), (method, hangs, now)
        assert near(world(hung), stood, 1e-3), (method, hangs, stood, world(hung))
        bpy.data.meshes.remove(hung.data)
        store.changed()

# --- Weights, shape keys and attributes, all at once -----------------------------------------------
count = len(body.data.vertices)
height = numpy.array([vertex.co.z for vertex in body.data.vertices])
weights = numpy.stack([numpy.clip(1.5 - height, 0, 1), numpy.clip(height - 0.5, 0, 1)], axis=1).astype(numpy.float32)
numpy.save(workspace / "weights.npy", weights)
names = ["root", 'up"per']
written = done(bulk.weights_write(ref("Body"), names, path="weights.npy"))
assert written["created"] == 0 and written["without_weight"] == 0, written
saved = bulk.read(ref("Body"), "WEIGHTS", "back.npy", names)
assert saved["shape"] == [count, 2] and numpy.allclose(numpy.load(workspace / "back.npy"), weights, atol=1e-6)
refused("Conflict", lambda: bulk.read(ref("Body"), "WEIGHTS", "back.npy"))
half = bulk.weights_write(ref("Body"), ["root", "new"], values=[[0.5, 0.5]] * count)
next(half)
next(half)
half.close()
assert body.vertex_groups.get("new") is None and numpy.allclose(arrays.weights_of(body, names), weights, atol=1e-6)
refused("InvalidArgument", lambda: bulk.weights_write(ref("Body"), names, values=[[2.0, 0.0]] * count))
refused("InvalidArgument", lambda: bulk.weights_write(ref("Body"), names, values=[[1.0]] * count))
numpy.save(workspace / "objects.npy", numpy.array([{"a": 1}]), allow_pickle=True)
refused("Unsupported", lambda: bulk.weights_write(ref("Body"), names, path="objects.npy"))
(workspace / "short.npy").write_bytes((workspace / "weights.npy").read_bytes()[:-4])
refused("InvalidArgument", lambda: bulk.weights_write(ref("Body"), names, path="short.npy"))
refused("PolicyDenied", lambda: bulk.weights_write(ref("Body"), names, path="../weights.npy"))

offsets = numpy.zeros((2, count, 3), dtype=numpy.float32)
offsets[0, :, 0], offsets[1, :, 1] = 0.25, height * 0.1
numpy.save(workspace / "faces.npy", offsets)
keys = done(bulk.shape_keys_write(ref("Body"), ["smile", "blink"], path="faces.npy"))
assert keys["created"] == 2 and [key.name for key in body.data.shape_keys.key_blocks] == ["Basis", "smile", "blink"]
bulk.read(ref("Body"), "SHAPE_KEYS", "faces-back.npy")
assert numpy.allclose(numpy.load(workspace / "faces-back.npy"), offsets, atol=1e-6)
refused("Conflict", lambda: bulk.shape_keys_write(ref("Body"), ["Basis"], values=offsets[0].tolist()))
half = bulk.shape_keys_write(ref("Plain"), ["one", "two"], values=numpy.zeros((2, len(plain.data.vertices), 3)).tolist())
next(half)
half.close()
assert plain.data.shape_keys is None, "a stopped command leaves shape keys"

heat = bulk.attribute_write(ref("Plain", "meshes"), "heat", "FLOAT", "POINT", values=height.tolist())
assert heat["created"] and abs(plain.data.attributes["heat"].data[-1].value - 2) < 1e-6
assert store._resolve(heat["ref"])[3].name == "heat"
corners = len(plain.data.loops)
bulk.attribute_write(ref("Plain", "meshes"), "UVMap", "FLOAT2", "CORNER", values=[[0.25, 0.5]] * corners)
assert near(plain.data.uv_layers["UVMap"].data[3].uv, (0.25, 0.5))
bulk.attribute_write(ref("Plain", "meshes"), "position", values=[[vertex.co.x, vertex.co.y, vertex.co.z + 1] for vertex in plain.data.vertices])
assert abs(plain.data.vertices[0].co.z - 1) < 1e-6
refused("Conflict", lambda: bulk.attribute_write(ref("Body", "meshes"), "position", values=[[0, 0, 0]] * count))
refused("PolicyDenied", lambda: bulk.attribute_write(ref("Plain", "meshes"), ".corner_vert", values=[0] * corners))
refused("InvalidArgument", lambda: bulk.attribute_write(ref("Plain", "meshes"), "material_index", "INT", "FACE", values=[-1] * len(plain.data.polygons)))

# --- A whole movement in one call ------------------------------------------------------------------
rig = bpy.data.objects["Rig"]
turn = lambda angle: list(Quaternion((1, 0, 0), angle))  # noqa: E731
total = 61
rows = numpy.zeros((total, 4 + 3 + 1), dtype=numpy.float32)
for at in range(total):
    quaternion = turn(math.radians(90) * at / (total - 1))
    # Every second one has the opposite sign, which is the same turn.
    rows[at, :4] = [value * (-1 if at % 2 else 1) for value in quaternion]
    rows[at, 4:7] = (0, 0, at / 100)
    rows[at, 7] = 0
numpy.save(workspace / "moves.npy", rows)
channels = [{"bone": 'up"per', "property": "rotation_quaternion"}, {"property": "location"}, {"property": "scale", "index": 0}]
rows[:, 7] = 1
numpy.save(workspace / "move.npy", rows)
result = done(moves.write(ref("Rig"), "Bow", channels, {"start": 1}, path="move.npy"))
assert result["created"] and result["keys"] == total * 8 and result["frame_end"] == total, result
scene.frame_set(61)
assert near(rig.pose.bones['up"per'].rotation_quaternion, turn(math.radians(90))) or near(rig.pose.bones['up"per'].rotation_quaternion, [-v for v in turn(math.radians(90))])
scene.frame_set(30, subframe=0.5)
middle = rig.pose.bones['up"per'].rotation_quaternion
assert abs(middle.magnitude - 1) < 1e-3, "a turn goes through nothing between two keys"
assert abs(rig.location.z - 0.295) < 1e-4

# The same Action again: what is outside the new frames stays when asked, and a stop restores all.
curve = lambda: [(round(p.co.x, 3), round(p.co.y, 4)) for p in rig.animation_data.action.layers[0].strips[0].channelbags[0].fcurves.find("location", index=2).keyframe_points]  # noqa: E731
earlier = curve()
half = moves.write(ref("Rig"), "Bow", [{"property": "location"}, {"property": "scale"}], [10, 20], values=[[5] * 6] * 2)
next(half)
half.close()
assert curve() == earlier, "a stopped command keeps its keys"
done(moves.write(ref("Rig"), "Bow", [{"property": "location"}], [10, 20], values=[[0, 0, 5]] * 2, keep_outside=True))
assert len(curve()) == 9 + 2 + 41 and (10.0, 5.0) in curve() and (61.0, 0.6) in curve(), curve()



# A curve is more than its keys: a loop, what comes after the last key, how each key eases.
def curves(action):
    fields = [prop.identifier for prop in bpy.types.Keyframe.bl_rna.properties if prop.identifier != "rna_type"]
    plain = lambda value: round(value, 4) if isinstance(value, float) else value if isinstance(value, (str, bool, int)) else [round(v, 4) for v in value]  # noqa: E731
    return {
        (slot.identifier, one.data_path, one.array_index): {
            "extrapolation": one.extrapolation, "mute": one.mute, "lock": one.lock, "group": one.group and one.group.name,
            "color": (one.color_mode, [round(value, 4) for value in one.color]), "smoothing": one.auto_smoothing,
            "modifiers": [(mod.type, getattr(mod, "mode_after", None), getattr(mod, "cycles_after", None), mod.mute) for mod in one.modifiers],
            "keys": [{field: plain(getattr(key, field)) for field in fields} for key in one.keyframe_points],
        }
        for slot in action.slots for bag in [action.layers[0].strips[0].channelbag(slot)] if bag for one in bag.fcurves
    }


looped = bpy.data.objects.new("Looped", bpy.data.lights.new("Looped", "POINT"))
scene.collection.objects.link(looped)
done(moves.write(ref("Looped"), "Loop", [{"property": "location"}], [1, 5, 9, 13], values=[[0, 0, 0], [1, 0, 2], [2, 0, 1], [0, 0, 0]]))
loop = looped.animation_data.action
bag = loop.layers[0].strips[0].channelbags[0]
across = bag.fcurves.find("location", index=0)
cycle = across.modifiers.new("CYCLES")
cycle.mode_after, cycle.cycles_after = "REPEAT_OFFSET", 7
across.extrapolation, across.lock, across.color_mode, across.color = "LINEAR", True, "CUSTOM", (0.1, 0.2, 0.3)
across.group = bag.groups.new("Steps")
bag.fcurves.find("location", index=1).mute = True
for key in across.keyframe_points:
    key.interpolation, key.easing, key.type = "ELASTIC", "EASE_IN_OUT", "EXTREME"
    key.amplitude, key.period, key.back = 0.5, 3.0, 1.2
    key.handle_left_type = key.handle_right_type = "FREE"
    key.handle_left, key.handle_right = (key.co.x - 0.7, key.co.y - 0.3), (key.co.x + 1.1, key.co.y + 0.4)
across.update()
whole, slots, groups = curves(loop), [slot.identifier for slot in loop.slots], [group.name for group in bag.groups]
for keep in (False, True):
    # The light would get a slot of its own in the same Action.
    half = moves.write(ref("Looped"), "Loop", [{"property": "location"}, {"property": "scale"}, {"data": True, "property": "energy"}], [4, 6],
                       values=[[5, 5, 5, 1, 1, 1, 9]] * 2, keep_outside=keep)
    next(half)
    next(half)
    assert len(across.keyframe_points) == (5 if keep else 2)
    half.close()
    assert curves(loop) == whole, (keep, curves(loop), whole)
    assert [slot.identifier for slot in loop.slots] == slots and [group.name for group in bag.groups] == groups
    assert looped.data.animation_data is None and looped.animation_data.action == loop
done(moves.write(ref("Looped"), "Loop", [{"property": "location"}], [4, 6], values=[[5, 5, 5]] * 2, keep_outside=True))
now = curves(loop)
for place, old in whole.items():
    assert {**now[place], "keys": None} == {**old, "keys": None}, (place, now[place])
first = (loop.slots[0].identifier, "location", 0)
outside = [key for key in now[first]["keys"] if key["co"][0] not in (4, 6)]
assert outside == [key for key in whole[first]["keys"] if key["co"][0] != 5], outside
assert len(now[first]["keys"]) == 5
done(moves.write(ref("Looped"), "Loop", [{"property": "location"}], [1, 2], values=[[0, 0, 0]] * 2))
assert all(not one["modifiers"] and one["extrapolation"] == "CONSTANT" and not one["mute"] and len(one["keys"]) == 2 for one in curves(loop).values())

# Shape keys, a lens, its focus and the strength of a constraint are channels too.
done(moves.write(ref("Body"), "Talk", [{"shape_key": "smile"}, {"shape_key": "blink"}], {"start": 1, "step": 10}, values=[[0, 1], [1, 0]]))
scene.frame_set(6)
assert abs(body.data.shape_keys.key_blocks["smile"].value - 0.5) < 1e-4
camera_data = bpy.data.cameras.new("Lens")
camera = bpy.data.objects.new("Lens", camera_data)
scene.collection.objects.link(camera)
scene.camera = camera
done(moves.write(ref("Lens"), "Zoom", [{"data": True, "property": "lens"}, {"data": True, "property": "dof.focus_distance"}, {"property": "rotation_euler"}],
                 [1, 11], values=[[30, 2, 1.5, 0, 0], [50, 4, 1.5, 0, 0]]))
scene.frame_set(6)
assert abs(camera_data.lens - 40) < 1e-3 and abs(camera_data.dof.focus_distance - 3) < 1e-3
held = bpy.data.objects.new("Cup", None)
scene.collection.objects.link(held)
added = store.constraint_add(ref("Cup"), "Hand", "CHILD_OF")
store.relation_set(added["ref"], "target", ref("Rig"), allow_shared=True)
store.property_set(store._ref("objects", "Cup", [["c", "constraints", 0]]), "subtarget", 'up"per')
done(moves.write(ref("Cup"), "Pass", [{"constraint": "Hand"}], [1, 2], values=[[0], [1]], interpolation="CONSTANT"))
scene.frame_set(1)
assert held.constraints["Hand"].influence == 0
scene.frame_set(2)
assert held.constraints["Hand"].influence == 1
refused("Unsupported", lambda: moves.write(ref("Rig"), "No", [{"property": "name"}], [1], values=[[1]]))
refused("NotFound", lambda: moves.write(ref("Rig"), "No", [{"bone": "gone", "property": "location"}], [1], values=[[1, 1, 1]]))
refused("InvalidArgument", lambda: moves.write(ref("Rig"), "No", [{"property": "location"}, {"property": "location", "index": 0}], [1], values=[[1, 1, 1, 1]]))
refused("InvalidArgument", lambda: moves.write(ref("Rig"), "No", [{"property": "location"}], [2, 1], values=[[1, 1, 1]] * 2))
refused("Conflict", lambda: moves.write(ref("Rig"), "Talk", [{"property": "location"}], [1], values=[[1, 1, 1]]))
assert bpy.data.actions.get("No") is None and rig.animation_data.action.name == "Bow"

# --- Constraints and inverse kinematics become keys ------------------------------------------------
leg = moves.armature_build("Leg", [
    {"name": "thigh", "head": [5, 0, 2], "tail": [5, -0.1, 1]},
    {"name": "shin", "head": [5, -0.1, 1], "tail": [5, 0, 0], "parent": "thigh", "connected": True},
])
goal = bpy.data.objects.new("Goal", None)
scene.collection.objects.link(goal)
done(moves.write(ref("Goal"), "Step", [{"property": "location"}], [1, 21], values=[[5, 0, 0.2], [5, 0.8, 0.6]]))
shin = store._ref("objects", "Leg", [["p", "pose"], ["c", "bones", 1]])
solver = store.pose_constraint_add(shin, "Reach", "IK")
store.relation_set(solver["ref"], "target", ref("Goal"), allow_shared=True)
store.property_set(store._ref("objects", "Leg", [["p", "pose"], ["c", "bones", 1], ["c", "constraints", 0]]), "chain_count", 2)
legs = bpy.data.objects["Leg"]


def ankle(frame):
    scene.frame_set(frame)
    return legs.evaluated_get(bpy.context.evaluated_depsgraph_get()).pose.bones["shin"].tail.copy()


reached = [ankle(frame) for frame in (1, 11, 21)]
assert near(reached[2], (5, 0.8, 0.6), 1e-2), reached
scene.frame_set(7)
baked = done(moves.bake(ref("Leg"), "Step baked", 1, 21))
assert baked["muted"] == 1 and baked["keys"] == 21 * 2 * 10 and scene.frame_current == 7, baked
assert all(near(ankle(frame), place, 2e-3) for frame, place in zip((1, 11, 21), reached)), "baked keys move the leg elsewhere"

# An Object with a parent, and one that falls.
child, above = bpy.data.objects.new("Child", None), bpy.data.objects.new("Above", None)
scene.collection.objects.link(child)
scene.collection.objects.link(above)
above.location, above.rotation_euler = (1, 2, 3), (0, 0, math.pi / 2)
child.parent, child.matrix_parent_inverse, child.location = above, Matrix.Translation((0, 0, -3)), (1, 0, 0)
child.constraints.new("COPY_LOCATION").target = goal
scene.frame_set(21)
expected = child.evaluated_get(bpy.context.evaluated_depsgraph_get()).matrix_world.copy()
done(moves.bake(ref("Child"), "Child baked", 1, 21, 5))
scene.frame_set(21)
found = child.evaluated_get(bpy.context.evaluated_depsgraph_get()).matrix_world
assert near([v for row in found for v in row], [v for row in expected for v in row], 1e-3), (found, expected)

# --- The same movement on a skeleton with other names, rolls, size and rest pose -------------------
arms = [
    {"name": "hips", "head": [0, 0, 1], "tail": [0, 0, 1.5]},
    {"name": "arm", "head": [0, 0, 1.5], "tail": [1, 0, 1.5], "parent": "hips"},
    {"name": "hand", "head": [1, 0, 1.5], "tail": [1.3, 0, 1.5], "parent": "arm"},
]
slope = math.sqrt(0.5) * 2
other = [
    {"name": "pelvis", "head": [0, 0, 2], "tail": [0, 0, 3], "roll": 1.0},
    {"name": "clavicle", "head": [0, 0, 3], "tail": [0, 0, 3.1], "parent": "pelvis"},
    {"name": "L_arm", "head": [0, 0, 3], "tail": [slope, 0, 3 - slope], "parent": "clavicle", "roll": 0.7},
    {"name": "L_hand", "head": [slope, 0, 3 - slope], "tail": [slope * 1.3, 0, 3 - slope * 1.3], "parent": "L_arm"},
]
moves.armature_build("From", arms)
moves.armature_build("To", other)
to = bpy.data.objects["To"]
to.location, to.rotation_euler = (4, 4, 0), (0, 0, 0)
wave = [[*turn(0), 0, 0, 0, *Quaternion((1, 0, 0), a)] for a in (0, 0.6, 1.2)]
done(moves.write(ref("From"), "Wave", [
    {"bone": "hips", "property": "rotation_quaternion"}, {"bone": "hips", "property": "location"}, {"bone": "arm", "property": "rotation_quaternion"},
], [1, 11, 21], values=[[*row[:4], 0, 0.1 * at, 0, *row[7:]] for at, row in enumerate(wave)]))
mapped = [{"source": "hips", "target": "pelvis"}, {"source": "arm", "target": "L_arm"}, {"source": "hand", "target": "L_hand"}]
refused("NotFound", lambda: moves.retarget(ref("From"), ref("To"), [{"source": "hips", "target": "gone"}], "X", 1, 21))
copied = done(moves.retarget(ref("From"), ref("To"), mapped, "Wave copied", 1, 21, 5))
assert copied["root"] == "pelvis" and abs(copied["scale"] - 2) < 0.15 and copied["frames"] == 5, copied


def direction(name, first, second, frame):
    scene.frame_set(frame)
    item = bpy.data.objects[name].evaluated_get(bpy.context.evaluated_depsgraph_get())
    return (item.pose.bones[second].head - item.pose.bones[first].head).normalized()


for frame in (1, 11, 21):
    same = direction("From", "arm", "hand", frame).dot(direction("To", "L_arm", "L_hand", frame))
    assert same > 0.9999, (frame, same)
scene.frame_set(21)
assert abs(to.pose.bones["pelvis"].head.z - (2 + 0.2 * copied["scale"])) < 1e-3, to.pose.bones["pelvis"].head

# --- Measuring while it moves ----------------------------------------------------------------------
ball = bpy.data.objects.new("Ball", bpy.data.meshes.new("Ball"))
ball.data.from_pydata([(-.5, -.5, -.5), (.5, -.5, -.5), (.5, .5, -.5), (-.5, .5, -.5), (-.5, -.5, .5), (.5, -.5, .5), (.5, .5, .5), (-.5, .5, .5)], [],
                      [(3, 2, 1, 0), (4, 5, 6, 7), (0, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)])
scene.collection.objects.link(ball)
wall = bpy.data.objects.new("Wall", ball.data)
scene.collection.objects.link(wall)
wall.location = (20, 0, 0.5)
done(moves.write(ref("Ball"), "Roll", [{"property": "location"}], [1, 5], values=[[17, 0, 0.5], [19.5, 0, 0.25]]))
scene.frame_set(3)
measured = done(moves.measure(
    1, 5, 2, bones=[{"object_ref": ref("To"), "bone": "pelvis"}], pairs=[{"a_ref": ref("Ball"), "b_ref": ref("Wall")}],
    floor={"object_refs": [ref("Ball")], "height": 0.0},
))
assert scene.frame_current == 3 and measured["pairs"][0]["crossing_frames"] == [5], measured
assert near(measured["pairs"][0]["gaps"], [2, 0.75, 0], 1e-3) and near(measured["floor"][0]["heights"], [0, -0.125, -0.25], 1e-3), measured
assert measured["floor"][0]["touching_frames"] == [1] and measured["floor"][0]["below_frames"] == [3, 5]
assert near(measured["bones"][0]["places"][0], to.matrix_world @ Vector((0, 0, 2)), 0.3)
refused("ResourceExhausted", lambda: moves.measure(1, 9001, 1, bones=[{"object_ref": ref("To"), "bone": "pelvis"}]))

# --- Cloth that stays in the file -------------------------------------------------------------------
bpy.ops.mesh.primitive_grid_add(x_subdivisions=6, y_subdivisions=6, location=(30, 0, 3))
cloth = bpy.context.active_object
cloth.name = "Cloth"
store.modifier_add(ref("Cloth"), "Cloth", "CLOTH")
half = moves.simulation_bake([ref("Cloth")], 1, 12)
next(half)
half.close()
assert not cloth.modifiers["Cloth"].point_cache.is_baked and cloth.modifiers["Cloth"].point_cache.frame_end == 250
kept = done(moves.simulation_bake([ref("Cloth")], 1, 12))
assert kept["simulations"] == 1 and cloth.modifiers["Cloth"].point_cache.is_baked
refused("Conflict", lambda: moves.simulation_bake([ref("Cloth")], 1, 12))


def lowest():
    bpy.context.scene.frame_set(12)
    shown = bpy.data.objects["Cloth"].evaluated_get(bpy.context.evaluated_depsgraph_get())
    return min((shown.matrix_world @ vertex.co).z for vertex in shown.data.vertices)


fallen = lowest()
assert fallen < 2.9, fallen

# --- Pictures and video ----------------------------------------------------------------------------
scene.render.engine = "CYCLES"
scene.cycles.samples, scene.cycles.use_denoising = 1, False
scene.render.resolution_x, scene.render.resolution_y = 64, 48
camera.animation_data_clear()
camera.location, camera.rotation_euler = (18, -12, 1), (math.pi / 2, 0, 0)
scene.frame_set(2)
filmed = done(movie.animation("shots", 1, 5, name="roll", transparent=True))
assert filmed["complete"] and filmed["pictures"] == 5 and filmed["next_frame"] is None and scene.frame_current == 2, filmed
pictures = sorted(path.name for path in (workspace / "shots").iterdir())
assert pictures == [f"roll_{frame:06d}.png" for frame in range(1, 6)], pictures
data = (workspace / "shots" / pictures[0]).read_bytes()
assert data[25] == 6 and not scene.render.film_transparent, "no transparency in the picture, or it stays on"
assert len({hashlib.sha256((workspace / "shots" / name).read_bytes()).hexdigest() for name in pictures}) > 1
done(movie.animation("shots", 2, 2, name="roll"))  # its own pictures can be made again
(workspace / "shots" / "roll_000009.png").write_bytes(b"mine")
refused("Conflict", lambda: movie.animation("shots", 8, 9, name="roll"))
assert not (workspace / "shots" / "roll_000008.png").exists(), "the old file was found too late"
short = done(movie.animation("shots", 20, 24, name="late", seconds=0.0))
assert not short["complete"] and short["pictures"] == 1 and short["next_frame"] == 21, short
refused("InvalidArgument", lambda: movie.animation("shots", 1, 2, name="../x"))
refused("PolicyDenied", lambda: movie.animation("../out", 1, 2))


def png(path, color, side=64):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(b"".join(b"\0" + bytes(color) * side for _ in range(side)))) + chunk(b"IEND", b""))


if bpy.app.ffmpeg.supported:
    (workspace / "flat").mkdir()
    shades = [(200, 40, 40)] * 5 + [(40, 90, 200)] * 5
    for at, shade in enumerate(shades):
        png(workspace / "flat" / f"frame_{at:06d}.png", shade)
    import wave as sound_file
    with sound_file.open(str(workspace / "tone.wav"), "wb") as tone:
        tone.setnchannels(1), tone.setsampwidth(2), tone.setframerate(8000)
        tone.writeframes(b"".join(struct.pack("<h", int(8000 * math.sin(at / 3))) for at in range(8000)))
    before = state()
    for name, audio in (("flat.mp4", None), ("heard.mp4", "tone.wav"), ("flat.webm", None)):
        made = movie.video("flat", name, 0, 9, 29.97, audio=audio)
        assert made["pictures"] == 10 and made["sha256"] == hashlib.sha256((workspace / name).read_bytes()).hexdigest()
        clip = bpy.data.movieclips.load(str(workspace / name))
        assert clip.frame_duration == 10 and tuple(clip.size) == (64, 64) and abs(clip.fps - 29.97) < 0.01, (clip.frame_duration, clip.fps)
        bpy.data.movieclips.remove(clip)
        # The colours of the pictures are the colours of the video.
        shown = bpy.data.images.load(str(workspace / name))
        shown.source = "MOVIE"
        level = [round(value * 255) for value in shown.pixels[:3]]
        bpy.data.images.remove(shown)
        assert all(abs(a - b) <= 6 for a, b in zip(level, shades[0])), (name, level)
    assert state() == before, "the video leaves something in the document"
    assert not [path for path in workspace.iterdir() if path.name.startswith(".semwright")]
    refused("Conflict", lambda: movie.video("flat", "flat.mp4", 0, 9, 30))
    refused("NotFound", lambda: movie.video("flat", "more.mp4", 0, 10, 30))
    png(workspace / "flat" / "frame_000010.png", (0, 0, 0), 32)
    refused("InvalidArgument", lambda: movie.video("flat", "more.mp4", 0, 10, 30))

# --- Everything survives a save, and a model goes out and comes back -------------------------------
calls("blender.file.save_new", {"path": "all.blend"})
calls("blender.file.open", {"path": "all.blend"})
store.changed()
assert abs(lowest() - fallen) < 1e-4, "the kept cloth moved"
assert {"Bow", "Talk", "Step", "Step baked", "Wave copied"} <= {action.name for action in bpy.data.actions}

bpy.ops.wm.read_factory_settings(use_empty=True)
store.changed()
scene = bpy.context.scene
moves.armature_build("Rig", bones)
body = tube("Body")
material = bpy.data.materials.new("Skin")
semantic_png = workspace / "skin.png"
png(semantic_png, (10, 200, 30), 8)
if material.node_tree is None:
    material.use_nodes = True
image_node = material.node_tree.nodes.new("ShaderNodeTexImage")
image_node.image = bpy.data.images.load(str(semantic_png))
material.node_tree.links.new(image_node.outputs["Color"], material.node_tree.nodes["Principled BSDF"].inputs["Base Color"])
body.data.materials.append(material)
done(moves.armature_bind(ref("Rig"), [ref("Body")]))
done(bulk.shape_keys_write(ref("Body"), ["smile", "blink"], path="faces.npy"))
done(moves.write(ref("Rig"), "Bow", channels[:2], {"start": 1}, values=rows[:, :7].tolist()))
done(moves.write(ref("Body"), "Talk", [{"shape_key": "smile"}], [1, 24], values=[[0], [1]]))
holder = bpy.data.collections.new("Actor")
scene.collection.children.link(holder)
for name in ("Rig", "Body"):
    holder.objects.link(bpy.data.objects[name])
bpy.data.actions.new("Old take").use_fake_user = True
refused("PolicyDenied", lambda: calls("blender.export.glb", {"collection": "Actor", "path": "actor.glb"}))
calls("blender.export.glb", {"collection": "Actor", "path": "together.glb", "active_only": True})
joined = model_import._glb_document((workspace / "together.glb").read_bytes())[0]["animations"]
assert len(joined) == 1, joined
assert {channel["target"]["path"] for channel in joined[0]["channels"]} >= {"rotation", "weights"}, joined
bpy.data.actions.remove(bpy.data.actions["Old take"])
calls("blender.export.glb", {"collection": "Actor", "path": "actor.glb"})

before = state()
scene.frame_start, scene.frame_end = 3, 77
brought = done(models.import_model("actor.glb", "Guest"))
counts = brought["counts"]
assert counts["armatures"] == 1 and counts["bones"] == 2 and counts["shape_keys"] == 3 and counts["images"] == 1, counts
assert counts["actions"] >= 2 and counts["vertices"] >= count and brought["dropped_textures"] == 0, counts
assert near(brought["bounds"]["max"][2:], (2,), 0.2) and (scene.frame_start, scene.frame_end) == (3, 77), brought["bounds"]
assert store._resolve(brought["objects"][0]["ref"])[3].type == "ARMATURE"
assert all(item.users_collection == (bpy.data.collections["Guest"],) for item in bpy.data.collections["Guest"].objects)
assert sorted(item.name for item in bpy.data.collections) == ["Actor", "Guest"] and not list(private.iterdir())
assert all(image.packed_file is not None for image in bpy.data.images if image.name not in before["images"])
refused("Conflict", lambda: models.import_model("actor.glb", "Guest"))

before = state()
half = models.import_model("actor.glb", "Stopped")
next(half)
next(half)
half.close()
assert state() == before and not list(private.iterdir()), "a stopped import leaves something"


def glb(document, binary=b""):
    text = json.dumps({"asset": {"version": "2.0"}, **document}).encode()
    text += b" " * (-len(text) % 4)
    binary += b"\0" * (-len(binary) % 4)
    body = struct.pack("<II", len(text), 0x4E4F534A) + text + (struct.pack("<II", len(binary), 0x004E4942) + binary if binary else b"")
    return struct.pack("<4sII", b"glTF", 2, 12 + len(body)) + body


bomb = b"\x89PNG\r\n\x1a\n" + struct.pack(">I4sIIBBBBB", 13, b"IHDR", 60000, 60000, 8, 2, 0, 0, 0) + b"\0" * 8
for name, document, binary, code in (
    ("outside", {"buffers": [{"byteLength": 4, "uri": "other.bin"}]}, b"", "Unsupported"),
    ("picture", {"images": [{"uri": "/etc/passwd"}]}, b"", "Unsupported"),
    ("crowd", {"nodes": [{"mesh": 0, "extensions": {"EXT_mesh_gpu_instancing": {"attributes": {"TRANSLATION": 0}}}}],
               "accessors": [{"count": 20_000, "componentType": 5126, "type": "VEC3"}]}, b"", "ResourceExhausted"),
    ("large", {"accessors": [{"count": 10**9, "componentType": 5126, "type": "SCALAR"}]}, b"", "ResourceExhausted"),
    ("bomb", {"images": [{"bufferView": 0, "mimeType": "image/png"}], "bufferViews": [{"buffer": 0, "byteLength": len(bomb)}],
              "buffers": [{"byteLength": len(bomb)}]}, bomb, "ResourceExhausted"),
    ("wrong", {"meshes": [{"primitives": [{"attributes": {"POSITION": 7}}]}]}, b"", "InvalidArgument"),
    ("loop", {"scene": 0, "scenes": [{"nodes": [0]}], "nodes": [{"children": [0]}]}, b"", "Unsupported"),
):
    (workspace / f"{name}.glb").write_bytes(glb(document, binary))
    refused(code, lambda name=name: models.import_model(f"{name}.glb", "Bad"))
(workspace / "cut.glb").write_bytes((workspace / "actor.glb").read_bytes()[:5000])
refused("InvalidArgument", lambda: models.import_model("cut.glb", "Bad"))
(workspace / "link.glb").symlink_to(workspace / "actor.glb")
refused("PolicyDenied", lambda: models.import_model("link.glb", "Bad"))

# The other formats. An .obj asks for a library beside it, which it never gets.
(workspace / "box.mtl").write_text("newmtl Red\nmap_Kd skin.png\n")
(workspace / "box.obj").write_text("mtllib box.mtl\no Box\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nusemtl Red\nf 1 2 3 4\n")
(workspace / "box.ply").write_text("ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n")
(workspace / "box.stl").write_text("solid a\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid a\n")
(workspace / "walk.bvh").write_text(
    "HIERARCHY\nROOT Hips\n{\nOFFSET 0 0 0\nCHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation\nJOINT Chest\n{\nOFFSET 0 10 0\n"
    "CHANNELS 3 Zrotation Xrotation Yrotation\nEnd Site\n{\nOFFSET 0 10 0\n}\n}\n}\nMOTION\nFrames: 3\nFrame Time: 0.0416667\n"
    + "0 0 0 0 0 0 0 0 0\n0 1 0 0 0 0 0 20 0\n0 2 0 0 0 0 0 40 0\n")
for name, vertices in (("box.obj", 4), ("box.ply", 3), ("box.stl", 3)):
    images = len(bpy.data.images)
    came = done(models.import_model(name, name, 2.0))
    assert came["counts"]["vertices"] == vertices and len(bpy.data.images) == images, (name, came)
    size = [b - a for a, b in zip(came["bounds"]["min"], came["bounds"]["max"])]
    assert abs(max(size) - 2) < 1e-3, (name, came["bounds"])
# The library an .obj names is not read, wherever it is, and the answer counts it.
(private / "outside.mtl").write_text("newmtl Red\nKd 1 0 0\nmap_Kd outside.png\n")
square = "o Box\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nusemtl Red\nf 1 2 3 4\n"
for at, (line, files_asked) in enumerate((
    ("mtllib ../outside.mtl\n", 1), (" \t mtllib ../outside.mtl\r\n", 1), ("\\\n mtllib \\\n ../outside.mtl\n", 1),
    (f"mtllib {(private / 'outside.mtl').as_posix()}\nmtllib box.mtl\n", 2), ("# mtllib ../outside.mtl\n", 0),
)):
    (workspace / f"asks{at}.obj").write_text(line + square, newline="")
    came = done(models.import_model(f"asks{at}.obj", f"Asks {at}"))
    assert came["dropped_material_files"] == files_asked and came["counts"]["vertices"] == 4, (line, came)
    shown = bpy.data.objects[came["objects"][0]["name"]].data.materials
    assert all(tuple(round(v, 2) for v in material.diffuse_color[:3]) != (1, 0, 0) for material in shown if material), line
    assert came["counts"]["images"] == 0, came
(private / "outside.mtl").unlink()
assert done(models.import_model("box.stl", "No library"))["dropped_material_files"] == 0

# No picture keeps a path to a file outside, whatever kind it is. One made or packed inside stays.
(workspace / "tiles").mkdir()
for tile in (1001, 1002):
    png(workspace / "tiles" / f"skin.{tile}.png", (9, 9, 9), 4)
pictures = []
for source, file in (("FILE", "skin.png"), ("MOVIE", "clip.mp4"), ("SEQUENCE", "shot_0001.png"), ("TILED", "tiles/skin.<UDIM>.png")):
    image = bpy.data.images.new(f"Outside {source}", 4, 4)
    image.source, image.filepath_raw = source, str(workspace / file)
    pictures.append(image)
packed = bpy.data.images.load(str(workspace / "skin.png"))
packed.pack()
drawn = bpy.data.images.new("Drawn", 4, 4)
new = {*pictures, packed, drawn}
assert models._drop_outside_pictures(new) == 4 and new == {packed, drawn}, new
assert not [image.name for image in bpy.data.images if image.name.startswith("Outside")]
# The same through a file: an .fbx that names its picture in tiles by its path.
bpy.data.images.remove(drawn)
tiled = bpy.data.images.load(str(workspace / "tiles" / "skin.1001.png"))
tiled.source, tiled.filepath = "TILED", str(workspace / "tiles" / "skin.<UDIM>.png")
painted = bpy.data.materials["Skin"].node_tree.nodes
kept_image = next(node for node in painted if node.type == "TEX_IMAGE").image
next(node for node in painted if node.type == "TEX_IMAGE").image = tiled
bpy.ops.object.select_all(action="DESELECT")
bpy.data.objects["Body"].select_set(True)
bpy.ops.export_scene.fbx(filepath=str(workspace / "tiled.fbx"), use_selection=True, path_mode="ABSOLUTE")
next(node for node in painted if node.type == "TEX_IMAGE").image = kept_image
bpy.data.images.remove(tiled)
known = set(bpy.data.images)
came = done(models.import_model("tiled.fbx", "Tiled"))
assert came["dropped_textures"] == 1 and set(bpy.data.images) == known, (came, set(bpy.data.images) - known)

walked = done(models.import_model("walk.bvh", "Walk", 0.1))
assert walked["counts"]["bones"] == 2 and walked["actions"][0]["frame_end"] == 3, walked
bpy.ops.object.select_all(action="DESELECT")
for item in bpy.data.collections["Actor"].objects:
    item.select_set(True)
bpy.ops.export_scene.fbx(filepath=str(workspace / "actor.fbx"), use_selection=True, add_leaf_bones=False, path_mode="COPY", embed_textures=True)
came = done(models.import_model("actor.fbx", "From FBX"))
assert came["counts"]["bones"] == 2 and came["counts"]["shape_keys"] >= 3 and came["counts"]["actions"] >= 1, came["counts"]
(workspace / "noise.fbx").write_bytes(b"Kaydara FBX Binary  \x00\x1a\x00" + bytes(range(256)) * 8)
before = state()
refused("Unsupported", lambda: models.import_model("noise.fbx", "Bad"))
assert state() == before and not list(private.iterdir())

# --- One step at a time ----------------------------------------------------------------------------
runner, closed = jobs.Jobs(), []
jobs.STEP_SECONDS = 0.0


def slow():
    try:
        for at in range(3):
            yield at, 3
        return {"finished": True}
    finally:
        closed.append(True)


answer = runner.start("one", {}, slow())
assert answer == {"job": runner.identifier, "done": 0, "total": 3}
runner.require(answer["job"])
runner.advance()
assert runner.start("two", {}, slow())["done"] == 0 and len(closed) == 1, "the first one still runs"
refused("NotFound", lambda: runner.require(answer["job"]))
runner.advance(), runner.advance()
assert runner.advance() == {"result": {"finished": True}} and not runner.stop() and len(closed) == 2
print(f"scene work oracle passed on Blender {bpy.app.version_string}")
