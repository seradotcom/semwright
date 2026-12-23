"""Real-Blender oracle for the adoption scan of an existing .blend file.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/adoption_oracle.py

Scene construction uses bpy directly because it plays the part of a project made before
Semwright. The assertions only use `SemanticStore.adoption`, `SemanticStore.state` and
`SemanticStore.datablock_remove`, the surfaces the driver exposes.
"""
import importlib.util
import json
import tempfile
from pathlib import Path

import bpy

SEMANTIC = Path(__file__).resolve().parents[1] / "src" / "semantic.py"
spec = importlib.util.spec_from_file_location("semwright_blender_semantic", SEMANTIC)
semantic = importlib.util.module_from_spec(spec)
spec.loader.exec_module(semantic)

workspace = Path(tempfile.mkdtemp(prefix="semwright-adoption-")).resolve(strict=True)

# A library file that the project links from, as studios do for shared assets.
bpy.ops.wm.read_factory_settings(use_empty=True)
shared_mesh = bpy.data.meshes.new("SharedRock")
shared = bpy.data.objects.new("SharedRock", shared_mesh)
bpy.data.scenes[0].collection.objects.link(shared)
library_path = workspace / "shared_assets.blend"
bpy.ops.wm.save_as_mainfile(filepath=str(library_path))

# The existing project.
bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.data.scenes[0]
with bpy.data.libraries.load(str(library_path), link=True) as (source, target):
    target.objects = ["SharedRock"]
for linked in target.objects:
    scene.collection.objects.link(linked)

mesh = bpy.data.meshes.new("Hull")
mesh.from_pydata([(0, 0, 0), (1, 0, 0), (0, 1, 0)], [], [(0, 1, 2)])
boat = bpy.data.objects.new("Boat", mesh)
scene.collection.objects.link(boat)
boat["buoyancy"] = 0.75
boat.id_properties_ui("buoyancy").update(min=0.0, max=2.0, default=0.5)

waves = bpy.data.node_groups.new("Waves", "GeometryNodeTree")
group_in = waves.nodes.new("NodeGroupInput")
group_out = waves.nodes.new("NodeGroupOutput")
waves.interface.new_socket("Geometry", in_out="INPUT", socket_type="NodeSocketGeometry")
height = waves.interface.new_socket("Height", in_out="INPUT", socket_type="NodeSocketFloat")
height.default_value = 1.5
height.min_value = 0.0
height.max_value = 10.0
panel = waves.interface.new_panel("Shape")
waves.interface.new_socket("Choppy", in_out="INPUT", socket_type="NodeSocketBool", parent=panel)
waves.interface.new_socket("Geometry", in_out="OUTPUT", socket_type="NodeSocketGeometry")
waves.links.new(group_in.outputs[0], group_out.inputs[0])
modifier = boat.modifiers.new("Ocean", "NODES")
modifier.node_group = waves

paint = bpy.data.materials.new("HullPaint")
if paint.node_tree is None:  # Blender 4.x; Blender 5 materials always have nodes
    paint.use_nodes = True
paint.node_tree.nodes.new("ShaderNodeScript")

ocean = bpy.data.materials.new("OceanPlain")

driven = bpy.data.objects.new("Buoy", None)
scene.collection.objects.link(driven)
fcurve = driven.driver_add("location", 2)
fcurve.driver.type = "SCRIPTED"
fcurve.driver.expression = "frame / 10"


# An add-on that stores its own data on objects.
class RiggingSettings(bpy.types.PropertyGroup):
    stiffness: bpy.props.FloatProperty(default=1.0)


bpy.utils.register_class(RiggingSettings)
bpy.types.Object.rigging_addon = bpy.props.PointerProperty(type=RiggingSettings)
rigged = bpy.data.objects.new("Rigged", None)
scene.collection.objects.link(rigged)
rigged.rigging_addon.stiffness = 3.0

notes = bpy.data.texts.new("notes.py")
notes.write("print('hello')\n")
startup = bpy.data.texts.new("startup.py")
startup.write("import bpy\n")
startup.use_module = True

project_path = workspace / "harbor.blend"
bpy.ops.wm.save_as_mainfile(filepath=str(project_path))

store = semantic.SemanticStore(bpy, workspace)
before = store.state()
adoption = store.adoption()
after = store.state()
assert before["ids"] == after["ids"], "the adoption scan must not change the file"
encoded = json.dumps(adoption, separators=(",", ":"), allow_nan=False)
assert len(encoded.encode()) < 1_048_576, "adoption map exceeds the driver frame budget"
print(json.dumps(adoption["summary"]), "bytes", len(encoded))

entries = {entry["path"]: entry for entry in adoption["entries"]}
assert adoption["schema"] == "semwright-adoption-map/v1"
assert adoption["file"] == "harbor.blend", adoption["file"]
assert adoption["omitted"] == 0


def check(path, coverage, protected):
    entry = entries[path]
    assert entry["coverage"] == coverage, (path, entry)
    assert entry["protected"] is protected, (path, entry)
    return entry


boat_entry = check("objects/Boat", "semantic", False)
controls = {control["name"]: control for control in boat_entry["controls"]}
assert controls["buoyancy"]["source"] == "custom_property", controls
assert controls["buoyancy"]["min"] == 0.0 and controls["buoyancy"]["max"] == 2.0, controls
assert controls["Height"] == {
    "name": "Height", "source": "modifier_input", "type": "NodeSocketFloat",
    "default": 1.5, "min": 0.0, "max": 10.0, "group": "Ocean",
}, controls["Height"]
assert "driver.blender.modifier.add" in boat_entry["ops"]

waves_entry = check("node_groups/Waves", "semantic", False)
inputs = {control["name"]: control for control in waves_entry["controls"]}
assert inputs["Height"]["source"] == "group_input"
assert inputs["Choppy"]["group"] == "Shape", inputs
assert "Geometry" in inputs and len(inputs) == 3, inputs

check("meshes/Hull", "semantic", False)
check("materials/OceanPlain", "semantic", False)
paint_entry = check("materials/HullPaint", "partial", True)
assert paint_entry["details"]["script_nodes"] == 1
buoy = check("objects/Buoy", "partial", True)
assert buoy["details"]["scripted_drivers"] == 1
rigged_entry = check("objects/Rigged", "partial", True)
assert rigged_entry["details"]["addon_properties"] == ["rigging_addon"], rigged_entry
assert "rigging_addon" not in {control["name"] for control in rigged_entry["controls"]}

notes_entry = check("texts/notes.py", "code", False)
assert notes_entry["ops"] == ["governed.blender.propose", "governed.blender.apply"]
check("texts/startup.py", "code", True)
linked_entry = check("objects/SharedRock", "opaque", True)
assert linked_entry["ops"] == []
check("libraries/shared_assets.blend", "opaque", True)

ranks = [semantic.ADOPTION_RANK[entry["coverage"]] for entry in adoption["entries"]]
assert ranks == sorted(ranks), "opaque and partial entries must come first"
assert sum(adoption["summary"][key] for key in ("semantic", "partial", "code", "opaque")) == adoption["summary"]["entries"]

# The guard: Semwright never deletes what it does not understand.
for root, name in (("objects", "Rigged"),):
    try:
        store.datablock_remove(store._ref(root, name))
    except semantic.SemanticError as error:
        assert error.code == "PolicyDenied", error.code
    else:
        raise AssertionError(f"{root}/{name} was deleted")
    assert bpy.data.objects.get(name) is not None
store.datablock_remove(store._ref("materials", "OceanPlain"))
assert bpy.data.materials.get("OceanPlain") is None

# Linked library data is never changed, through any typed operation.
linked_ref = store._ref("objects", "SharedRock")
for attempt in (
    lambda: store.property_set(linked_ref, "hide_render", True),
    lambda: store.custom_set(linked_ref, "note", 1),
    lambda: store.modifier_add(linked_ref, "Smooth", "SMOOTH"),
    lambda: store.rename(reference=linked_ref, new_name="Stolen"),
    lambda: store.datablock_remove(linked_ref),
    lambda: store.datablock_copy(linked_ref, "StolenCopy"),
):
    try:
        attempt()
    except semantic.SemanticError as error:
        assert error.code == "PolicyDenied", error.code
    else:
        raise AssertionError("a typed operation changed linked data")
shared_rock = bpy.data.objects["SharedRock"]
assert shared_rock.library is not None and not shared_rock.hide_render and not shared_rock.modifiers
assert "note" not in shared_rock.keys()
# Local data next to it stays editable, including linking the linked object into a local collection.
store.property_set(store._ref("objects", "Boat"), "hide_render", True)
assert bpy.data.objects["Boat"].hide_render

limited = store.adoption(2)
assert len(limited["entries"]) == 2 and limited["omitted"] == limited["summary"]["entries"] - 2
assert all(entry["coverage"] == "opaque" for entry in limited["entries"])
assert limited["next_offset"] == 2
rest = store.adoption(4096, limited["next_offset"])
assert rest["next_offset"] is None and rest["omitted"] == 0
assert len(rest["entries"]) == limited["summary"]["entries"] - 2

# A file with thousands of datablocks is mapped in pages that fit the driver frame.
for index in range(4000):
    bpy.data.materials.new(f"Material for part {index:05d}")
paths, offset = set(), 0
while offset is not None:
    page = store.adoption(4096, offset)
    assert len(json.dumps(page, separators=(",", ":")).encode()) < 1_048_576 - 8192
    paths.update(entry["path"] for entry in page["entries"])
    assert page["next_offset"] is None or page["next_offset"] > offset
    offset = page["next_offset"]
assert len(paths) == page["summary"]["entries"] > 4000

print("ADOPTION_ORACLE PASS", json.dumps(adoption["summary"]))
