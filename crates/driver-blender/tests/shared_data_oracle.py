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
sys.path.insert(0, str(SOURCE.parents[2] / "adapters" / "blender"))
from semwright_blender import validation  # noqa: E402
from semwright_blender.commands import Commands  # noqa: E402
from semwright_blender.validation import CommandError  # noqa: E402

sys.modules["semwright_blender_runtime.validation"] = validation
authoring_native = load("authoring_native")
arrays = load("arrays")
animation = load("animation")

workspace = Path(tempfile.mkdtemp(prefix="semwright-shared-")).resolve(strict=True)
store = semantic.SemanticStore(bpy, workspace)
bulk = arrays.BulkMesh(bpy, store, arrays.Numbers(store, None, None))
moves = animation.Animation(bpy, store, bulk.files)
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


def test_failed_single_user_restores_everything():
    def fail_with(wrong):
        """Make the store hand `wrong` to the assignment instead of the copy it just made."""
        copy, root = store.datablock_copy, store._root

        def copy_then_break(reference, name):
            made = copy(reference, name)
            real = root(made["root"])
            store._root = lambda _root: types.SimpleNamespace(
                get=lambda _name: wrong, remove=lambda _item: real.remove(real[made["name"]]))
            return made

        store.datablock_copy = copy_then_break

    def heal():
        del store.datablock_copy, store._root

    # The slot already held a material of its own, hidden while the slot is linked to the Mesh.
    build()
    kept = bpy.data.materials.new("Kept")
    slot = bpy.data.objects["Chair.002"].material_slots[0]
    slot.link = "OBJECT"
    slot.material = kept
    slot.link = "DATA"
    store.changed()
    slot_ref = child(ref("objects", "Chair.002"), "material_slots")
    fail_with(bpy.data.meshes["ChairMesh"])
    expect_error("InvalidArgument", store.relation_single_user, slot_ref, "material", "Wood.Chair002")
    heal()
    slot = bpy.data.objects["Chair.002"].material_slots[0]
    assert slot.link == "DATA" and slot.material.name == "Wood", (slot.link, slot.material)
    slot.link = "OBJECT"
    assert slot.material == kept, slot.material
    assert bpy.data.materials.get("Wood.Chair002") is None

    # The action goes back together with the slot this Object was using.
    build()
    first, second = (bpy.data.objects[name] for name in CHAIRS[:2])
    first.keyframe_insert("location", frame=1)
    action = first.animation_data.action
    second.animation_data_create().action = action
    if hasattr(second.animation_data, "action_slot"):
        other = action.slots.new("OBJECT", "Other")
        second.animation_data.action_slot = other
        store.changed()
        empty = bpy.data.actions.new("Empty")
        fail_with(empty)
        expect_error("InvalidArgument", store.relation_single_user, child(ref("objects", "Chair.002"), "animation_data"), "action", "Slide.Two")
        heal()
        assert second.animation_data.action == action
        assert second.animation_data.action_slot == other, second.animation_data.action_slot
    for item in list(bpy.data.actions):
        bpy.data.actions.remove(item)
    print("failed single user restores everything: ok")


def test_linked_mesh_is_never_written():
    """A slot of a Mesh linked from another file: the Object keeps the copy, and it survives a save."""
    build(shared_mesh=False)
    library = workspace / "library.blend"
    bpy.data.libraries.write(str(library), {bpy.data.meshes["Chair.001Mesh"]})
    reset()
    with bpy.data.libraries.load(str(library), link=True) as (available, loaded):
        loaded.meshes = list(available.meshes)
    mesh = loaded.meshes[0]
    chair = bpy.data.objects.new("Chair.001", mesh)
    bpy.context.scene.collection.objects.link(chair)
    # The slot's material is local to this file here, so only the linked Mesh is in question.
    wood = bpy.data.materials.new("Oak")
    wood.use_nodes = True
    mesh.materials[0] = wood
    wood.use_fake_user = True
    bpy.data.objects.new("Table", bpy.data.meshes.new("TableMesh")).data.materials.append(wood)
    store.changed()
    assert mesh.library is not None and mesh.users == 1 and chair.material_slots[0].link == "DATA"

    # Blender refuses an ordinary assignment through this slot.
    bpy.data.materials.new("Pine")
    store.changed()
    slot = child(ref("objects", "Chair.001"), "material_slots")
    for options in ({}, {"allow_shared": True}):
        expect_error("InvalidArgument", store.relation_set, slot, "material", ref("materials", "Pine"), **options)
    assert mesh.materials[0] == wood

    made = store.relation_single_user(slot, "material", "Oak.Chair001")
    assert made["copied"] is True, made
    assert mesh.materials[0] == wood, "the linked Mesh was changed"
    assert chair.material_slots[0].link == "OBJECT" and chair.material_slots[0].material.name == "Oak.Chair001"

    saved = workspace / "saved.blend"
    bpy.ops.wm.save_as_mainfile(filepath=str(saved), copy=True)
    bpy.ops.wm.open_mainfile(filepath=str(saved), load_ui=False)
    store.changed()
    reopened = bpy.data.objects["Chair.001"]
    assert reopened.data.library is not None
    assert reopened.material_slots[0].material.name == "Oak.Chair001", reopened.material_slots[0].material
    print("linked mesh is never written: ok")


def test_material_assign_changes_one_object_only():
    """material.assign names one Object, so Objects sharing its Mesh keep their look."""
    calls = Commands(bpy, workspace)

    def assign(name):
        return calls("blender.material.assign", {"object": name, "material": "Red"})

    def looks():
        return [getattr(bpy.data.objects[name].material_slots[0].material, "name", None) for name in CHAIRS]

    build()
    bpy.data.materials.new("Red")
    assign("Chair.002")
    assert looks() == ["Wood", "Red", "Wood"], looks()
    assert [item.name for item in bpy.data.meshes["ChairMesh"].materials] == ["Wood"]
    # The slot now belongs to the Object, and a second assignment still reaches it.
    bpy.data.materials["Red"].name = "Crimson"
    bpy.data.materials.new("Red")
    assign("Chair.002")
    assert looks() == ["Wood", "Red", "Wood"], looks()

    # A shared Mesh without slots: the others get an empty slot, not the material.
    build()
    bpy.data.meshes["ChairMesh"].materials.clear()
    bpy.data.materials.new("Red")
    assign("Chair.002")
    assert looks() == [None, "Red", None], looks()

    # A Mesh used by one Object stores the material itself, as before.
    build(shared_mesh=False)
    bpy.data.materials.new("Red")
    assign("Chair.002")
    assert looks() == ["Wood", "Red", "Wood"], looks()
    assert bpy.data.objects["Chair.002"].material_slots[0].link == "DATA"

    # A Mesh linked from another file is left alone, and the Object's material survives a save.
    build(shared_mesh=False)
    library = workspace / "assign-library.blend"
    bpy.data.meshes["Chair.002Mesh"].materials.clear()
    bpy.data.libraries.write(str(library), {bpy.data.meshes["Chair.001Mesh"], bpy.data.meshes["Chair.002Mesh"]})
    reset()
    with bpy.data.libraries.load(str(library), link=True) as (_available, loaded):
        loaded.meshes = ["Chair.001Mesh", "Chair.002Mesh"]
    for name, mesh in zip(CHAIRS, loaded.meshes):
        bpy.context.scene.collection.objects.link(bpy.data.objects.new(name, mesh))
    bpy.data.materials.new("Red")
    assign("Chair.001")
    assert loaded.meshes[0].materials[0].name == "Wood"
    try:
        assign("Chair.002")
    except CommandError as error:
        assert error.code == "PolicyDenied", error.code
    else:
        raise AssertionError("a slot was added to a linked Mesh")
    assert len(loaded.meshes[1].materials) == 0
    saved = workspace / "assigned.blend"
    bpy.ops.wm.save_as_mainfile(filepath=str(saved), copy=True)
    bpy.ops.wm.open_mainfile(filepath=str(saved), load_ui=False)
    store.changed()
    assert bpy.data.objects["Chair.001"].material_slots[0].material.name == "Red"
    print("material assign changes one object only: ok")


def test_managed_objects_check_materials_held_by_the_object():
    """The managed authoring profile accepts only its own materials, whichever side of a slot holds them."""
    calls = Commands(bpy, workspace)
    runtime = authoring_native.AuthoringRuntime(bpy, calls, store)
    transform = {"translation": [0, 0, 0], "rotation": [0, 0, 0], "scale": [1, 1, 1]}

    def material(name):
        return {"kind": "material", "island": "room", "material": {
            "id": name, "base_color": RED, "opacity": 1.0, "roughness": 0.5, "metallic": 0.0,
            "emission_color": RED, "emission_strength": 0.0}}

    def entity(name, shape, materials=("wood",)):
        return {"kind": "entity", "island": "room", "meters_per_unit": 1.0, "entity": {
            "id": name, "name": name, "shape": shape, "transform": transform, "materials": list(materials), "modifiers": []}}

    def managed():
        reset()
        for root in (bpy.data.collections, bpy.data.curves):
            for item in list(root):
                root.remove(item)
        rail = {"kind": "curve", "points": [[0, 0, 0], [1, 0, 0]], "cyclic": False, "extrude": 0.0, "bevel_depth": 0.1, "bevel_resolution": 1}
        for operation in (
            {"kind": "collection", "island": "room", "name": "Room"}, material("wood"), material("paint"),
            entity("chair", {"kind": "box", "size": [1, 1, 1]}),
            entity("twin", {"kind": "mesh_instance", "source": "chair"}, ()),
            entity("table", {"kind": "box", "size": [2, 1, 1]}), entity("rail", rail),
        ):
            runtime.apply(operation)
        bpy.data.materials.new("Foreign").use_nodes = True
        runtime._closed("room")

    def hold(name, held):
        slot = runtime.entity("room", name).material_slots[0]
        slot.link = "OBJECT"
        slot.material = held

    def refused(name):
        try:
            runtime._closed("room")
        except CommandError as error:
            assert error.code == "PolicyDenied" and "material dependency" in str(error), (name, error.code, str(error))
            return
        raise AssertionError(f"a foreign material held by {name} was accepted")

    managed()
    calls("blender.material.assign", {"object": runtime.entity("room", "twin").name, "material": "Foreign"})
    assert runtime.entity("room", "twin").material_slots[0].link == "OBJECT"
    refused("twin")
    for name in ("table", "rail"):
        for held in (bpy.data.materials["Foreign"], None):
            managed()
            hold(name, bpy.data.materials["Foreign"] if held else None)
            refused(name)

    # A managed material held by the Object is a visible change, and new slots replace it.
    managed()
    before = runtime.snapshot("room")["fingerprint"]
    hold("table", runtime.material("room", "paint"))
    runtime._closed("room")
    assert runtime.snapshot("room")["fingerprint"] != before, "a material held by the Object went unnoticed"
    runtime.apply({"kind": "material_slots", "island": "room", "entity": "table", "materials": ["wood"]})
    slot = runtime.entity("room", "table").material_slots[0]
    assert (slot.link, slot.material) == ("DATA", runtime.material("room", "wood")), (slot.link, slot.material)
    assert runtime.snapshot("room")["fingerprint"] == before
    print("managed objects check materials held by the object: ok")


def build_rigs():
    """Two rigs that share one Armature, and two crates that share one Mesh with a vertex group."""
    build()
    for armature in list(bpy.data.armatures):
        bpy.data.armatures.remove(armature)
    armature = bpy.data.armatures.new("RigData")
    for name in ("Rig.001", "Rig.002"):
        bpy.context.scene.collection.objects.link(bpy.data.objects.new(name, armature))
    bpy.context.view_layer.objects.active = bpy.data.objects["Rig.001"]
    bpy.ops.object.mode_set(mode="EDIT")
    for name, z in (("Root", 0.0), ("Head", 1.0)):
        bone = armature.edit_bones.new(name)
        bone.head, bone.tail = (0.0, 0.0, z), (0.0, 0.0, z + 1.0)
    bpy.ops.object.mode_set(mode="OBJECT")
    armature.collections.new("Deform").assign(armature.bones["Root"])
    crate = bpy.data.meshes.new("CrateMesh")
    crate.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [], [(0, 1, 2, 3)])
    crate.materials.append(bpy.data.materials["Wood"])
    for name in ("Crate.001", "Crate.002"):
        bpy.context.scene.collection.objects.link(bpy.data.objects.new(name, crate))
    bpy.data.objects["Crate.001"].vertex_groups.new(name="Lid")
    bpy.context.view_layer.update()
    store.changed()


def pose_bone(name="Head"):
    return child(child(ref("objects", "Rig.001"), "pose"), "bones", name)


def dump(struct, depth=3):
    """Every scalar that a struct and its own content hold, to notice any change."""
    values = {}
    for prop in struct.bl_rna.properties:
        # Blender 5 picks how an attribute is stored, and reading it can already change that.
        if prop.identifier in {"rna_type", "id_data", "users", "storage_type"}:
            continue
        value = getattr(struct, prop.identifier)
        if prop.type == "POINTER":
            if value is not None and depth and not isinstance(value, bpy.types.ID):
                values[prop.identifier] = dump(value, depth - 1)
            else:
                values[prop.identifier] = getattr(value, "name", None)
        elif prop.type == "COLLECTION":
            values[prop.identifier] = [
                item.name if isinstance(item, bpy.types.ID) or not depth else dump(item, depth - 1) for item in value
            ] if len(value) < 64 else len(value)
        elif getattr(prop, "is_array", False):
            values[prop.identifier] = repr([list(row) if hasattr(row, "__len__") else row for row in value])
        else:
            values[prop.identifier] = repr(value)
    if hasattr(struct, "keys"):
        try:
            values["custom"] = {key: repr(struct[key]) for key in struct.keys()}
        except TypeError:
            pass
    return values


def another(prop, value):
    if prop.type == "BOOLEAN":
        return [not entry for entry in value] if prop.is_array else not value
    if prop.type in {"INT", "FLOAT"} and not (prop.is_array and prop.array_dimensions[1]):
        change = lambda entry: entry + 1 if entry + 1 <= prop.hard_max else entry - 1
        return [change(entry) for entry in value] if prop.is_array else change(value)
    if prop.type == "ENUM" and not prop.is_enum_flag:
        return next((item.identifier for item in prop.enum_items if item.identifier != value), value)
    return "Other" if prop.type == "STRING" else None


def test_writes_through_an_object_stay_guarded():
    """An Object also shows content of the data it uses; changing it there changes every user."""
    build_rigs()
    armature, crate = bpy.data.armatures["RigData"], bpy.data.meshes["CrateMesh"]
    before = dump(armature), dump(crate)
    bone = lambda: child(pose_bone(), "bone")
    lid = lambda: child(ref("objects", "Crate.001"), "vertex_groups", "Lid")
    error = expect_error("Conflict", store.property_set, bone(), "use_relative_parent", True)
    assert error.shared == {
        "rna_type": "Armature", "name": "RigData", "objects": ["Rig.001", "Rig.002"], "count": 2,
        "complete": True, "hint": "object_data",
    }, error.shared
    expect_error("Conflict", store.property_reset, bone(), "use_relative_parent")
    expect_error("Conflict", store.custom_set, bone(), "note", "x")
    expect_error("Conflict", store.custom_remove, bone(), "note")
    expect_error("Conflict", store.rename, bone(), "Skull")
    expect_error("Conflict", store.rename, pose_bone(), "Skull")
    expect_error("Conflict", store.rename, child(child(pose_bone("Root"), "bone"), "collections", "Deform"), "Control")
    expect_error("Conflict", store.rename, lid(), "Top")
    expect_error("Conflict", store.property_set, lid(), "lock_weight", True)
    for name in ("use_mesh_mirror_x", "use_mesh_mirror_y", "use_mesh_mirror_z", "use_mesh_mirror_vertex_groups"):
        error = expect_error("Conflict", store.property_set, ref("objects", "Crate.001"), name, not getattr(crate, name.replace("mesh_", "")))
        assert error.shared["name"] == "CrateMesh" and error.shared["hint"] == "object_data", error.shared
    bpy.data.materials.new("Paint")
    store.changed()
    error = expect_error("Conflict", store.relation_set, ref("objects", "Crate.001"), "active_material", ref("materials", "Paint"))
    assert error.shared["name"] == "CrateMesh" and error.shared["hint"] == "slot_link", error.shared
    assert (dump(armature), dump(crate)) == before
    expect_error("InvalidArgument", store.rename, lid(), "Top", allow_shared="yes")

    # What belongs to the Object itself is written without a refusal.
    store.property_set(pose_bone(), "location", [0.0, 0.5, 0.0])
    store.custom_set(pose_bone(), "note", "mine")
    store.custom_remove(pose_bone(), "note")
    store.custom_set(ref("objects", "Crate.001"), "note", "mine")
    store.rename(ref("objects", "Crate.001"), "Crate.One")
    store.rename(ref("objects", "Crate.One"), "Crate.001")
    store.property_set(child(ref("objects", "Crate.001"), "material_slots"), "link", "OBJECT")
    store.relation_set(ref("objects", "Crate.001"), "active_material", ref("materials", "Paint"))
    assert [slot.name for slot in bpy.data.objects["Crate.002"].material_slots] == ["Wood"]
    assert (dump(armature), dump(crate)) == before

    # Naming the shared datablock itself is a clear choice, as is allow_shared.
    store.rename(ref("materials", "Wood"), "Oak")
    store.custom_set(ref("materials", "Oak"), "supplier", "Mill")
    store.rename(child(child(ref("materials", "Oak"), "node_tree"), "nodes", "Principled BSDF"), "Surface")
    store.rename(lid(), "Top", allow_shared=True)
    assert bpy.data.objects["Crate.002"].vertex_groups[0].name == "Top"

    # With data of its own, the same Object needs no flag.
    store.relation_single_user(ref("objects", "Rig.001"), "data", "RigData.One")
    store.relation_single_user(ref("objects", "Crate.001"), "data", "CrateMesh.One")
    store.rename(pose_bone(), "Skull")
    store.property_set(child(pose_bone("Skull"), "bone"), "use_relative_parent", True)
    store.rename(child(ref("objects", "Crate.001"), "vertex_groups", "Top"), "Mine")
    assert [bone.name for bone in armature.bones] == ["Root", "Head"], [bone.name for bone in armature.bones]
    assert bpy.data.objects["Crate.002"].vertex_groups[0].name == "Top"
    print("writes through an object: ok")


def test_every_property_of_an_object_spares_shared_data():
    """Try each property an Object and its parts offer; the data that others use must not change."""
    build_rigs()
    armature, crate = bpy.data.armatures["RigData"], bpy.data.meshes["CrateMesh"]
    before = dump(armature), dump(crate)
    places = {
        "crate": lambda: ref("objects", "Crate.001"),
        "vertex group": lambda: child(ref("objects", "Crate.001"), "vertex_groups"),
        "material slot": lambda: child(ref("objects", "Crate.001"), "material_slots"),
        "rig": lambda: ref("objects", "Rig.001"),
        "pose": lambda: child(ref("objects", "Rig.001"), "pose"),
        "pose bone": lambda: pose_bone(),
        "bone": lambda: child(pose_bone(), "bone"),
        "bone color": lambda: child(child(pose_bone(), "bone"), "color"),
    }
    done = refused = 0
    for label, place in places.items():
        struct = store._resolve(place())[3]
        for prop in list(struct.bl_rna.properties):
            if prop.type in {"POINTER", "COLLECTION"} or prop.identifier in {"rna_type", "name"}:
                continue
            struct = store._resolve(place())[3]
            try:
                store.property_set(place(), prop.identifier, another(prop, getattr(struct, prop.identifier)))
                done += 1
            except semantic.SemanticError:
                refused += 1
            assert (dump(armature), dump(crate)) == before, f"{label}: {prop.identifier} changed data that others use"
    assert done > 60 and refused > 60, (done, refused)
    print(f"every property of an object ({done} written, {refused} refused): ok")


def test_geometry_structure_is_not_written_number_by_number():
    build_rigs()
    crate = bpy.data.meshes["CrateMesh"]
    mesh = lambda: ref("meshes", "CrateMesh")
    before = dump(crate)
    for relation, name, value in (
        ("polygons", "loop_start", 1), ("polygons", "loop_total", 3), ("polygons", "vertices", [0, 1, 2, 2]),
        ("loops", "vertex_index", 9), ("loops", "edge_index", 9), ("edges", "vertices", [0, 9]),
    ):
        expect_error("Unsupported", store.property_set, child(mesh(), relation), name, value, allow_shared=True)
        expect_error("Unsupported", store.property_reset, child(mesh(), relation), name, allow_shared=True)
    for attribute in (".edge_verts", ".corner_vert", ".corner_edge"):
        value = child(child(mesh(), "attributes", attribute), "data")
        wrong = [0, 9] if attribute == ".edge_verts" else 9
        expect_error("Unsupported", store.property_set, value, "value", wrong, allow_shared=True)
    assert dump(crate) == before and not crate.validate()

    curves = bpy.data.hair_curves.new("Fur")
    curves.add_curves([4, 4])
    store.changed()
    offsets = child(ref("hair_curves", "Fur"), "curve_offset_data")
    expect_error("Unsupported", store.property_set, offsets, "value", 9)
    assert [offset.value for offset in curves.curve_offset_data] == [0, 4, 8]
    # The type of each curve also decides which numbers Blender keeps for it. The others have a range.
    store.hair_curves_set_types(ref("hair_curves", "Fur"), "NURBS", [0, 1])
    value = lambda name: child(child(ref("hair_curves", "Fur"), "attributes", name), "data")
    before = [item.value for item in curves.attributes["curve_type"].data]
    for number in (0, 9, -1):
        expect_error("Unsupported", store.property_set, value("curve_type"), "value", number)
    expect_error("Unsupported", store.property_reset, value("curve_type"), "value")
    assert [item.value for item in curves.attributes["curve_type"].data] == before
    for name, kind, good, wrong in (
        ("nurbs_order", "INT8", 4, (-1, 0, 100)), ("knots_mode", "INT8", 2, (-1, 4)), ("resolution", "INT", 24, (-1, 0, 2**31 - 1)),
    ):
        if curves.attributes.get(name) is None:
            curves.attributes.new(name, kind, "CURVE")
        store.changed()
        store.property_set(value(name), "value", good)
        for number in wrong:
            expect_error("InvalidArgument", store.property_set, value(name), "value", number)
        assert curves.attributes[name].data[0].value == good
    curves.attributes.remove(curves.attributes["knots_mode"])
    curves.attributes.new("mine", "INT8", "CURVE")
    store.changed()
    mine = child(ref("hair_curves", "Fur"), "attributes", "mine")
    for name in ("curve_type", "knots_mode"):
        expect_error("Unsupported", store.rename, mine, name)
        expect_error("Unsupported", store.property_set, mine, "name", name)
    store.rename(mine, "yours")
    assert curves.attributes.get("yours") is not None and curves.attributes.get("knots_mode") is None

    # Ordinary content of the same parts is still written.
    store.property_set(child(mesh(), "polygons"), "use_smooth", True, allow_shared=True)
    store.property_set(child(mesh(), "vertices"), "co", [0.0, 0.0, 0.5], allow_shared=True)
    crate.attributes.new("wear", "INT", "POINT")
    store.changed()
    store.property_set(child(child(mesh(), "attributes", "wear"), "data"), "value", 7, allow_shared=True)
    assert crate.attributes["wear"].data[0].value == 7
    bpy.data.hair_curves.remove(curves)
    store.changed()
    print("geometry structure: ok")


def test_linked_data_is_not_changed_through_an_object():
    build_rigs()
    library = workspace / "rigs.blend"
    bpy.data.libraries.write(str(library), {bpy.data.armatures["RigData"], bpy.data.objects["Crate.001"]})
    reset()
    bpy.data.armatures.remove(bpy.data.armatures["RigData"])
    with bpy.data.libraries.load(str(library), link=True) as (available, loaded):
        loaded.armatures, loaded.meshes = ["RigData"], ["CrateMesh"]
    armature, crate = loaded.armatures[0], loaded.meshes[0]
    for name, data in (("Rig.001", armature), ("Crate.001", crate)):
        bpy.context.scene.collection.objects.link(bpy.data.objects.new(name, data))
    bpy.data.materials.new("Paint")
    bpy.context.view_layer.update()
    store.changed()
    assert armature.library is not None and crate.library is not None
    before = dump(armature), dump(crate)
    box = lambda: ref("objects", "Crate.001")
    lid = lambda: child(box(), "vertex_groups", "Lid")
    denied = lambda *call: expect_error("PolicyDenied", *call)
    denied(store.rename, pose_bone(), "Skull")
    denied(store.property_set, box(), "use_mesh_mirror_x", True)
    denied(store.rename, lid(), "Top")
    denied(store.property_set, lid(), "lock_weight", True)
    denied(store.vertex_group_add, box(), "New")
    denied(store.vertex_group_remove, lid())
    denied(store.shape_key_add, box(), "Open")
    assert (dump(armature), dump(crate)) == before
    store.property_set(pose_bone(), "location", [0.0, 0.5, 0.0])
    store.property_set(box(), "location", [1.0, 0.0, 0.0])
    store.modifier_add(box(), "Bevel", "BEVEL")
    assert (dump(armature), dump(crate)) == before
    print("linked data through an object: ok")


def run(method, *args, **kwargs):
    """A command that writes many values, to its end when it runs in steps."""
    result = method(*args, **kwargs)
    for _step in result if isinstance(result, types.GeneratorType) else ():
        pass


def build_solid_chairs():
    """Three chairs with one Mesh that has a shape, and a skeleton."""
    build()
    for armature in list(bpy.data.armatures):
        bpy.data.armatures.remove(armature)
    bpy.data.meshes["ChairMesh"].from_pydata(
        [(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0), (0, 0, 1), (1, 0, 1), (1, 1, 1), (0, 1, 1)], [],
        [(3, 2, 1, 0), (4, 5, 6, 7), (0, 1, 5, 4), (1, 2, 6, 5), (2, 3, 7, 6), (3, 0, 4, 7)])
    bpy.data.materials.new("Paint")
    store.changed()
    moves.armature_build("Frame", [{"name": "Leg", "head": [0, 0, 0], "tail": [0, 0, 1]}])


def mesh_facts(name):
    item = bpy.data.objects[name]
    mesh, keys = item.data, item.data.shape_keys
    return [
        [tuple(vertex.co) for vertex in mesh.vertices], [material.name for material in mesh.materials],
        [(entry.name, entry.data_type) for entry in mesh.attributes], [group.name for group in item.vertex_groups],
        [[(entry.group, entry.weight) for entry in vertex.groups] for vertex in mesh.vertices],
        [[tuple(point.co) for point in key.data] for key in keys.key_blocks] if keys else None,
        [modifier.type for modifier in item.modifiers], item.parent and item.parent.name,
        keys.animation_data is not None if keys else None,
    ]


def test_bulk_writes_spare_shared_meshes():
    box, mesh = lambda: ref("objects", CHAIRS[0]), lambda: ref("meshes", "ChairMesh")
    frame = lambda: ref("objects", "Frame")
    cases = {
        "materials": lambda **more: run(bulk.materials_set, mesh(), [ref("materials", "Paint")], **more),
        "materials through the Object": lambda **more: run(
            bulk.materials_set, child(box(), "data"), [ref("materials", "Paint")], **more),
        "attribute": lambda **more: run(bulk.attribute_write, mesh(), "position", values=[[at, 0, 0] for at in range(8)], **more),
        "weights": lambda **more: run(bulk.weights_write, box(), ["Seat"], values=[[0.5]] * 8, **more),
        "shape keys": lambda **more: run(bulk.shape_keys_write, box(), ["Open"], values=[[0, 0, 1]] * 8, **more),
        "automatic weights": lambda **more: run(moves.armature_bind, frame(), [box()], **more),
        "envelope weights": lambda **more: run(moves.armature_bind, frame(), [box()], "ENVELOPE", **more),
    }
    for what, write in cases.items():
        build_solid_chairs()
        before = [mesh_facts(name) for name in CHAIRS]
        error = expect_error("Conflict", write)
        assert error.shared["objects"] == list(CHAIRS) and error.shared["count"] == 3, (what, error.shared)
        assert error.shared["name"] == "ChairMesh" and error.shared["hint"] == "object_data", (what, error.shared)
        assert [mesh_facts(name) for name in CHAIRS] == before, f"{what}: a refused write changed something"
        expect_error("InvalidArgument", write, allow_shared="yes")
        write(allow_shared=True)
        after = [mesh_facts(name) for name in CHAIRS]
        assert all(old[:6] != new[:6] for old, new in zip(before, after)), f"{what}: not every chair changed"
        # A chair with a Mesh of its own needs no permission, and the others stay as they are.
        build_solid_chairs()
        others = [mesh_facts(name) for name in CHAIRS[1:]]
        own = bpy.data.objects[CHAIRS[0]].data.copy()
        bpy.data.objects[CHAIRS[0]].data, own.name = own, "OwnMesh"
        store.changed()
        mesh = lambda: ref("meshes", "OwnMesh")
        write()
        mesh = lambda: ref("meshes", "ChairMesh")
        assert [mesh_facts(name) for name in CHAIRS[1:]] == others, what
    # Following a skeleton with the weights that are there writes nothing in the mesh.
    build_solid_chairs()
    others = [mesh_facts(name) for name in CHAIRS[1:]]
    run(moves.armature_bind, frame(), [box()], "KEEP_WEIGHTS")
    assert bpy.data.objects[CHAIRS[0]].parent.name == "Frame" and [mesh_facts(name) for name in CHAIRS[1:]] == others
    print("bulk writes and shared meshes: ok")


def test_movement_of_shared_data():
    build_solid_chairs()
    for name, data in (("Shot", bpy.data.cameras.new("Lens")), ("Lamp", bpy.data.lights.new("Bulb", "POINT"))):
        for number in (1, 2):
            bpy.context.scene.collection.objects.link(bpy.data.objects.new(f"{name}.{number}", data))
    store.changed()
    run(bulk.shape_keys_write, ref("objects", CHAIRS[0]), ["Open"], values=[[0, 0, 1]] * 8, allow_shared=True)
    for name, users, channel, data in (
        ("Shot.1", ["Shot.1", "Shot.2"], {"data": True, "property": "lens"}, bpy.data.cameras["Lens"]),
        ("Shot.1", ["Shot.1", "Shot.2"], {"data": True, "property": "dof.focus_distance"}, bpy.data.cameras["Lens"]),
        ("Lamp.1", ["Lamp.1", "Lamp.2"], {"data": True, "property": "energy"}, bpy.data.lights["Bulb"]),
        (CHAIRS[0], list(CHAIRS), {"shape_key": "Open"}, bpy.data.meshes["ChairMesh"].shape_keys),
    ):
        write = lambda channels, values, **more: run(moves.write, ref("objects", name), "Move", channels, [1], values=[values], **more)
        actions = len(bpy.data.actions)
        # One channel of the data is enough, also next to one of the Object.
        error = expect_error("Conflict", write, [{"property": "location"}, channel], [0, 0, 0, 1])
        assert error.shared["objects"] == users, error.shared
        assert len(bpy.data.actions) == actions and data.animation_data is None, name
        expect_error("InvalidArgument", write, [channel], [1], allow_shared=1)
        write([{"property": "location"}], [0, 0, 0])
        assert data.animation_data is None, "the place of an Object is its own"
        bpy.data.objects[name].animation_data_clear()
        bpy.data.actions.remove(bpy.data.actions["Move"])
        store.changed()
        write([channel], [1], allow_shared=True)
        assert data.animation_data.action.name == "Move"
        data.animation_data_clear()
        bpy.data.actions.remove(bpy.data.actions["Move"])
        store.changed()
    print("movement of shared data: ok")


test_shared_material_refused_with_names()
test_allow_shared_changes_all()
test_copy_and_object_slot_changes_one_object()
test_single_user_gives_one_user_its_own_copy()
test_copy_validation()
test_shared_mesh_refused()
test_single_user_material_allowed()
test_shared_node_group_counts_objects()
test_message_truncates_names()
test_failed_single_user_restores_everything()
test_linked_mesh_is_never_written()
test_material_assign_changes_one_object_only()
test_managed_objects_check_materials_held_by_the_object()
test_writes_through_an_object_stay_guarded()
test_every_property_of_an_object_spares_shared_data()
test_geometry_structure_is_not_written_number_by_number()
test_linked_data_is_not_changed_through_an_object()
test_bulk_writes_spare_shared_meshes()
test_movement_of_shared_data()
print("blender shared data oracle: ok")
