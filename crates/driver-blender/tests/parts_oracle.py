"""Real-Blender oracle for driver.blender.semantic.outside.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/parts_oracle.py
(or with any Python that can `import bpy`).

One house with an Attic and a Study, each the work of a different task. Every case asks what a
change reaches outside the Attic, then makes that change and compares the whole Study before and
after: whatever really changed there must have been named. Four more scenes show pieces of the
house. The ones that look different after a change must be among the scenes it can have altered.
"""
import importlib.util
import json
import sys
import tempfile
import types
from pathlib import Path

import bpy

SOURCE = Path(__file__).resolve().parents[1] / "src"
package = types.ModuleType("semwright_blender_runtime")
package.__path__ = [str(SOURCE)]
sys.modules["semwright_blender_runtime"] = package


def load(name):
    spec = importlib.util.spec_from_file_location(f"semwright_blender_runtime.{name}", SOURCE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


semantic = load("semantic")
operations = load("operations")
parts = load("parts")
load("arrays")
animation = load("animation")
arrays = sys.modules["semwright_blender_runtime.arrays"]
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "adapters" / "blender"))
from semwright_blender.commands import Workspace, assign_material, publish_new  # noqa: E402

workspace = Path(tempfile.mkdtemp(prefix="semwright-parts-")).resolve(strict=True)
house = workspace / "house.blend"
D = bpy.data


def mesh(name, material=None):
    data = D.meshes.new(name)
    data.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [], [(0, 1, 2, 3)])
    if material:
        data.materials.append(material)
    return data


def new_object(name, data, *collections):
    item = D.objects.new(name, data)
    for collection in collections:
        collection.objects.link(item)
    return item


def build():
    """The file as the two tasks find it."""
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    attic, study, props = (D.collections.new(name) for name in ("Attic", "Study", "Attic Props"))
    scene.collection.children.link(attic)
    scene.collection.children.link(study)
    attic.children.link(props)
    oak, plaster, spare = (D.materials.new(name) for name in ("Oak", "Plaster", "Spare"))
    spare.use_fake_user = True
    for material in (oak, plaster, spare):
        material.use_nodes = True
    picture = D.images.new("Picture", 4, 4)
    for material in (plaster, spare):
        node = material.node_tree.nodes.new("ShaderNodeTexImage")
        node.image = picture
    floor = new_object("Attic Floor", mesh("Attic Floor", oak), attic)
    new_object("Attic Wall", mesh("Attic Wall", plaster), attic)
    new_object("Trunk", mesh("Trunk", D.materials.new("Leather")), props)
    chair = mesh("Chair", D.materials.new("Cane"))
    new_object("Attic Chair", chair, attic)
    new_object("Study Chair", chair, study)
    new_object("Study Table", mesh("Study Table", oak), study)
    new_object("Study Vase", mesh("Study Vase"), study)
    new_object("Beam", mesh("Beam"), attic, study)
    lamp = D.lights.new("Study Lamp", "POINT")
    new_object("Study Lamp", lamp, study)
    new_object("Attic Lamp", D.lights.new("Attic Lamp", "POINT"), attic)
    hook = new_object("Hook", None, attic)
    hanging = new_object("Study Mobile", mesh("Study Mobile"), study)
    hanging.parent = hook
    post = new_object("Post", None, attic)
    follower = new_object("Study Follower", None, study)
    follower.constraints.new("COPY_LOCATION").target = post
    new_object("Loose", None, scene.collection)
    shown = D.collections.new("Attic Sign")
    attic.children.link(shown)
    new_object("Sign", mesh("Sign"), shown)
    window = new_object("Study Window", None, study)
    window.instance_type = "COLLECTION"
    window.instance_collection = shown
    cutter = new_object("Attic Cutter", mesh("Attic Cutter"), attic)
    wall = new_object("Study Wall", mesh("Study Wall"), study)
    wall.modifiers.new("Cut", "BOOLEAN").object = cutter
    # These only follow where the Stand is.
    stand = new_object("Stand", mesh("Stand", D.materials.new("Tin")), attic)
    stand.modifiers.new("Thick", "SOLIDIFY")
    stand.vertex_groups.new(name="Top").add([0], 1.0, "REPLACE")
    new_object("Study Flag", mesh("Study Flag"), study).parent = stand
    new_object("Study Shade", None, study).constraints.new("CHILD_OF").target = stand
    new_object("Study Twin", mesh("Study Twin"), study).modifiers.new("Mirror", "MIRROR").mirror_object = stand
    eye = new_object("Study Eye", D.cameras.new("Study Eye"), study)
    eye.data.dof.focus_object = stand
    dimmer = lamp.driver_add("energy").driver
    dimmer.expression, height = "z", dimmer.variables.new()
    height.name, height.type = "z", "TRANSFORMS"
    height.targets[0].id, height.targets[0].transform_type = stand, "LOC_Z"
    # Next to them, each of these uses more than the place of a Post of its own.
    for name, kind in (("Post A", "MESH"), ("Post B", "MESH"), ("Post C", "CURVE"), ("Post D", "MESH")):
        data = mesh(name)
        if kind == "CURVE":
            data = D.curves.new(name, "CURVE")
            data.dimensions = "3D"
            data.splines.new("POLY").points.add(1)
            data.splines[0].points[1].co = (4, 0, 0, 1)
        new_object(name, data, attic)
    corner = new_object("Study Corner", None, study)
    corner.parent, corner.parent_type, corner.parent_vertices = D.objects["Post A"], "VERTEX", (2, 0, 0)
    lying = new_object("Study Leaf", None, study)
    lying.location = (0.5, 0.5, 3)
    lying.constraints.new("SHRINKWRAP").target = D.objects["Post B"]
    new_object("Study Cart", None, study).parent = D.objects["Post C"]
    gauge = new_object("Study Gauge", None, study).driver_add("location", 2).driver
    gauge.expression, reading = "v", gauge.variables.new()
    reading.name, reading.targets[0].id, reading.targets[0].data_path = "v", D.objects["Post D"], '["level"]'
    D.objects["Post D"]["level"] = 1.0
    # The Lift moves itself by one of its own settings, and somebody else's Rope hangs from it.
    lift = new_object("Lift", mesh("Lift"), attic)
    lift["floor"] = 1.0
    motor = lift.driver_add("location", 2).driver
    motor.expression, wish = "f", motor.variables.new()
    wish.name, wish.targets[0].id, wish.targets[0].data_path = "f", lift, '["floor"]'
    new_object("Study Rope", None, study).parent = lift
    swing = D.actions.new("Swing")
    for name in ("Attic Bell", "Study Bell"):
        bell = new_object(name, None, attic if name.startswith("Attic") else study)
        bell.animation_data_create().action = swing
    skeleton = D.armatures.new("Guard")
    guard = new_object("Attic Guard", skeleton, attic)
    new_object("Study Guard", skeleton, study)
    bpy.context.view_layer.objects.active = guard
    bpy.ops.object.mode_set(mode="EDIT")
    skeleton.edit_bones.new("Neck").tail = (0, 0, 1)
    bpy.ops.object.mode_set(mode="OBJECT")
    bpy.context.view_layer.objects.active = None
    D.objects["Attic Chair"].vertex_groups.new(name="Back")
    scene.world = D.worlds.new("Sky")
    views = {name: D.scenes.new(name) for name in ("Attic View", "Study View", "Vase View", "Backdrop")}
    views["Attic View"].collection.children.link(attic)
    views["Study View"].collection.children.link(study)
    views["Vase View"].collection.objects.link(D.objects["Study Vase"])
    views["Backdrop"].background_set = views["Attic View"]
    del floor
    bpy.ops.wm.save_as_mainfile(filepath=str(house))


build()
store = semantic.SemanticStore(bpy, workspace)
tools = operations.ProfessionalOperations(bpy, store)
part = parts.Parts(bpy, store)
files = arrays.Numbers(store, Workspace(workspace), publish_new)
bulk = arrays.BulkMesh(bpy, store, files)
moves = animation.Animation(bpy, store, files)


def reopen():
    bpy.ops.wm.open_mainfile(filepath=str(house))
    store.changed()
    part.document_opened()


def ref(root, name, path=None):
    return store._ref(root, name, path)


def mesh_facts(item):
    evaluated = item.evaluated_get(bpy.context.evaluated_depsgraph_get())
    try:
        data = evaluated.to_mesh()
    except RuntimeError:
        return None
    facts = [[round(value, 5) for value in vertex.co] for vertex in data.vertices]
    evaluated.to_mesh_clear()
    return facts


def material_facts(material):
    if material is None:
        return None
    facts = [material.name, list(material.diffuse_color)]
    for node in material.node_tree.nodes if material.node_tree else ():
        facts.append([node.name, getattr(getattr(node, "image", None), "name", None),
                      [str(getattr(socket, "default_value", "")) if not hasattr(getattr(socket, "default_value", ""), "__len__")
                       or isinstance(getattr(socket, "default_value", ""), str)
                       else list(socket.default_value) for socket in node.inputs]])
    image = [node.image for node in (material.node_tree.nodes if material.node_tree else ()) if getattr(node, "image", None)]
    facts.append([[item.name, item.use_fake_user, list(item.pixels)[:8]] for item in image])
    return facts


def look(scene):
    """What the scene shows, the one behind it included."""
    if scene is None:
        return []
    scene.view_layers[0].update()
    graph, facts = scene.view_layers[0].depsgraph, [look(scene.background_set), scene.frame_end, len(scene.timeline_markers)]
    for item in sorted(scene.objects, key=lambda item: item.session_uid):
        shown = item.evaluated_get(graph)
        facts.append([
            item.session_uid, [[round(value, 5) for value in row] for row in shown.matrix_world], shown.hide_render,
            [[round(value, 5) for value in vertex.co] for vertex in shown.data.vertices] if shown.type == "MESH" else None,
            shown.data.energy if shown.type == "LIGHT" else None, [material_facts(slot.material) for slot in item.material_slots],
        ])
    return facts


def study():
    """Everything a person would see of the Study, plus the settings of the file."""
    bpy.context.view_layer.update()
    result = {}
    others = [item for item in D.objects if item.name in STUDY or item.name in ("Beam", "Loose")]
    for item in others:
        action = getattr(item.animation_data, "action", None) if item.animation_data else None
        light = item.data if isinstance(item.data, bpy.types.Light) else None
        shown = item.instance_collection
        result[item.name] = json.dumps([
            [[round(value, 5) for value in row] for row in item.matrix_world],
            item.hide_viewport, item.hide_render, sorted(c.name for c in item.users_collection),
            item.parent.session_uid if item.parent else None, sorted(item.keys()),
            mesh_facts(item), [group.name for group in item.vertex_groups],
            [material_facts(slot.material) for slot in item.material_slots],
            [light.energy, list(light.color)] if light else None,
            [sorted(o.name for o in shown.all_objects), [mesh_facts(o) for o in shown.all_objects]] if shown else None,
            sorted((m.name, m.type) for m in item.modifiers), sorted(c.name for c in item.constraints),
            action.name if action else None,
            [[bone.name, bone.use_relative_parent, sorted(bone.keys())] for bone in item.data.bones] if item.type == "ARMATURE" else None,
            [item.data.use_mirror_x, sorted(k.name for k in item.data.shape_keys.key_blocks) if item.data.shape_keys else None,
             [group.lock_weight for group in item.vertex_groups]] if item.type == "MESH" else None,
        ], sort_keys=True)
    for name in STUDY:
        result.setdefault(name, None)
    scene = bpy.context.scene
    result["Scene"] = json.dumps([scene.frame_end, scene.render.resolution_x, scene.world.name if scene.world else None,
                                  list(scene.world.color) if scene.world else None, len(scene.timeline_markers)])
    result["Spare"] = json.dumps(material_facts(D.materials.get("Spare")))
    result["Study"] = json.dumps([D.collections.get("Study") is not None and D.collections["Study"].hide_viewport])
    return result


STUDY = [item.name for item in D.collections["Study"].objects if item.name != "Beam"]
FREE = object()


def case(command, args, run, outside, setup=None, scenes=None):
    """`outside` is what must be named: exact names, or FREE when only the check below applies.
    `scenes` is what the change can alter, when that matters."""
    reopen()
    if setup:
        setup()
        store.changed()
    values = args() if callable(args) else args
    before, looked = study(), {scene.name: look(scene) for scene in D.scenes}
    answer = part.outside(command, values, ["Attic"])
    assert set(answer) == {"known", "outside", "count"}, answer
    assert answer["known"] is True, (command, answer)
    named = [item["name"] for item in answer["outside"]]
    with part.running(command, values):
        run(values)
    after, altered = study(), part.altered_scenes()
    other = {name for name, facts in looked.items() if facts != look(D.scenes[name])}
    assert other <= set(altered), f"{command} {values}: {sorted(other)} look different, only {altered} would be played"
    if scenes is not None:
        assert altered == scenes, f"{command} {values}: {altered} would be played, expected {scenes}"
    changed = {name for name in before if before[name] != after.get(name)}
    names = {"Scene": bpy.context.scene.name}
    missed = {names.get(name, name) for name in changed} - set(named)
    # Past eight names only the count says how much more there is.
    assert len(missed) <= answer["count"] - len(named), f"{command} {values}: changed {sorted(missed)} without naming it, only {named}"
    if outside is not FREE:
        assert sorted(named) == sorted(outside), f"{command} {values}: named {named}, expected {outside}"
    assert len(named) == min(answer["count"], 8), answer
    return answer


def move(name):
    return lambda _: setattr(D.objects[name], "location", (5, 5, 5))


def set_property(a):
    store.property_set(a["ref"], a["property"], a["value"], allow_shared=True)


def prop(root, name, key, value, path=None):
    return lambda: {"ref": ref(root, name, path), "property": key, "value": value}


SET = "driver.blender.semantic.property.set"
MOVE = "driver.blender.object.transform"

# The task's own work never needs a question.
for name in ("Attic Floor", "Attic Wall", "Trunk", "Attic Lamp", "Attic Chair"):
    case(MOVE, {"name": name, "location": [5, 5, 5]}, move(name), [])
case(SET, prop("objects", "Attic Floor", "location", [1.0, 2.0, 3.0]), set_property, [])
case(SET, prop("lights", "Attic Lamp", "energy", 5.0), set_property, [])
case(SET, prop("objects", "Attic Lamp", "energy", 5.0, [("p", "data")]), set_property, [])
case(SET, prop("materials", "Leather", "metallic", 0.5), set_property, [])
case(SET, prop("collections", "Attic Props", "hide_render", True), set_property, [])
case("driver.blender.mesh.shade.set", lambda: {"object_ref": ref("objects", "Trunk"), "mode": "SMOOTH"},
     lambda a: tools.shade_set(a["object_ref"], a["mode"]), [])
case("driver.blender.object.join", lambda: {"object_ref": ref("objects", "Trunk"), "source_refs": [ref("objects", "Attic Wall")]},
     lambda a: tools.join(a["object_ref"], a["source_refs"]), [])
# The Attic Chair shares its mesh with the Study Chair, but not its modifiers or its movement.
case("driver.blender.modifier.add", lambda: {"object_ref": ref("objects", "Attic Chair"), "name": "Round", "type": "SUBSURF"},
     lambda a: store.modifier_add(a["object_ref"], a["name"], a["type"]), [])
case("driver.blender.animation.keyframe.insert", lambda: {"ref": ref("objects", "Attic Chair"), "property": "location", "frame": 1},
     lambda a: store.keyframe_insert(a["ref"], a["property"], a["frame"]), [])
# Reading someone else's data to use it in one's own part changes nothing of theirs.
case("driver.blender.semantic.relation.set",
     lambda: {"ref": ref("objects", "Trunk"), "property": "parent", "target_ref": ref("objects", "Study Table")},
     lambda a: store.relation_set(a["ref"], a["property"], a["target_ref"]), [])
case("driver.blender.mesh.boolean",
     lambda: {"object_ref": ref("objects", "Trunk"), "operand_ref": ref("objects", "Study Table"), "operation": "UNION"},
     lambda a: tools.boolean(a["object_ref"], a["operand_ref"], a["operation"]), [])
case("driver.blender.semantic.datablock.copy", lambda: {"ref": ref("materials", "Oak"), "name": "Attic Oak"},
     lambda a: store.datablock_copy(a["ref"], a["name"]), [])
case("driver.blender.semantic.object.create", lambda: {"name": "Rug", "collection_ref": ref("collections", "Attic")},
     lambda a: store.object_create(a["name"], None, a["collection_ref"]), [])
for command in ("collection.create", "material.create", "file.save", "file.save_current", "render", "export.glb"):
    case(f"driver.blender.{command}", {}, lambda _: None, [])



# A new mesh goes into the active collection, an empty into the scene.
def activate(name):
    def run():
        layer = bpy.context.view_layer
        top = layer.layer_collection
        layer.active_layer_collection = top.children[name] if name else top
    return run


def add_cube(_):
    bpy.ops.mesh.primitive_cube_add()


NEW = "driver.blender.object.create"
CUBE = {"name": "Box", "primitive": "cube"}
case(NEW, CUBE, add_cube, [], activate(None))
case(NEW, CUBE, add_cube, [], activate("Attic"))
case(NEW, CUBE, add_cube, ["Study"], activate("Study"))
case(NEW, {"name": "Mark", "primitive": "empty"}, lambda _: None, [], activate("Study"))

# Someone else's work, directly.
case(MOVE, {"name": "Study Table", "location": [5, 5, 5]}, move("Study Table"), ["Study Table"])
case("driver.blender.object.delete", {"name": "Study Lamp"}, lambda _: D.objects.remove(D.objects["Study Lamp"]), ["Study Lamp"])
case(SET, prop("lights", "Study Lamp", "energy", 0.0), set_property, ["Study Lamp"])
case(SET, prop("objects", "Study Lamp", "energy", 0.0, [("p", "data")]), set_property, ["Study Lamp"])
whole = case(SET, prop("collections", "Study", "hide_viewport", True), set_property, FREE)
assert whole["outside"][0] == {"type": "Collection", "name": "Study", "collections": []} and whole["count"] == len(STUDY) + 2, whole
case("driver.blender.semantic.rename", lambda: {"ref": ref("collections", "Study"), "name": "Attic 2"},
     lambda a: store.rename(a["ref"], a["name"]), FREE)
case("driver.blender.semantic.datablock.remove", lambda: {"ref": ref("objects", "Study Table")},
     lambda a: D.objects.remove(D.objects["Study Table"]), ["Study Table"])
case("driver.blender.mesh.boolean",
     lambda: {"object_ref": ref("objects", "Trunk"), "operand_ref": ref("objects", "Study Table"), "operation": "UNION", "operand_action": "HIDE"},
     lambda a: tools.boolean(a["object_ref"], a["operand_ref"], a["operation"], operand_action="HIDE"), ["Study Table"])
case("driver.blender.object.join", lambda: {"object_ref": ref("objects", "Trunk"), "source_refs": [ref("objects", "Study Table")]},
     lambda a: tools.join(a["object_ref"], a["source_refs"]), ["Study Table"])
case("driver.blender.semantic.object.create", lambda: {"name": "Rug", "collection_ref": ref("collections", "Study")},
     lambda a: store.object_create(a["name"], None, a["collection_ref"]), ["Study"])

# Someone else's work, through something this task does hold.
case(SET, prop("materials", "Oak", "diffuse_color", [1.0, 0.0, 0.0, 1.0]), set_property, ["Study Table"])
case(SET, prop("materials", "Oak", "metallic", 0.5), set_property, ["Study Table"])
case(SET, prop("images", "Picture", "use_fake_user", True), set_property, ["Spare"])
def picture_file():
    D.images["Picture"].filepath_raw = str(workspace / "picture.png")
    D.images["Picture"].file_format = "PNG"
    D.images["Picture"].save()
    D.images["Picture"].source = "FILE"


case("driver.blender.image.pack", lambda: {"image_ref": ref("images", "Picture"), "allow_shared": True},
     lambda a: store.image_pack(**a), ["Spare"], setup=picture_file)
case("driver.blender.semantic.datablock.remove", lambda: {"ref": ref("materials", "Oak")},
     lambda a: D.materials.remove(D.materials["Oak"]), ["Study Table"])
case("driver.blender.mesh.triangulate", lambda: {"object_ref": ref("objects", "Attic Chair")},
     lambda a: D.objects["Attic Chair"].data.vertices[0].co.__setitem__(0, 9), ["Study Chair"])
case("driver.blender.vertex_group.add", lambda: {"object_ref": ref("objects", "Attic Chair"), "name": "Seat"},
     lambda a: store.vertex_group_add(a["object_ref"], a["name"]), ["Study Chair"])
# An Object shows as its own what its data holds: vertex groups, bones, mirror settings, materials.
GROUP, POSED = [("c", "vertex_groups", 0)], [("p", "pose"), ("c", "bones", 0)]
RENAME, CUSTOM = "driver.blender.semantic.rename", "driver.blender.semantic.custom.set"
rename = lambda a: store.rename(a["ref"], a["name"], allow_shared=True)
case(RENAME, lambda: {"ref": ref("objects", "Attic Chair", GROUP), "name": "Rail"}, rename, ["Study Chair"])
case(SET, prop("objects", "Attic Chair", "lock_weight", True, GROUP), set_property, ["Study Chair"])
case(SET, prop("objects", "Attic Chair", "use_mesh_mirror_x", True), set_property, ["Study Chair"])
case("driver.blender.semantic.relation.set",
     lambda: {"ref": ref("objects", "Attic Chair"), "property": "active_material", "target_ref": ref("materials", "Leather")},
     lambda a: store.relation_set(a["ref"], a["property"], a["target_ref"], allow_shared=True), ["Study Chair"])
case("driver.blender.shape_key.add", lambda: {"object_ref": ref("objects", "Attic Chair"), "name": "Open"},
     lambda a: store.shape_key_add(a["object_ref"], a["name"]), ["Study Chair"])
case(RENAME, lambda: {"ref": ref("objects", "Attic Guard", POSED), "name": "Throat"}, rename, ["Study Guard"])
case(SET, prop("objects", "Attic Guard", "use_relative_parent", True, [*POSED, ("p", "bone")]), set_property, ["Study Guard"])
case(CUSTOM, lambda: {"ref": ref("objects", "Attic Guard", [*POSED, ("p", "bone")]), "key": "note", "value": 1},
     lambda a: store.custom_set(a["ref"], a["key"], a["value"], allow_shared=True), ["Study Guard"])
case("driver.blender.armature.bone.add",
     lambda: {"object_ref": ref("objects", "Attic Guard"), "name": "Arm", "head": [0, 0, 0], "tail": [1, 0, 0]},
     lambda a: store.armature_bone_add(a["object_ref"], a["name"], a["head"], a["tail"]), ["Study Guard"])
# The pose itself, its custom properties and the name of the Object stay with the Object.
case(SET, prop("objects", "Attic Guard", "location", [0.0, 0.5, 0.0], POSED), set_property, [])
case(CUSTOM, lambda: {"ref": ref("objects", "Attic Guard", POSED), "key": "note", "value": 1},
     lambda a: store.custom_set(a["ref"], a["key"], a["value"]), [])
case(RENAME, lambda: {"ref": ref("objects", "Attic Chair"), "name": "Attic Stool"}, rename, [])
# A material goes on the Object when others share its data, which only changes to get its first slot.
paint = lambda a: assign_material(D.objects[a["object"]], D.materials[a["material"]])
case("driver.blender.material.assign", {"object": "Attic Chair", "material": "Oak"}, paint, [])
case("driver.blender.material.assign", {"object": "Attic Chair", "material": "Oak"}, paint, ["Study Chair"],
     lambda: D.meshes["Chair"].materials.clear())
case(MOVE, {"name": "Hook", "location": [5, 5, 5]}, move("Hook"), ["Study Mobile"])
case("driver.blender.object.delete", {"name": "Hook"}, lambda _: D.objects.remove(D.objects["Hook"]), ["Study Mobile"])
case(MOVE, {"name": "Post", "location": [5, 5, 5]}, move("Post"), ["Study Follower"])
case(MOVE, {"name": "Sign", "location": [5, 5, 5]}, move("Sign"), ["Study Window"])
case(MOVE, {"name": "Attic Cutter", "location": [0.5, 0, 0]}, move("Attic Cutter"), ["Study Wall"])
case("driver.blender.mesh.triangulate", lambda: {"object_ref": ref("objects", "Attic Cutter")},
     lambda a: tools.triangulate(a["object_ref"]), ["Study Wall"])
case(MOVE, {"name": "Beam", "location": [5, 5, 5]}, move("Beam"), ["Beam"])
case(MOVE, {"name": "Loose", "location": [5, 5, 5]}, move("Loose"), ["Loose"])
case("driver.blender.animation.keyframe.insert", lambda: {"ref": ref("objects", "Attic Bell"), "property": "location", "frame": 1},
     lambda _: None, ["Study Bell"])

# What only follows the place of the Stand sees when it moves, and nothing of its shape or looks.
FOLLOWERS = ["Study Eye", "Study Flag", "Study Lamp", "Study Shade", "Study Twin"]
custom = lambda a: store.custom_set(a["ref"], a["key"], a["value"], allow_shared=True)
corner = [("c", "vertices", 2)]
case(MOVE, {"name": "Stand", "location": [5, 5, 5]}, move("Stand"), FOLLOWERS)
case(SET, prop("objects", "Stand", "location", [1.0, 2.0, 3.0]), set_property, FOLLOWERS)
case("driver.blender.animation.keyframe.insert", lambda: {"ref": ref("objects", "Stand"), "property": "location", "frame": 1},
     lambda a: store.keyframe_insert(a["ref"], a["property"], a["frame"]), FOLLOWERS)
case("driver.blender.mesh.triangulate", lambda: {"object_ref": ref("objects", "Stand")}, lambda a: tools.triangulate(a["object_ref"]), [])
case("driver.blender.mesh.uv_layer.add", lambda: {"mesh_ref": ref("meshes", "Stand"), "name": "Paint"},
     lambda _: D.meshes["Stand"].uv_layers.new(name="Paint"), [])
case("driver.blender.modifier.add", lambda: {"object_ref": ref("objects", "Stand"), "name": "Row", "type": "ARRAY"},
     lambda a: store.modifier_add(a["object_ref"], a["name"], a["type"]), [])
case("driver.blender.vertex_group.add", lambda: {"object_ref": ref("objects", "Stand"), "name": "Foot"},
     lambda a: store.vertex_group_add(a["object_ref"], a["name"]), [])
case("driver.blender.shape_key.add", lambda: {"object_ref": ref("objects", "Stand"), "name": "Tall"},
     lambda a: store.shape_key_add(a["object_ref"], a["name"]), [])
case("driver.blender.material.assign", {"object": "Stand", "material": "Leather"}, paint, [])
case(SET, prop("objects", "Stand", "thickness", 3.0, [("c", "modifiers", 0)]), set_property, [])
case(SET, prop("objects", "Stand", "hide_render", True), set_property, [])
case(SET, prop("meshes", "Stand", "co", [9.0, 9.0, 9.0], corner), set_property, [])
case(CUSTOM, lambda: {"ref": ref("objects", "Stand"), "key": "supplier", "value": "Casa"}, custom, [])
case(RENAME, lambda: {"ref": ref("objects", "Stand"), "name": "Attic Stand"}, rename, [])
# The others use a corner, the surface, the path or a setting.
case(SET, prop("meshes", "Post A", "co", [9.0, 9.0, 9.0], corner), set_property, ["Study Corner"])
for number in range(4):
    case(SET, prop("meshes", "Post B", "co", [number * 1.0, 0.0, 2.0], [("c", "vertices", number)]), set_property, ["Study Leaf"])
case(SET, prop("curves", "Post C", "co", [0.0, 7.0, 0.0, 1.0], [("c", "splines", 0), ("c", "points", 0)]), set_property, ["Study Cart"])
case(SET, prop("curves", "Post C", "use_path", False), set_property, ["Study Cart"])
case(CUSTOM, lambda: {"ref": ref("objects", "Post D"), "key": "level", "value": 4.0}, custom, ["Study Gauge"])
case(CUSTOM, lambda: {"ref": ref("objects", "Lift"), "key": "floor", "value": 4.0}, custom, ["Study Rope"])


# Somebody else's thing can follow the Stand in two ways, or show the whole of it.
def lean():
    D.objects["Study Flag"].modifiers.new("Wrap", "SHRINKWRAP").target = D.objects["Stand"]


def show():
    D.collections["Attic Sign"].objects.link(D.objects["Stand"])


case(SET, prop("meshes", "Stand", "co", [9.0, 9.0, 9.0], corner), set_property, ["Study Flag"], lean)
case(SET, prop("meshes", "Stand", "co", [9.0, 9.0, 9.0], corner), set_property, ["Study Window"], show)

# Whole models and whole movements. A skeleton goes into the collection with the name given.
BUILD, BIND = "driver.blender.armature.build", "driver.blender.armature.bind"
WEIGHTS, KEYS = "driver.blender.vertex_group.weights.write", "driver.blender.shape_key.write"
ATTRIBUTE, MATERIALS = "driver.blender.mesh.attribute.write", "driver.blender.mesh.materials.set"
WRITE = "driver.blender.animation.write"
BONES = [{"name": "Hip", "head": [0, 0, 0], "tail": [0, 0, 1]}]


def finish(method):
    def run(a):
        result = method(**a)
        for _step in result if isinstance(result, types.GeneratorType) else ():
            pass
    return run


build_rig, bind_rig, play = finish(moves.armature_build), finish(moves.armature_bind), finish(moves.write)
case(BUILD, {"name": "Rig", "bones": BONES}, build_rig, [])
case(BUILD, {"name": "Rig", "bones": BONES, "collection": "Attic"}, build_rig, [])
case(BUILD, {"name": "Rig", "bones": BONES, "collection": "Attic Props"}, build_rig, [])
case(BUILD, {"name": "Rig", "bones": BONES, "collection": "Study"}, build_rig, ["Study"])
case(BUILD, {"name": "Rig", "bones": BONES, "collection": "Attic Sign"}, build_rig, ["Study Window"])

# What they write in a mesh, a lens or a light reaches whoever shares it.
for name, others in (("Trunk", []), ("Attic Chair", ["Study Chair"]), ("Study Table", ["Study Table"])):
    data = D.objects[name].data.name
    case(WEIGHTS, lambda: {"object_ref": ref("objects", name), "groups": ["Back"], "values": [[0.5]] * 4, "allow_shared": True},
         finish(bulk.weights_write), others)
    case(KEYS, lambda: {"object_ref": ref("objects", name), "names": ["Open"], "values": [[0, 0, 1]] * 4, "allow_shared": True},
         finish(bulk.shape_keys_write), others)
    case(ATTRIBUTE, lambda: {"mesh_ref": ref("meshes", data), "name": "position", "values": [[0, 0, at] for at in range(4)], "allow_shared": True},
         finish(bulk.attribute_write), others)
    case(MATERIALS, lambda: {"mesh_ref": ref("meshes", data), "material_refs": [ref("materials", "Leather"), ref("materials", "Tin")], "allow_shared": True},
         finish(bulk.materials_set), others)
    case(BIND, lambda: {"armature_ref": ref("objects", "Attic Guard"), "mesh_refs": [ref("objects", name)], "allow_shared": True}, bind_rig, others)
case(ATTRIBUTE, lambda: {"mesh_ref": ref("objects", "Attic Chair", [("p", "data")]), "name": "wear", "data_type": "FLOAT", "domain": "POINT",
                         "values": [1, 2, 3, 4], "allow_shared": True}, finish(bulk.attribute_write), ["Study Chair"])


def share_light():
    D.objects["Study Lamp"].data = D.lights["Attic Lamp"]


SHINE = {"action": "Shine", "channels": [{"data": True, "property": "energy"}], "frames": [1], "values": [[500]], "allow_shared": True}
ALONG = {"action": "Along", "channels": [{"property": "location"}], "frames": [1], "values": [[1, 2, 3]]}
case(WRITE, lambda: {"object_ref": ref("objects", "Attic Lamp"), **SHINE}, play, [])
case(WRITE, lambda: {"object_ref": ref("objects", "Attic Lamp"), **SHINE}, play, ["Study Lamp"], share_light)
case(WRITE, lambda: {"object_ref": ref("objects", "Trunk"), **ALONG}, play, [])
case(WRITE, lambda: {"object_ref": ref("objects", "Study Table"), **ALONG}, play, ["Study Table"])
case(WRITE, lambda: {"object_ref": ref("objects", "Hook"), **ALONG}, play, ["Study Mobile"])
case("driver.blender.animation.bake", lambda: {"object_ref": ref("objects", "Study Table"), "action": "Kept", "frame_start": 1, "frame_end": 2},
     finish(moves.bake), ["Study Table"])
case("driver.blender.animation.retarget",
     lambda: {"source_ref": ref("objects", "Study Guard"), "target_ref": ref("objects", "Attic Guard"), "bones": [{"source": "Neck", "target": "Neck"}],
              "action": "Same", "frame_start": 1, "frame_end": 2}, finish(moves.retarget), [])
case("driver.blender.mesh.array.read", lambda: {"object_ref": ref("objects", "Study Table"), "kind": "ATTRIBUTE", "names": ["position"], "path": "table.npy"},
     finish(bulk.read), [])
for command in ("model.import", "render.animation", "render.video"):
    case(f"driver.blender.{command}", {}, lambda _: None, [])

# Collections: what goes in or out counts, and so does whoever shows the collection.
LINK, UNLINK = "driver.blender.semantic.relation.link", "driver.blender.semantic.relation.unlink"
case(LINK, lambda: {"ref": ref("collections", "Attic"), "property": "objects", "target_ref": ref("objects", "Study Table")},
     lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), ["Study Table"])
case(LINK, lambda: {"ref": ref("collections", "Study"), "property": "objects", "target_ref": ref("objects", "Trunk")},
     lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), ["Study"])
case(LINK, lambda: {"ref": ref("collections", "Attic"), "property": "children", "target_ref": ref("collections", "Study")},
     lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), FREE)
case(LINK, lambda: {"ref": ref("collections", "Attic Sign"), "property": "objects", "target_ref": ref("objects", "Trunk")},
     lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), ["Study Window"])
case(UNLINK, lambda: {"ref": ref("collections", "Attic"), "property": "objects", "target_ref": ref("objects", "Attic Floor")},
     lambda a: store.relation_unlink(a["ref"], a["property"], a["target_ref"]), [])
case("driver.blender.collection.link", {"object": "Study Table", "collection": "Attic"},
     lambda _: D.collections["Attic"].objects.link(D.objects["Study Table"]), ["Study Table"])
case("driver.blender.collection.link", {"object": "Trunk", "collection": "Attic"},
     lambda _: D.collections["Attic"].objects.link(D.objects["Trunk"]), [])



def new_corner():
    corner = D.collections.new("Reading Corner")
    corner.objects.link(D.objects["Trunk"])


def placed_corner(*others):
    new_corner()
    corner = D.collections["Reading Corner"]
    bpy.context.scene.collection.children.link(corner)
    D.collections["Attic"].children.link(corner)
    for name in others:
        corner.objects.link(D.objects[name])


def into_scene(name):
    return lambda: {"ref": ref("scenes", "Scene", [("p", "collection")]), "property": "children", "target_ref": ref("collections", name)}


case(LINK, into_scene("Reading Corner"), lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), [], new_corner)
case(LINK, into_scene("Attic Props"), lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), ["Scene"])
case(UNLINK, into_scene("Reading Corner"), lambda a: store.relation_unlink(a["ref"], a["property"], a["target_ref"]), [], placed_corner)
case(UNLINK, into_scene("Reading Corner"), lambda a: store.relation_unlink(a["ref"], a["property"], a["target_ref"]),
     ["Study Chair"], lambda: placed_corner("Study Chair"))
taken = case(UNLINK, into_scene("Study"), lambda a: store.relation_unlink(a["ref"], a["property"], a["target_ref"]), FREE)
assert {item["name"] for item in taken["outside"][:2]} == {"Scene", "Study"} and taken["count"] == len(STUDY) + 3, taken

# The file itself belongs to nobody's part.
case("driver.blender.render.settings", {"width": 64}, lambda _: setattr(bpy.context.scene.render, "resolution_x", 64), ["Scene"])
case(SET, prop("scenes", "Scene", "frame_end", 10), set_property, ["Scene"])
case(SET, prop("worlds", "Sky", "color", [1.0, 0.0, 0.0]), set_property, ["Scene"])
case("driver.blender.scene.marker.add", lambda: {"scene_ref": ref("scenes", "Scene"), "name": "Cut", "frame": 3},
     lambda a: store.timeline_marker_add(a["scene_ref"], a["name"], a["frame"]), ["Scene"])
case(SET, prop("materials", "Spare", "diffuse_color", [0.0, 0.0, 1.0, 1.0]), set_property, ["Spare"])


# What the task makes is its own until the file is opened again, wherever it is.
def make_ladder():
    data = mesh("Ladder", D.materials.new("Pine"))
    new_object("Ladder", data, bpy.context.scene.collection)


case(MOVE, {"name": "Ladder", "location": [5, 5, 5]}, move("Ladder"), [], make_ladder)
case(SET, prop("materials", "Pine", "metallic", 0.5), set_property, [], make_ladder)


def lend():
    make_ladder()
    D.meshes["Study Table"].materials[0] = D.materials["Pine"]
    D.objects["Study Lamp"].parent = D.objects["Ladder"]


case(SET, prop("materials", "Pine", "metallic", 0.5), set_property, ["Study Table"], lend)
case(MOVE, {"name": "Ladder", "location": [5, 5, 5]}, move("Ladder"), ["Study Lamp"], lend)
reopen()
make_ladder()
bpy.ops.wm.save_as_mainfile(filepath=str(workspace / "saved.blend"))
bpy.ops.wm.open_mainfile(filepath=str(workspace / "saved.blend"))
store.changed()
part.document_opened()
assert part.outside(MOVE, {"name": "Ladder"}, ["Attic"])["count"] == 1


# A collection below the given one that someone else also holds is shared.
def share_props():
    D.collections["Study"].children.link(D.collections["Attic Props"])


case(MOVE, {"name": "Trunk", "location": [5, 5, 5]}, move("Trunk"), ["Trunk"], share_props)

# Several parts at once, a part the file does not have, and requests that are not understood.
reopen()
assert part.outside(MOVE, {"name": "Study Table"}, ["Attic", "Study"])["count"] == 0
assert part.outside(MOVE, {"name": "Beam"}, ["Attic", "Study"])["count"] == 0
nowhere = part.outside(MOVE, {"name": "Trunk"}, ["Cellar"])
assert nowhere == {"known": True, "outside": [{"type": "Object", "name": "Trunk", "collections": ["Attic Props"]}], "count": 1}, nowhere
for command in ("driver.blender.effect.apply", "driver.blender.composition.apply", "driver.blender.new.command"):
    assert part.outside(command, {"path": "house.blend"}, ["Attic"]) == {"known": False, "outside": [], "count": 0}


def refused(code, command, args, collections):
    try:
        part.outside(command, args, collections)
    except semantic.SemanticError as error:
        assert error.code == code, (error.code, code)
        return
    raise AssertionError(f"expected {code}")


refused("NotFound", MOVE, {"name": "Nobody"}, ["Attic"])
refused("NotFound", BUILD, {"name": "Rig", "bones": BONES, "collection": "Cellar"}, ["Attic"])
stale = ref("objects", "Trunk")
store.changed()
refused("StaleReference", SET, {"ref": stale, "property": "location", "value": [0, 0, 0]}, ["Attic"])
for collections in ([], "Attic", [""], [3], ["Attic"] * 65):
    refused("InvalidArgument", MOVE, {"name": "Trunk"}, collections)

# Which scenes a change can alter: the ones that show it, directly, by what follows it, or behind.
ATTIC, EVERY = ["Attic View", "Backdrop", "Scene"], ["Attic View", "Backdrop", "Scene", "Study View"]
case(MOVE, {"name": "Attic Floor", "location": [5, 5, 5]}, move("Attic Floor"), [], scenes=ATTIC)
case(SET, prop("lights", "Attic Lamp", "energy", 5.0), set_property, [], scenes=ATTIC)
case(MOVE, {"name": "Hook", "location": [5, 5, 5]}, move("Hook"), ["Study Mobile"], scenes=EVERY)
case(MOVE, {"name": "Study Vase", "location": [5, 5, 5]}, move("Study Vase"), ["Study Vase"], scenes=["Scene", "Study View", "Vase View"])
case(SET, prop("scenes", "Vase View", "frame_end", 10), set_property, ["Vase View"], scenes=["Vase View"])
case(NEW, CUBE, add_cube, [], activate(None), scenes=["Scene"])
case("driver.blender.material.create", {}, lambda _: D.materials.new("Unused"), [], scenes=[])
case(LINK, lambda: {"ref": ref("scenes", "Vase View", [("p", "collection")]), "property": "children", "target_ref": ref("collections", "Attic Props")},
     lambda a: store.relation_link(a["ref"], a["property"], a["target_ref"]), ["Vase View"], scenes=[*ATTIC, "Vase View"])

# Changes add up. One that nobody asked about, or that is not understood, can alter any scene. One
# that was asked about and did not run alters none.
FLOOR, VASE = ({"name": name, "location": [5, 5, 5]} for name in ("Attic Floor", "Study Vase"))


def ran(command, values, asked=None):
    if asked is not None:
        part.outside(command, asked, ["Attic"])
    with part.running(command, values):
        store.changed()
    return part.altered_scenes()


reopen()
assert part.altered_scenes() == []
part.outside(MOVE, VASE, ["Attic"])
assert part.altered_scenes() == []
assert ran(MOVE, FLOOR, FLOOR) == ATTIC
assert ran(MOVE, VASE, VASE) == [*EVERY, "Vase View"]
assert ran(MOVE, FLOOR) is None
assert ran(MOVE, FLOOR, FLOOR) is None
reopen()
assert ran(MOVE, VASE, FLOOR) is None
reopen()
assert ran("driver.blender.composition.apply", {"path": "house.blend"}, {"path": "house.blend"}) is None
reopen()
assert ran("driver.blender.file.open", {"path": "house.blend"}) == []

# A long answer stays bounded and says how much there is.
reopen()
for index in range(40):
    new_object(f"Crowd {index:02}", D.meshes["Study Table"], D.collections["Study"])
part.document_opened()
many = part.outside(SET, {"ref": ref("materials", "Oak"), "property": "metallic", "value": 0.1}, ["Attic"])
assert len(many["outside"]) == 8 and many["count"] == 41, many

print("parts oracle passed on Blender", bpy.app.version_string)
