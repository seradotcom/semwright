"""Real-Blender oracle for the fixed professional operations.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/operations_oracle.py

Scene setup uses bpy directly because it is oracle setup, not driver behaviour. Every assertion goes
through the operation methods the bridge dispatches to, and checks both the effect and that the
runtime selection, active object and mode are restored afterwards.
"""
import importlib.util
import math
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
operations_module = load("operations")

workspace = Path(tempfile.mkdtemp(prefix="semwright-operations-")).resolve(strict=True)
store = semantic.SemanticStore(bpy, workspace)
ops = operations_module.ProfessionalOperations(bpy, store)


def ref(name):
    return store._ref("objects", name)


def expect_error(code, fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except semantic.SemanticError as error:
        assert error.code == code, (error.code, code, str(error))
        return
    raise AssertionError(f"expected SemanticError {code}")


def reset():
    if bpy.context.view_layer.objects.active is not None and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    for collection in (bpy.data.objects, bpy.data.meshes, bpy.data.materials, bpy.data.images, bpy.data.curves):
        for item in list(collection):
            collection.remove(item, do_unlink=True)


def cube(name, size=2.0, location=(0.0, 0.0, 0.0)):
    import bmesh

    mesh = bpy.data.meshes.new(name)
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=size)
    bm.to_mesh(mesh)
    bm.free()
    obj = bpy.data.objects.new(name, mesh)
    obj.location = location
    bpy.context.scene.collection.objects.link(obj)
    return obj


def state():
    layer = bpy.context.view_layer
    active = layer.objects.active
    return (sorted(o.name for o in bpy.context.selected_objects), active.name if active else None,
            active.mode if active else "OBJECT")


def check_restored(before):
    assert state() == before, (state(), before)


reset()
target = cube("Target")
bystander = cube("Bystander", location=(10, 0, 0))
bystander.select_set(True)
bpy.context.view_layer.objects.active = bystander
baseline = state()

# Modifier apply: a Bevel modifier becomes permanent geometry.
target.modifiers.new("Bevel", "BEVEL")
result = ops.modifier_apply(store._ref("objects", "Target", [["c", "modifiers", 0]]))
assert result["was_first"] and result["after"]["faces"] > result["before"]["faces"] == 6, result
assert not target.modifiers
check_restored(baseline)

# Stale refs fail closed after every mutation.
expect_error("StaleReference", ops.triangulate, result["ref"].rsplit("@", 1)[0] + "@1")

# Boolean difference with a cutter that ends up hidden; target modifiers are left untouched.
reset()
target = cube("Target")
cutter = cube("Cutter", size=1.0, location=(1.0, 0.0, 0.0))
target.modifiers.new("Keep", "SUBSURF")
baseline = state()
result = ops.boolean(ref("Target"), ref("Cutter"), "DIFFERENCE", "EXACT", "HIDE")
assert result["after"]["faces"] > 6 and result["operand_hidden"], result
assert cutter.hide_get() and cutter.hide_render
assert [m.name for m in target.modifiers] == ["Keep"]
check_restored(baseline)
expect_error("InvalidArgument", ops.boolean, ref("Target"), ref("Target"), "UNION")
expect_error("InvalidArgument", ops.boolean, ref("Target"), ref("Cutter"), "XOR")

# Remesh and decimate with bounded inputs.
reset()
target = cube("Target")
result = ops.remesh(ref("Target"), "VOXEL", voxel_size=0.25)
assert result["after"]["faces"] > 6, result
expect_error("Unsupported", ops.remesh, ref("Target"), "VOXEL", voxel_size=0.0001)
before_faces = result["after"]["faces"]
result = ops.decimate(ref("Target"), "COLLAPSE", ratio=0.25)
assert result["after"]["faces"] < before_faces, result
expect_error("InvalidArgument", ops.decimate, ref("Target"), "COLLAPSE", ratio=2.0)

# Normals: flipping inside then outside is consistent.
reset()
target = cube("Target")
ops.normals_recalculate(ref("Target"), inside=True)
center = target.data.polygons[0].center
assert target.data.polygons[0].normal.dot(center) < 0
ops.normals_recalculate(ref("Target"))
assert target.data.polygons[0].normal.dot(target.data.polygons[0].center) > 0

# Shading.
ops.shade_set(ref("Target"), "SMOOTH")
assert all(p.use_smooth for p in target.data.polygons)
ops.shade_set(ref("Target"), "FLAT")
assert not any(p.use_smooth for p in target.data.polygons)
baseline = state()
ops.shade_set(ref("Target"), "SMOOTH_BY_ANGLE", angle=math.radians(30))
check_restored(baseline)

# Merge by distance: two coincident cubes become one set of vertices.
reset()
a = cube("A")
b = cube("B")
result = ops.join(ref("A"), [ref("B")])
assert result["joined"] == ["B"] and bpy.data.objects.get("B") is None
assert result["after"]["vertices"] == 16, result
result = ops.merge_by_distance(ref("A"), 0.001)
assert result["removed_vertices"] == 8 and result["after"]["vertices"] == 8, result

# Triangulate.
result = ops.triangulate(ref("A"))
assert result["after"]["faces"] == 12, result

# Separate loose parts.
reset()
a = cube("A")
cube("B", location=(5, 0, 0))
ops.join(ref("A"), [ref("B")])
baseline = state()
result = ops.separate(ref("A"), "LOOSE")
assert len(result["created"]) == 1, result
assert len(a.data.polygons) == 6
check_restored(baseline)

# Shared mesh data is refused for destructive geometry edits.
reset()
a = cube("A")
twin = bpy.data.objects.new("Twin", a.data)
bpy.context.scene.collection.objects.link(twin)
expect_error("Conflict", ops.triangulate, ref("A"))

# Join removes its sources, so a source carrying third-party add-on data is refused like object.delete.
reset()


class JoinAddonSettings(bpy.types.PropertyGroup):
    weight: bpy.props.FloatProperty(default=1.0)


bpy.utils.register_class(JoinAddonSettings)
bpy.types.Object.join_addon = bpy.props.PointerProperty(type=JoinAddonSettings)
a = cube("A")
guarded = cube("Guarded", location=(3, 0, 0))
guarded.join_addon.weight = 2.0
expect_error("PolicyDenied", ops.join, ref("A"), [ref("Guarded")])
assert bpy.data.objects.get("Guarded") is not None and len(a.data.polygons) == 6
del bpy.types.Object.join_addon
bpy.utils.unregister_class(JoinAddonSettings)

# Origin and transform apply.
reset()
a = cube("A", location=(1, 2, 3))
ops.origin_set(ref("A"), "POINT", point=[0.0, 0.0, 0.0])
assert tuple(round(v, 5) for v in a.location) == (0, 0, 0), tuple(a.location)
assert tuple(bpy.context.scene.cursor.location) == (0.0, 0.0, 0.0)
ops.origin_set(ref("A"), "GEOMETRY_BOUNDS")
assert tuple(round(v, 5) for v in a.location) == (1, 2, 3), tuple(a.location)
expect_error("InvalidArgument", ops.origin_set, ref("A"), "GEOMETRY_MEDIAN", point=[0, 0, 0])
a.scale = (2.0, 2.0, 2.0)
result = ops.transform_apply(ref("A"), scale=True, rotation=True)
assert result["scale"] == [1.0, 1.0, 1.0]
assert math.isclose(max(v.co.x for v in a.data.vertices), 2.0, abs_tol=1e-5)
expect_error("InvalidArgument", ops.transform_apply, ref("A"), location=False, rotation=False, scale=False)

# Convert a curve object to mesh.
curve = bpy.data.curves.new("Path", "CURVE")
curve.dimensions = "3D"
curve.bevel_depth = 0.1
spline = curve.splines.new("POLY")
spline.points.add(1)
spline.points[1].co = (1, 0, 0, 1)
curve_object = bpy.data.objects.new("Path", curve)
bpy.context.scene.collection.objects.link(curve_object)
result = ops.convert_to_mesh(ref("Path"))
assert result["source_type"] == "CURVE" and bpy.data.objects["Path"].type == "MESH"
assert result["after"]["faces"] > 0, result

# UV unwrap and pack into a named layer, leaving the active UV layer as it was.
reset()
a = cube("A")
a.data.uv_layers.new(name="Primary")
a.data.uv_layers.new(name="Lightmap")
a.data.uv_layers.active = a.data.uv_layers["Primary"]
baseline = state()
before = [tuple(d.uv) for d in a.data.uv_layers["Lightmap"].data]
result = ops.uv_unwrap(ref("A"), "SMART_PROJECT", uv_layer="Lightmap", margin=0.02)
after = [tuple(d.uv) for d in a.data.uv_layers["Lightmap"].data]
assert before != after and result["uv_layer"] == "Lightmap"
assert a.data.uv_layers.active.name == "Primary"
check_restored(baseline)
ops.uv_unwrap(ref("A"), "ANGLE_BASED", uv_layer="Lightmap")
ops.uv_pack(ref("A"), uv_layer="Lightmap", margin=0.01)
uvs = [d.uv for d in a.data.uv_layers["Lightmap"].data]
assert all(-1e-4 <= c <= 1.0001 for uv in uvs for c in uv)
expect_error("NotFound", ops.uv_unwrap, ref("A"), uv_layer="Missing")
plain = cube("Plain", location=(4, 0, 0))
plain.data.uv_layers.remove(plain.data.uv_layers[0]) if plain.data.uv_layers else None
expect_error("Conflict", ops.uv_unwrap, ref("Plain"))

# Bake an emission colour into a generated image and pack it.
material = bpy.data.materials.new("Glow")
if not getattr(material.bl_rna.properties["use_nodes"], "is_deprecated", False):
    material.use_nodes = True  # Blender 4.x; Blender 5 materials always have a node tree
tree = material.node_tree
emission = tree.nodes.new("ShaderNodeEmission")
emission.inputs["Color"].default_value = (1.0, 0.0, 0.0, 1.0)
tree.links.new(emission.outputs[0], tree.nodes["Material Output"].inputs["Surface"])
a.data.materials.append(material)
image = bpy.data.images.new("BakeTarget", 32, 32)
node_count = len(tree.nodes)
engine = bpy.context.scene.render.engine
result = ops.bake(ref("A"), store._ref("images", "BakeTarget"), "EMIT", samples=1, margin=2, uv_layer="Lightmap")
assert result["packed"] and (result["width"], result["height"]) == (32, 32), result
assert len(tree.nodes) == node_count and bpy.context.scene.render.engine == engine
pixels = list(image.pixels)
red = max(pixels[0::4])
assert red > 0.5, red
expect_error("InvalidArgument", ops.bake, ref("A"), store._ref("images", "BakeTarget"), "LIGHTMAP")
expect_error("InvalidArgument", ops.bake, ref("A"), ref("A"), "EMIT")

print("operations oracle: all professional operations verified")
