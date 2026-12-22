"""Real-Blender oracle for the shared data guard and driver.blender.semantic.datablock.copy.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/shared_data_oracle.py
(or with any Python that can `import bpy`).

Scene setup uses bpy directly because it is oracle setup, not driver behaviour. Every write and every
ref goes through the SemanticStore methods the bridge dispatches to, the way an agent would reach
them: refs come from semantic.relations, never from private helpers.
"""
import importlib.util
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

workspace = Path(tempfile.mkdtemp(prefix="semwright-shared-")).resolve(strict=True)
store = semantic.SemanticStore(bpy, workspace)
CHAIRS = ("Chair.001", "Chair.002", "Chair.003")
RED = [1.0, 0.0, 0.0, 1.0]


def expect_error(code, fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except semantic.SemanticError as error:
        assert error.code == code, (error.code, code, str(error))
        return error
    raise AssertionError(f"expected SemanticError {code}")


def reset():
    for collection in (bpy.data.objects, bpy.data.meshes, bpy.data.materials, bpy.data.node_groups, bpy.data.images):
        for item in list(collection):
            collection.remove(item, do_unlink=True)
    store.changed()


def build(shared_mesh=True):
    """Three chairs using material Wood; one shared Mesh or one Mesh per chair."""
    reset()
    wood = bpy.data.materials.new("Wood")
    wood.use_nodes = True
    shared = bpy.data.meshes.new("ChairMesh") if shared_mesh else None
    if shared is not None:
        shared.materials.append(wood)
    for name in CHAIRS:
        mesh = shared
        if mesh is None:
            mesh = bpy.data.meshes.new(name + "Mesh")
            mesh.materials.append(wood)
        obj = bpy.data.objects.new(name, mesh)
        bpy.context.scene.collection.objects.link(obj)
    store.changed()


def ref(root, name):
    return store._ref(root, name)


def child(reference, relation, name=None):
    """The ref of a related item found through semantic.relations, by name or the only/first one."""
    listing = store.relations(reference, relation, limit=200)
    for item in listing["items"]:
        if name is None or item["name"] == name:
            return item["ref"]
    raise AssertionError(f"{relation} has no item {name!r}: {[item['name'] for item in listing['items']]}")


def base_color_ref(material_name):
    tree = child(ref("materials", material_name), "node_tree")
    node = child(tree, "nodes", "Principled BSDF")
    return child(node, "inputs", "Base Color")


def base_color(obj_name):
    material = bpy.data.objects[obj_name].material_slots[0].material
    return [round(value, 4) for value in material.node_tree.nodes["Principled BSDF"].inputs["Base Color"].default_value]


def entries():
    return {(entry["root"], entry["name"]): entry for entry in store.state()["ids"]}


def test_shared_material_refused_with_names():
    build()
    before = [base_color(name) for name in CHAIRS]
    error = expect_error("Conflict", store.property_set, base_color_ref("Wood"), "default_value", RED)
    message = str(error)
    assert message.startswith("Material 'Wood' is shared by 3 objects (Chair.001, Chair.002, Chair.003)."), message
    assert "driver.blender.semantic.datablock.copy" in message and "allow_shared: true" in message, message
    assert error.shared == {
        "rna_type": "Material", "name": "Wood", "objects": list(CHAIRS), "count": 3,
        "complete": True, "hint": "copy",
    }, error.shared
    assert [base_color(name) for name in CHAIRS] == before
    # The same guard covers resets, relations and node edits inside the shared material.
    expect_error("Conflict", store.property_reset, base_color_ref("Wood"), "default_value")
    tree = child(ref("materials", "Wood"), "node_tree")
    expect_error("Conflict", store.node_add, tree, "ShaderNodeRGB", "Tint")
    expect_error("Conflict", store.node_remove, child(tree, "nodes", "Principled BSDF"))
    link = child(tree, "links")
    expect_error("Conflict", store.node_unlink, link)
    principled = child(tree, "nodes", "Principled BSDF")
    output = child(tree, "nodes", "Material Output")
    expect_error("Conflict", store.node_link, tree, child(principled, "outputs", "BSDF"), child(output, "inputs", "Volume"))
    # Root-level writes on the Material itself are guarded too.
    expect_error("Conflict", store.property_set, ref("materials", "Wood"), "roughness", 0.9)
    expect_error("InvalidArgument", store.property_set, ref("materials", "Wood"), "roughness", 0.9, allow_shared="yes")
    print("shared material refused: ok")


def test_allow_shared_changes_all():
    build()
    result = store.property_set(base_color_ref("Wood"), "default_value", RED, allow_shared=True)
    assert [round(value, 4) for value in result["value"]] == RED
    assert all(base_color(name) == RED for name in CHAIRS)
    print("allow_shared changes all: ok")


def test_copy_and_object_slot_changes_one_object():
    build()
    before = entries()
    copy = store.datablock_copy(ref("materials", "Wood"), "Wood.Chair002")
    assert copy["root"] == "materials" and copy["name"] == "Wood.Chair002" and copy["rna_type"] == "Material", copy
    assert copy["changed"] is True and copy["generation"] == store.generation
    assert bpy.data.materials["Wood.Chair002"].users == 0
    # A fresh copy has no users, so editing it is not guarded.
    store.property_set(base_color_ref("Wood.Chair002"), "default_value", RED)
    # Writing a DATA-linked slot would change the shared Mesh: refused with a slot-specific hint.
    slot = child(ref("objects", "Chair.002"), "material_slots")
    error = expect_error("Conflict", store.relation_set, slot, "material", ref("materials", "Wood.Chair002"))
    assert error.shared["hint"] == "slot_link" and error.shared["rna_type"] == "Mesh", error.shared
    assert "link to 'OBJECT'" in str(error), str(error)
    # The slot link is Object state, so it is never guarded.
    store.property_set(slot, "link", "OBJECT")
    slot = child(ref("objects", "Chair.002"), "material_slots")
    store.relation_set(slot, "material", ref("materials", "Wood.Chair002"))
    assert base_color("Chair.002") == RED
    assert base_color("Chair.001") == base_color("Chair.003") == [0.8, 0.8, 0.8, 1.0]
    assert [m.name for m in bpy.data.meshes["ChairMesh"].materials] == ["Wood"]
    after = entries()
    changed = {key for key in before.keys() | after.keys() if before.get(key) != after.get(key)}
    assert changed == {("materials", "Wood.Chair002"), ("objects", "Chair.002")}, sorted(changed)
    # The copy is now used by one object only; editing it stays allowed.
    store.property_set(base_color_ref("Wood.Chair002"), "default_value", [0.9, 0.1, 0.1, 1.0])
    print("copy plus object slot changes one object: ok")


def test_single_user_gives_one_user_its_own_copy():
    # A material slot of a shared Mesh: the slot keeps the copy, the Mesh is untouched.
    build()
    before = entries()
    slot = child(ref("objects", "Chair.002"), "material_slots")
    made = store.relation_single_user(slot, "material", "Wood.Chair002")
    assert (made["root"], made["name"], made["rna_type"], made["copied"]) == ("materials", "Wood.Chair002", "Material", True), made
    assert store._resolve(made["ref"])[3] == bpy.data.objects["Chair.002"].material_slots[0].material
    store.property_set(base_color_ref("Wood.Chair002"), "default_value", RED)
    assert base_color("Chair.002") == RED
    assert base_color("Chair.001") == base_color("Chair.003") == [0.8, 0.8, 0.8, 1.0]
    after = entries()
    changed = {key for key in before.keys() | after.keys() if before.get(key) != after.get(key)}
    assert changed == {("materials", "Wood.Chair002"), ("objects", "Chair.002")}, sorted(changed)

    # Object data, which relation.set cannot reassign.
    build()
    made = store.relation_single_user(ref("objects", "Chair.001"), "data", "ChairMesh.One")
    assert made["root"] == "meshes" and bpy.data.objects["Chair.001"].data.name == "ChairMesh.One"
    assert {bpy.data.objects[name].data.name for name in CHAIRS[1:]} == {"ChairMesh"}
    store.property_set(ref("meshes", "ChairMesh.One"), "use_auto_texspace", False)
    # Asking again changes nothing: it already has a single user.
    again = store.relation_single_user(ref("objects", "Chair.001"), "data", "ChairMesh.Two")
    assert again["copied"] is False and again["name"] == "ChairMesh.One", again
    assert bpy.data.meshes.get("ChairMesh.Two") is None
    expect_error("Conflict", store.relation_single_user, ref("objects", "Chair.002"), "data", "ChairMesh.One")
    assert bpy.data.objects["Chair.002"].data.name == "ChairMesh"

    # A node group inside each chair's own material, and an action shared by two Objects.
    build(shared_mesh=False)
    group = bpy.data.node_groups.new("Weathering", "ShaderNodeTree")
    for name in CHAIRS[:2]:
        own = bpy.data.materials["Wood"].copy()
        own.name = "Wood." + name
        node = own.node_tree.nodes.new("ShaderNodeGroup")
        node.name, node.node_tree = "Dirt", group
        bpy.data.objects[name].data.materials[0] = own
    for name in CHAIRS[:2]:
        obj = bpy.data.objects[name]
        if name == CHAIRS[0]:
            obj.keyframe_insert("location", frame=1)
            obj.animation_data.action.name = "Slide"
        else:
            obj.animation_data_create().action = bpy.data.actions["Slide"]
            if hasattr(obj.animation_data, "action_slot"):
                obj.animation_data.action_slot = bpy.data.actions["Slide"].slots[0]
    store.changed()
    tree = child(ref("materials", "Wood.Chair.001"), "node_tree")
    store.relation_single_user(child(tree, "nodes", "Dirt"), "node_tree", "Weathering.One")
    assert bpy.data.materials["Wood.Chair.001"].node_tree.nodes["Dirt"].node_tree.name == "Weathering.One"
    assert bpy.data.materials["Wood.Chair.002"].node_tree.nodes["Dirt"].node_tree.name == "Weathering"
    store.relation_single_user(child(ref("objects", "Chair.002"), "animation_data"), "action", "Slide.Two")
    first, second = (bpy.data.objects[name].animation_data for name in CHAIRS[:2])
    assert (first.action.name, second.action.name) == ("Slide", "Slide.Two")
    if hasattr(second, "action_slot"):
        assert second.action_slot is not None and second.action_slot.identifier == first.action_slot.identifier

    # A pointer inside data that several Objects share changes all of them, so it is refused.
    build()
    group = bpy.data.node_groups.new("Weathering", "ShaderNodeTree")
    wood = bpy.data.materials["Wood"]
    for owner in (wood, bpy.data.materials.new("Other")):
        owner.use_nodes = True
        node = owner.node_tree.nodes.new("ShaderNodeGroup")
        node.name, node.node_tree = "Dirt", group
    store.changed()
    dirt = child(child(ref("materials", "Wood"), "node_tree"), "nodes", "Dirt")
    error = expect_error("Conflict", store.relation_single_user, dirt, "node_tree", "Weathering.Wood")
    assert error.shared["name"] == "Wood" and bpy.data.node_groups.get("Weathering.Wood") is None, error.shared
    store.relation_single_user(dirt, "node_tree", "Weathering.Wood", allow_shared=True)
    assert wood.node_tree.nodes["Dirt"].node_tree.name == "Weathering.Wood"
    # Only pointers to datablocks that can be copied.
    expect_error("Unsupported", store.relation_single_user, ref("objects", "Chair.001"), "animation_data", "X")
    expect_error("NotFound", store.relation_single_user, ref("objects", "Chair.001"), "missing", "X")
    for action in list(bpy.data.actions):
        bpy.data.actions.remove(action)
    print("single user copies: ok")


def test_copy_validation():
    build()
    expect_error("Conflict", store.datablock_copy, ref("materials", "Wood"), "Wood")
    expect_error("InvalidArgument", store.datablock_copy, ref("materials", "Wood"), " ")
    expect_error("InvalidArgument", store.datablock_copy, child(ref("materials", "Wood"), "node_tree"), "Tree")
    expect_error("Unsupported", store.datablock_copy, ref("objects", "Chair.001"), "Chair.Copy")
    mesh_copy = store.datablock_copy(ref("meshes", "ChairMesh"), "ChairMesh.Copy")
    assert mesh_copy["rna_type"] == "Mesh"
    assert len(bpy.data.meshes["ChairMesh.Copy"].vertices) == len(bpy.data.meshes["ChairMesh"].vertices)
    class GrainSettings(bpy.types.PropertyGroup):
        density: bpy.props.FloatProperty(default=1.0)

    bpy.utils.register_class(GrainSettings)
    bpy.types.Material.grain_addon = bpy.props.PointerProperty(type=GrainSettings)
    bpy.data.materials["Wood"].grain_addon.density = 3.0
    expect_error("PolicyDenied", store.datablock_copy, ref("materials", "Wood"), "Wood.Addon")
    assert bpy.data.materials.get("Wood.Addon") is None
    del bpy.types.Material.grain_addon
    bpy.utils.unregister_class(GrainSettings)
    print("datablock copy validation: ok")


def test_shared_mesh_refused():
    build()
    mesh_ref = ref("meshes", "ChairMesh")
    error = expect_error("Conflict", store.property_set, mesh_ref, "use_auto_texspace", False)
    assert error.shared["rna_type"] == "Mesh" and error.shared["hint"] == "object_data", error.shared
    assert str(error).startswith("Mesh 'ChairMesh' is shared by 3 objects (Chair.001, Chair.002, Chair.003)."), str(error)
    # Reaching the Mesh through an Object's data pointer is the same write.
    data_ref = child(ref("objects", "Chair.001"), "data")
    expect_error("Conflict", store.property_set, data_ref, "use_auto_texspace", False)
    # Object values are the Object's own state and are never guarded.
    store.property_set(ref("objects", "Chair.001"), "location", [1.0, 2.0, 3.0])
    assert tuple(bpy.data.objects["Chair.001"].location) == (1.0, 2.0, 3.0)
    assert tuple(bpy.data.objects["Chair.002"].location) == (0.0, 0.0, 0.0)
    print("shared mesh refused: ok")


def test_single_user_material_allowed():
    build(shared_mesh=False)
    bpy.data.materials.new("Solo").use_nodes = True
    bpy.data.meshes["Chair.001Mesh"].materials[0] = bpy.data.materials["Solo"]
    store.changed()
    store.property_set(base_color_ref("Solo"), "default_value", RED)
    assert base_color("Chair.001") == RED
    # Wood is still used by the other two chairs through their own meshes: transitive users count.
    error = expect_error("Conflict", store.property_set, base_color_ref("Wood"), "default_value", RED)
    assert error.shared["objects"] == ["Chair.002", "Chair.003"] and error.shared["count"] == 2, error.shared
    # A fake user is not an Object: a material kept alive by it and used once stays writable.
    bpy.data.materials["Solo"].use_fake_user = True
    store.changed()
    store.property_set(base_color_ref("Solo"), "default_value", [0.0, 1.0, 0.0, 1.0])
    print("single-user material allowed: ok")


def test_shared_node_group_counts_objects():
    build(shared_mesh=False)
    group = bpy.data.node_groups.new("Grain", "ShaderNodeTree")
    group.nodes.new("NodeGroupOutput")
    for name in ("Chair.001Mesh", "Chair.002Mesh"):
        material = bpy.data.materials.new(name + "Mat")
        material.use_nodes = True
        material.node_tree.nodes.new("ShaderNodeGroup").node_tree = group
        bpy.data.meshes[name].materials[0] = material
    store.changed()
    error = expect_error("Conflict", store.node_add, ref("node_groups", "Grain"), "NodeReroute")
    assert error.shared["objects"] == ["Chair.001", "Chair.002"], error.shared
    assert error.shared["rna_type"] == "ShaderNodeTree" and error.shared["hint"] == "copy", error.shared
    store.node_add(ref("node_groups", "Grain"), "NodeReroute", allow_shared=True)
    print("shared node group counts objects: ok")


def test_message_truncates_names():
    reset()
    wood = bpy.data.materials.new("Wood")
    names = [f"Stool.{index:03d}" for index in range(12)]
    for name in names:
        obj = bpy.data.objects.new(name, bpy.data.meshes.new(name))
        obj.data.materials.append(wood)
    store.changed()
    error = expect_error("Conflict", store.property_set, ref("materials", "Wood"), "roughness", 0.1)
    assert error.shared["count"] == 12 and error.shared["objects"] == names[:8], error.shared
    assert "Stool.007, ...)" in str(error), str(error)
    print("message names at most eight objects: ok")


test_shared_material_refused_with_names()
test_allow_shared_changes_all()
test_copy_and_object_slot_changes_one_object()
test_single_user_gives_one_user_its_own_copy()
test_copy_validation()
test_shared_mesh_refused()
test_single_user_material_allowed()
test_shared_node_group_counts_objects()
test_message_truncates_names()
print("blender shared data oracle: ok")
