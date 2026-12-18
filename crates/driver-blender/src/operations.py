"""Fixed professional modeling, UV and bake operations for the Blender semantic driver.

Each public method is one reviewed, typed operation. Agents choose the operation and its bounded
arguments; they never choose the Blender operator, its context, mode transitions or file paths.
Where Blender offers a context-free data API (bmesh, Mesh methods, modifiers) it is used. Where
Blender 4.5 only exposes the behaviour through a context-sensitive operator, the operator identifier
and every argument that is not part of the typed schema are fixed here, the call runs inside a
bounded selection/mode transaction, and the previous selection, active object and mode are restored.
This is the same reviewed exception as the armature Edit Mode transaction; it is not a generic
operator gateway.
"""
import math
from contextlib import contextmanager

from .semantic import SemanticError, _finite, _text, adoption_blocker


def _uses_nodes(material):
    """True when a Material renders through its node tree on every supported Blender.

    Blender 4.x honours `use_nodes`; Blender 5 always uses nodes and deprecates the flag (removal is
    planned for 6.0), so it is read only where it still means something.
    """
    if material.node_tree is None:
        return False
    prop = material.bl_rna.properties.get("use_nodes")
    return prop is None or getattr(prop, "is_deprecated", False) or bool(material.use_nodes)


MAX_FACES = 2_000_000
MAX_JOIN_SOURCES = 64
MAX_SEPARATE_PARTS = 1024
MAX_BAKE_SOURCES = 16
MAX_BAKE_PIXELS = 8192 * 8192
MAX_REMESH_CELLS_PER_AXIS = 2048
TEMP_PREFIX = "SemwrightOp"

BOOLEAN_OPERATIONS = {"UNION", "DIFFERENCE", "INTERSECT"}
BOOLEAN_SOLVERS = {"EXACT", "FAST", "MANIFOLD"}
OPERAND_ACTIONS = {"KEEP", "HIDE"}
REMESH_MODES = {"VOXEL", "SHARP", "SMOOTH", "BLOCKS"}
DECIMATE_MODES = {"COLLAPSE", "UNSUBDIV", "DISSOLVE"}
AXES = {"X", "Y", "Z"}
SHADE_MODES = {"SMOOTH", "FLAT", "SMOOTH_BY_ANGLE"}
QUAD_METHODS = {"BEAUTY", "FIXED", "ALTERNATE", "SHORT_EDGE", "LONG_EDGE"}
NGON_METHODS = {"BEAUTY", "EAR_CLIP"}
SEPARATE_MODES = {"LOOSE", "MATERIAL"}
ORIGIN_MODES = {"GEOMETRY_MEDIAN", "GEOMETRY_BOUNDS", "POINT"}
UNWRAP_METHODS = {"ANGLE_BASED", "CONFORMAL", "MINIMUM_STRETCH", "SMART_PROJECT"}
BAKE_TYPES = {
    "COMBINED", "AO", "SHADOW", "POSITION", "NORMAL", "UV", "ROUGHNESS",
    "EMIT", "ENVIRONMENT", "DIFFUSE", "GLOSSY", "TRANSMISSION",
}
BAKE_PASS_FILTERS = {"EMIT", "DIRECT", "INDIRECT", "COLOR", "DIFFUSE", "GLOSSY", "TRANSMISSION"}
NORMAL_SPACES = {"TANGENT", "OBJECT"}
CONVERTIBLE_TYPES = {"MESH", "CURVE", "FONT", "SURFACE"}


def _number(value, label, minimum, maximum):
    if not _finite(value) or not minimum <= float(value) <= maximum:
        raise SemanticError("InvalidArgument", f"{label} must be a finite number between {minimum} and {maximum}")
    return float(value)


def _integer(value, label, minimum, maximum):
    if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
        raise SemanticError("InvalidArgument", f"{label} must be an integer between {minimum} and {maximum}")
    return value


def _boolean(value, label):
    if not isinstance(value, bool):
        raise SemanticError("InvalidArgument", f"{label} must be boolean")
    return value


def _choice(value, label, allowed):
    if not isinstance(value, str) or value not in allowed:
        raise SemanticError("InvalidArgument", f"{label} must be one of {', '.join(sorted(allowed))}")
    return value


def _layer_name(value):
    if not isinstance(value, str) or not value.strip() or len(value) > 128 or "\x00" in value:
        raise SemanticError("InvalidArgument", "UV layer name is invalid")
    return value


def _rna_identifier(item):
    return _text(getattr(getattr(item, "bl_rna", None), "identifier", ""), 256)


def _counts(mesh):
    return {"vertices": len(mesh.vertices), "edges": len(mesh.edges), "faces": len(mesh.polygons)}


class ProfessionalOperations:
    """Fixed operation set layered on a SemanticStore; shares its refs and generation."""

    def __init__(self, bpy, store):
        self.bpy = bpy
        self.store = store

    # ----------------------------------------------------------------------------------------
    # Shared validation and the bounded operator transaction.

    def _object(self, reference, label="Object"):
        root, name, path, obj = self.store._require_object(reference)
        if path:
            raise SemanticError("InvalidArgument", f"{label} reference must address an Object datablock")
        if getattr(obj, "library", None) is not None or getattr(getattr(obj, "data", None), "library", None) is not None:
            raise SemanticError("PolicyDenied", f"{label} comes from a linked library and is read-only")
        return obj

    def _mesh_object(self, reference, label="Object", single_user=True):
        obj = self._object(reference, label)
        if getattr(obj, "type", None) != "MESH" or getattr(obj, "data", None) is None:
            raise SemanticError("InvalidArgument", f"{label} must be a Mesh Object")
        if single_user and getattr(obj.data, "users", 1) > 1:
            raise SemanticError("Conflict", f"{label} shares its Mesh data with other users; give it single-user data first")
        if len(obj.data.polygons) > MAX_FACES:
            raise SemanticError("Unsupported", f"{label} exceeds the {MAX_FACES} face operation budget")
        return obj

    def _in_view_layer(self, obj, label="Object"):
        layer = self.bpy.context.view_layer
        # Data-API links and removals only resync the view layer lazily.
        layer.update()
        layer_objects = layer.objects
        if layer_objects.get(obj.name) != obj:
            raise SemanticError("Conflict", f"{label} is not in the active scene view layer")
        if not obj.visible_get():
            raise SemanticError("Conflict", f"{label} is hidden or excluded in the active view layer")

    def _object_ref(self, obj):
        return self.store._ref("objects", obj.name)

    def _done(self, payload):
        self.store.changed()
        for key, value in list(payload.items()):
            if hasattr(value, "bl_rna"):
                payload[key] = self._object_ref(value)
        payload["changed"] = True
        payload["generation"] = self.store.generation
        return payload

    @contextmanager
    def _transaction(self, objects, active, edit=False):
        """Select exactly `objects`, make `active` active, optionally enter Edit Mode with all
        geometry selected, and restore the previous selection, active object and mode."""
        context = self.bpy.context
        layer = context.view_layer
        previous_active = layer.objects.active
        if previous_active is not None and getattr(previous_active, "mode", "OBJECT") != "OBJECT":
            raise SemanticError("Conflict", "Operation requires the private Blender runtime to be in Object mode")
        previous_selected = [item.name for item in context.selected_objects]
        try:
            for item in list(context.selected_objects):
                item.select_set(False)
            for item in objects:
                item.select_set(True)
            layer.objects.active = active
            if edit:
                result = self.bpy.ops.object.mode_set(mode="EDIT")
                if "FINISHED" not in result:
                    raise SemanticError("Conflict", "Blender could not enter Edit Mode")
                self.bpy.ops.mesh.reveal(select=False)
                self.bpy.ops.mesh.select_all(action="SELECT")
            yield
        except SemanticError:
            raise
        except RuntimeError as error:
            raise SemanticError("Conflict", "Blender refused the operation in the current scene state") from error
        except Exception as error:
            raise SemanticError("BackendFailed", "Blender failed while running the operation") from error
        finally:
            try:
                current = layer.objects.active
                if current is not None and getattr(current, "mode", "OBJECT") != "OBJECT":
                    self.bpy.ops.object.mode_set(mode="OBJECT")
            except Exception:
                pass
            try:
                for item in list(context.selected_objects):
                    item.select_set(False)
                for name in previous_selected:
                    item = layer.objects.get(name)
                    if item is not None:
                        item.select_set(True)
                if previous_active is not None and layer.objects.get(previous_active.name) == previous_active:
                    layer.objects.active = previous_active
                else:
                    layer.objects.active = None
            except Exception:
                pass

    def _run(self, operator, **arguments):
        result = operator(**arguments)
        if "FINISHED" not in result:
            raise SemanticError("Conflict", "Blender cancelled the operation in the current scene state")

    def _temporary_name(self, collection):
        index = 0
        while True:
            name = f"{TEMP_PREFIX}{index}"
            if collection.get(name) is None:
                return name
            index += 1

    def _apply_temporary_modifier(self, obj, modifier_type, configure):
        """Add one fixed modifier first in the stack, configure it and apply it to the base mesh."""
        if getattr(obj.data, "shape_keys", None) is not None:
            raise SemanticError("Conflict", "Object has shape keys; Blender cannot apply a modifier to it")
        self._in_view_layer(obj)
        name = self._temporary_name(obj.modifiers)
        modifier = obj.modifiers.new(name=name, type=modifier_type)
        try:
            try:
                configure(modifier)
                obj.modifiers.move(list(obj.modifiers).index(modifier), 0)
            except Exception as error:
                raise SemanticError("BackendFailed", "Blender rejected the operation settings") from error
            with self._transaction([obj], obj):
                with self.bpy.context.temp_override(object=obj, active_object=obj):
                    self._run(self.bpy.ops.object.modifier_apply, modifier=name, report=False)
        finally:
            leftover = obj.modifiers.get(name)
            if leftover is not None:
                obj.modifiers.remove(leftover)

    # ----------------------------------------------------------------------------------------
    # Modifier stack.

    def modifier_apply(self, modifier_ref):
        root, object_name, parent_path, obj, modifier = self.store._collection_parent(modifier_ref, "modifiers")
        if parent_path or _rna_identifier(obj) != "Object":
            raise SemanticError("InvalidArgument", "Modifier parent is not an Object")
        obj = self._mesh_object(self.store._ref(root, object_name), "Modifier owner")
        if getattr(obj.data, "shape_keys", None) is not None:
            raise SemanticError("Conflict", "Object has shape keys; Blender cannot apply a modifier to it")
        if not modifier.show_viewport:
            raise SemanticError("Conflict", "Modifier is disabled in the viewport and would not change geometry")
        self._in_view_layer(obj)
        name = modifier.name
        modifier_type = modifier.type
        position = list(obj.modifiers).index(modifier)
        before = _counts(obj.data)
        with self._transaction([obj], obj):
            with self.bpy.context.temp_override(object=obj, active_object=obj):
                self._run(self.bpy.ops.object.modifier_apply, modifier=name, report=False)
        if obj.modifiers.get(name) is not None:
            raise SemanticError("Conflict", "Blender left the modifier in place")
        return self._done({
            "ref": obj, "modifier": name, "type": modifier_type, "was_first": position == 0,
            "before": before, "after": _counts(obj.data),
        })

    # ----------------------------------------------------------------------------------------
    # Geometry operations backed by fixed modifiers.

    def boolean(self, object_ref, operand_ref, operation, solver="EXACT", operand_action="KEEP"):
        obj = self._mesh_object(object_ref)
        operand = self._mesh_object(operand_ref, "Operand", single_user=False)
        if operand == obj:
            raise SemanticError("InvalidArgument", "Operand must be a different Object")
        _choice(operation, "operation", BOOLEAN_OPERATIONS)
        _choice(solver, "solver", BOOLEAN_SOLVERS)
        _choice(operand_action, "operand_action", OPERAND_ACTIONS)
        self._in_view_layer(operand, "Operand")
        before = _counts(obj.data)

        def configure(modifier):
            modifier.operation = operation
            modifier.solver = solver
            modifier.operand_type = "OBJECT"
            modifier.object = operand

        self._apply_temporary_modifier(obj, "BOOLEAN", configure)
        if operand_action == "HIDE":
            operand.hide_set(True)
            operand.hide_render = True
        return self._done({
            "ref": obj, "operand_ref": operand, "operation": operation, "solver": solver,
            "operand_hidden": operand_action == "HIDE", "before": before, "after": _counts(obj.data),
        })

    def remesh(self, object_ref, mode="VOXEL", voxel_size=0.1, adaptivity=0.0, octree_depth=4, scale=0.9,
               sharpness=1.0, remove_disconnected=False, smooth_shading=False):
        obj = self._mesh_object(object_ref)
        _choice(mode, "mode", REMESH_MODES)
        voxel_size = _number(voxel_size, "voxel_size", 0.0001, 1000.0)
        adaptivity = _number(adaptivity, "adaptivity", 0.0, 1.0)
        octree_depth = _integer(octree_depth, "octree_depth", 1, 10)
        scale = _number(scale, "scale", 0.0, 0.99)
        sharpness = _number(sharpness, "sharpness", 0.0, 10.0)
        _boolean(remove_disconnected, "remove_disconnected")
        _boolean(smooth_shading, "smooth_shading")
        if mode == "VOXEL":
            dimensions = [abs(float(axis)) for axis in obj.dimensions]
            scale_factors = [abs(float(axis)) or 1.0 for axis in obj.scale]
            local = [dimension / factor for dimension, factor in zip(dimensions, scale_factors)]
            if any(extent / voxel_size > MAX_REMESH_CELLS_PER_AXIS for extent in local):
                raise SemanticError("Unsupported", "voxel_size is too small for this Object; the remesh grid would exceed its budget")
        before = _counts(obj.data)

        def configure(modifier):
            modifier.mode = mode
            modifier.use_smooth_shade = smooth_shading
            if mode == "VOXEL":
                modifier.voxel_size = voxel_size
                modifier.adaptivity = adaptivity
            else:
                modifier.octree_depth = octree_depth
                modifier.scale = scale
                modifier.use_remove_disconnected = remove_disconnected
                if mode == "SHARP":
                    modifier.sharpness = sharpness

        self._apply_temporary_modifier(obj, "REMESH", configure)
        return self._done({"ref": obj, "mode": mode, "before": before, "after": _counts(obj.data)})

    def decimate(self, object_ref, mode="COLLAPSE", ratio=0.5, iterations=1, angle_limit=0.0872665,
                 use_symmetry=False, symmetry_axis="X", triangulate=False):
        obj = self._mesh_object(object_ref)
        _choice(mode, "mode", DECIMATE_MODES)
        ratio = _number(ratio, "ratio", 0.0, 1.0)
        iterations = _integer(iterations, "iterations", 1, 32)
        angle_limit = _number(angle_limit, "angle_limit", 0.0, math.pi)
        _boolean(use_symmetry, "use_symmetry")
        _choice(symmetry_axis, "symmetry_axis", AXES)
        _boolean(triangulate, "triangulate")
        before = _counts(obj.data)

        def configure(modifier):
            modifier.decimate_type = mode
            if mode == "COLLAPSE":
                modifier.ratio = ratio
                modifier.use_symmetry = use_symmetry
                modifier.symmetry_axis = symmetry_axis
                modifier.use_collapse_triangulate = triangulate
            elif mode == "UNSUBDIV":
                modifier.iterations = iterations
            else:
                modifier.angle_limit = angle_limit

        self._apply_temporary_modifier(obj, "DECIMATE", configure)
        return self._done({"ref": obj, "mode": mode, "before": before, "after": _counts(obj.data)})

    # ----------------------------------------------------------------------------------------
    # Context-free mesh data operations.

    def _bmesh_edit(self, obj, action):
        import bmesh

        mesh = obj.data
        bm = bmesh.new()
        try:
            bm.from_mesh(mesh)
            result = action(bmesh, bm)
            bm.to_mesh(mesh)
            mesh.update()
            return result
        except SemanticError:
            raise
        except Exception as error:
            raise SemanticError("BackendFailed", "Blender rejected the mesh edit") from error
        finally:
            bm.free()

    def normals_recalculate(self, object_ref, inside=False):
        obj = self._mesh_object(object_ref)
        _boolean(inside, "inside")

        def action(bmesh, bm):
            faces = list(bm.faces)
            bmesh.ops.recalc_face_normals(bm, faces=faces)
            if inside:
                bmesh.ops.reverse_faces(bm, faces=faces)
            return len(faces)

        faces = self._bmesh_edit(obj, action)
        return self._done({"ref": obj, "inside": inside, "faces": faces})

    def shade_set(self, object_ref, mode, angle=0.523599, keep_sharp_edges=True):
        obj = self._mesh_object(object_ref)
        _choice(mode, "mode", SHADE_MODES)
        angle = _number(angle, "angle", 0.0, math.pi)
        _boolean(keep_sharp_edges, "keep_sharp_edges")
        try:
            if mode == "SMOOTH":
                obj.data.shade_smooth()
            elif mode == "FLAT":
                obj.data.shade_flat()
        except Exception as error:
            raise SemanticError("BackendFailed", "Blender rejected the shading change") from error
        if mode == "SMOOTH_BY_ANGLE":
            self._in_view_layer(obj)
            with self._transaction([obj], obj):
                self._run(self.bpy.ops.object.shade_smooth_by_angle, angle=angle, keep_sharp_edges=keep_sharp_edges)
        return self._done({"ref": obj, "mode": mode})

    def merge_by_distance(self, object_ref, distance=0.0001):
        obj = self._mesh_object(object_ref)
        distance = _number(distance, "distance", 0.0, 10.0)
        before = _counts(obj.data)

        def action(bmesh, bm):
            bmesh.ops.remove_doubles(bm, verts=list(bm.verts), dist=distance)

        self._bmesh_edit(obj, action)
        after = _counts(obj.data)
        return self._done({
            "ref": obj, "removed_vertices": before["vertices"] - after["vertices"],
            "before": before, "after": after,
        })

    def triangulate(self, object_ref, quad_method="BEAUTY", ngon_method="BEAUTY"):
        obj = self._mesh_object(object_ref)
        _choice(quad_method, "quad_method", QUAD_METHODS)
        _choice(ngon_method, "ngon_method", NGON_METHODS)
        before = _counts(obj.data)

        def action(bmesh, bm):
            bmesh.ops.triangulate(bm, faces=list(bm.faces), quad_method=quad_method, ngon_method=ngon_method)

        self._bmesh_edit(obj, action)
        return self._done({"ref": obj, "before": before, "after": _counts(obj.data)})

    # ----------------------------------------------------------------------------------------
    # Object-level operations that Blender only exposes through context-sensitive operators.

    def join(self, object_ref, source_refs):
        target = self._mesh_object(object_ref, "Target")
        if not isinstance(source_refs, list) or not 1 <= len(source_refs) <= MAX_JOIN_SOURCES:
            raise SemanticError("InvalidArgument", f"source_refs must list 1 to {MAX_JOIN_SOURCES} Objects")
        sources = []
        for reference in source_refs:
            source = self._mesh_object(reference, "Source", single_user=False)
            if source == target or any(source == seen for seen in sources):
                raise SemanticError("InvalidArgument", "source_refs must be distinct and exclude the target")
            # Joining removes every source Object, so it follows the same rule as object.delete.
            blocker = adoption_blocker(source)
            if blocker is not None:
                raise SemanticError("PolicyDenied", f"Semwright does not join and remove {source.name} because {blocker}")
            self._in_view_layer(source, "Source")
            sources.append(source)
        self._in_view_layer(target, "Target")
        if sum(len(item.data.polygons) for item in [target, *sources]) > MAX_FACES:
            raise SemanticError("Unsupported", f"Joined result would exceed the {MAX_FACES} face operation budget")
        joined = [source.name for source in sources]
        before = _counts(target.data)
        with self._transaction([target, *sources], target):
            self._run(self.bpy.ops.object.join)
        if any(self.bpy.data.objects.get(name) is not None for name in joined):
            raise SemanticError("Conflict", "Blender did not join every source Object")
        return self._done({"ref": target, "joined": joined, "before": before, "after": _counts(target.data)})

    def _loose_parts(self, mesh):
        parent = list(range(len(mesh.vertices)))

        def find(index):
            while parent[index] != index:
                parent[index] = parent[parent[index]]
                index = parent[index]
            return index

        for edge in mesh.edges:
            a, b = find(edge.vertices[0]), find(edge.vertices[1])
            if a != b:
                parent[a] = b
        return len({find(index) for index in range(len(parent))})

    def separate(self, object_ref, mode="LOOSE"):
        obj = self._mesh_object(object_ref)
        _choice(mode, "mode", SEPARATE_MODES)
        self._in_view_layer(obj)
        parts = self._loose_parts(obj.data) if mode == "LOOSE" else len({p.material_index for p in obj.data.polygons})
        if parts > MAX_SEPARATE_PARTS:
            raise SemanticError("Unsupported", f"Separation would create more than {MAX_SEPARATE_PARTS} Objects")
        existing = {item.name for item in self.bpy.data.objects}
        with self._transaction([obj], obj, edit=True):
            self._run(self.bpy.ops.mesh.separate, type=mode)
        created = sorted(item.name for item in self.bpy.data.objects if item.name not in existing)
        self.store.changed()
        return {
            "ref": self._object_ref(obj),
            "created": [{"ref": self.store._ref("objects", name), "name": name} for name in created],
            "changed": True,
            "generation": self.store.generation,
        }

    def origin_set(self, object_ref, mode, point=None):
        obj = self._object(object_ref)
        if obj.type not in {"MESH", "CURVE", "FONT", "SURFACE"}:
            raise SemanticError("InvalidArgument", "Origin can only be set on Mesh, Curve, Text or Surface Objects")
        if getattr(obj.data, "users", 1) > 1:
            raise SemanticError("Conflict", "Object shares its data with other users; give it single-user data first")
        _choice(mode, "mode", ORIGIN_MODES)
        if mode == "POINT":
            if not isinstance(point, list) or len(point) != 3:
                raise SemanticError("InvalidArgument", "POINT mode requires a world-space point with three coordinates")
            point = [_number(value, "point", -1_000_000.0, 1_000_000.0) for value in point]
        elif point is not None:
            raise SemanticError("InvalidArgument", "point is only accepted in POINT mode")
        self._in_view_layer(obj)
        cursor = self.bpy.context.scene.cursor
        saved_cursor = tuple(cursor.location)
        try:
            with self._transaction([obj], obj):
                if mode == "POINT":
                    cursor.location = point
                    self._run(self.bpy.ops.object.origin_set, type="ORIGIN_CURSOR")
                else:
                    center = "MEDIAN" if mode == "GEOMETRY_MEDIAN" else "BOUNDS"
                    self._run(self.bpy.ops.object.origin_set, type="ORIGIN_GEOMETRY", center=center)
        finally:
            cursor.location = saved_cursor
        return self._done({"ref": obj, "mode": mode, "location": [float(v) for v in obj.location]})

    def transform_apply(self, object_ref, location=False, rotation=True, scale=True):
        obj = self._object(object_ref)
        if obj.type not in {"MESH", "CURVE", "FONT", "SURFACE", "ARMATURE", "LATTICE", "EMPTY"}:
            raise SemanticError("InvalidArgument", "Transforms cannot be applied to this Object type")
        for value, label in ((location, "location"), (rotation, "rotation"), (scale, "scale")):
            _boolean(value, label)
        if not (location or rotation or scale):
            raise SemanticError("InvalidArgument", "Choose at least one of location, rotation or scale")
        if obj.data is not None and getattr(obj.data, "users", 1) > 1:
            raise SemanticError("Conflict", "Object shares its data with other users; give it single-user data first")
        self._in_view_layer(obj)
        with self._transaction([obj], obj):
            self._run(self.bpy.ops.object.transform_apply, location=location, rotation=rotation, scale=scale,
                      properties=True, isolate_users=False)
        return self._done({
            "ref": obj, "location": [float(v) for v in obj.location],
            "rotation_euler": [float(v) for v in obj.rotation_euler], "scale": [float(v) for v in obj.scale],
        })

    def convert_to_mesh(self, object_ref):
        obj = self._object(object_ref)
        if obj.type not in CONVERTIBLE_TYPES:
            raise SemanticError("InvalidArgument", "Only Mesh, Curve, Text and Surface Objects can be converted to a Mesh")
        if obj.data is not None and getattr(obj.data, "users", 1) > 1:
            raise SemanticError("Conflict", "Object shares its data with other users; give it single-user data first")
        self._in_view_layer(obj)
        source_type = obj.type
        name = obj.name
        with self._transaction([obj], obj):
            self._run(self.bpy.ops.object.convert, target="MESH", keep_original=False)
        converted = self.bpy.data.objects.get(name)
        if converted is None or converted.type != "MESH":
            raise SemanticError("Conflict", "Blender did not produce a Mesh Object")
        return self._done({"ref": converted, "source_type": source_type, "after": _counts(converted.data)})

    # ----------------------------------------------------------------------------------------
    # UV editing.

    @contextmanager
    def _uv_layer(self, obj, uv_layer):
        layers = obj.data.uv_layers
        if uv_layer is None:
            layer = layers.active
            if layer is None:
                raise SemanticError("Conflict", "Mesh has no UV layer; add one with driver.blender.mesh.uv_layer.add")
        else:
            layer = layers.get(_layer_name(uv_layer))
            if layer is None:
                raise SemanticError("NotFound", "UV layer does not exist on this Mesh")
        previous = layers.active.name if layers.active is not None else None
        tool_settings = self.bpy.context.scene.tool_settings
        previous_sync = tool_settings.use_uv_select_sync
        layers.active = layer
        # With selection sync every selected face is also a selected UV, so the fixed operators act
        # on the whole Mesh without depending on UV editor selection state.
        tool_settings.use_uv_select_sync = True
        try:
            yield layer
        finally:
            tool_settings.use_uv_select_sync = previous_sync
            # Edit Mode rebuilds mesh data, so restore by name rather than by wrapper identity.
            layers = obj.data.uv_layers
            if previous is not None and layers.get(previous) is not None:
                layers.active = layers[previous]

    def _uv_result(self, obj, layer_name, extra):
        index = [layer.name for layer in obj.data.uv_layers].index(layer_name)
        self.store.changed()
        mesh_name = obj.data.name
        payload = {
            "ref": self._object_ref(obj),
            "uv_layer_ref": self.store._ref("meshes", mesh_name, [["c", "uv_layers", index]]),
            "uv_layer": layer_name,
            "changed": True,
            "generation": self.store.generation,
        }
        payload.update(extra)
        return payload

    def uv_unwrap(self, object_ref, method="ANGLE_BASED", uv_layer=None, margin=0.001, angle_limit=1.15192,
                  correct_aspect=True, fill_holes=True):
        obj = self._mesh_object(object_ref)
        _choice(method, "method", UNWRAP_METHODS)
        margin = _number(margin, "margin", 0.0, 1.0)
        angle_limit = _number(angle_limit, "angle_limit", 0.0, math.pi / 2)
        _boolean(correct_aspect, "correct_aspect")
        _boolean(fill_holes, "fill_holes")
        if not obj.data.polygons:
            raise SemanticError("Conflict", "Mesh has no faces to unwrap")
        self._in_view_layer(obj)
        with self._uv_layer(obj, uv_layer) as layer:
            layer_name = layer.name
            with self._transaction([obj], obj, edit=True):
                if method == "SMART_PROJECT":
                    self._run(self.bpy.ops.uv.smart_project, angle_limit=angle_limit, island_margin=margin,
                              correct_aspect=correct_aspect, scale_to_bounds=False)
                else:
                    self._run(self.bpy.ops.uv.unwrap, method=method, margin=margin,
                              correct_aspect=correct_aspect, fill_holes=fill_holes)
        return self._uv_result(obj, layer_name, {"method": method})

    def uv_pack(self, object_ref, uv_layer=None, margin=0.001, rotate=True):
        obj = self._mesh_object(object_ref)
        margin = _number(margin, "margin", 0.0, 1.0)
        _boolean(rotate, "rotate")
        if not obj.data.polygons:
            raise SemanticError("Conflict", "Mesh has no faces to pack")
        self._in_view_layer(obj)
        with self._uv_layer(obj, uv_layer) as layer:
            layer_name = layer.name
            with self._transaction([obj], obj, edit=True):
                self._run(self.bpy.ops.uv.pack_islands, margin=margin, rotate=rotate)
        return self._uv_result(obj, layer_name, {})

    # ----------------------------------------------------------------------------------------
    # Texture baking.

    def bake(self, object_ref, image_ref, bake_type, samples=16, margin=16, uv_layer=None, source_refs=None,
             cage_extrusion=0.0, max_ray_distance=0.0, normal_space="TANGENT", pass_filter=None):
        obj = self._mesh_object(object_ref, single_user=False)
        image_root, image_name, image_path, image = self.store._resolve(image_ref)
        if image_root != "images" or image_path or _rna_identifier(image) != "Image":
            raise SemanticError("InvalidArgument", "image_ref must address an Image datablock")
        if getattr(image, "library", None) is not None:
            raise SemanticError("Conflict", "Image comes from a linked library and is read-only")
        if image.source not in {"GENERATED", "FILE"} or image.size[0] * image.size[1] <= 0:
            raise SemanticError("Conflict", "Image must be a generated or loaded still image with pixels")
        if image.size[0] * image.size[1] > MAX_BAKE_PIXELS:
            raise SemanticError("Unsupported", "Image exceeds the 8192 x 8192 bake budget")
        _choice(bake_type, "type", BAKE_TYPES)
        samples = _integer(samples, "samples", 1, 4096)
        margin = _integer(margin, "margin", 0, 64)
        cage_extrusion = _number(cage_extrusion, "cage_extrusion", 0.0, 10.0)
        max_ray_distance = _number(max_ray_distance, "max_ray_distance", 0.0, 1000.0)
        _choice(normal_space, "normal_space", NORMAL_SPACES)
        if pass_filter is not None:
            if not isinstance(pass_filter, list) or len(pass_filter) > len(BAKE_PASS_FILTERS):
                raise SemanticError("InvalidArgument", "pass_filter must be a list of bake passes")
            for item in pass_filter:
                _choice(item, "pass_filter", BAKE_PASS_FILTERS)
        source_refs = [] if source_refs is None else source_refs
        if not isinstance(source_refs, list) or len(source_refs) > MAX_BAKE_SOURCES:
            raise SemanticError("InvalidArgument", f"source_refs must list at most {MAX_BAKE_SOURCES} Objects")
        sources = []
        for reference in source_refs:
            source = self._mesh_object(reference, "Source", single_user=False)
            if source == obj or any(source == seen for seen in sources):
                raise SemanticError("InvalidArgument", "source_refs must be distinct and exclude the target")
            self._in_view_layer(source, "Source")
            sources.append(source)
        self._in_view_layer(obj)
        if uv_layer is not None and obj.data.uv_layers.get(_layer_name(uv_layer)) is None:
            raise SemanticError("NotFound", "UV layer does not exist on this Mesh")
        if not obj.data.uv_layers:
            raise SemanticError("Conflict", "Mesh has no UV layer; unwrap it before baking")
        materials = [slot.material for slot in obj.material_slots]
        if not materials or any(material is None for material in materials):
            raise SemanticError("Conflict", "Every material slot on the bake target needs a material")
        if any(not _uses_nodes(material) or material.library is not None for material in materials):
            raise SemanticError("Conflict", "Bake target materials must be local node-based materials")

        scene = self.bpy.context.scene
        saved_engine = scene.render.engine
        saved_samples = scene.cycles.samples if hasattr(scene, "cycles") else None
        temporary = []
        try:
            scene.render.engine = "CYCLES"
            scene.cycles.samples = samples
            for material in {id(material): material for material in materials}.values():
                tree = material.node_tree
                node = tree.nodes.new("ShaderNodeTexImage")
                node.name = self._temporary_name(tree.nodes)
                node.image = image
                temporary.append((tree, node, tree.nodes.active))
                tree.nodes.active = node
            arguments = {
                "type": bake_type, "margin": margin, "use_selected_to_active": bool(sources),
                "cage_extrusion": cage_extrusion, "max_ray_distance": max_ray_distance,
                "normal_space": normal_space, "target": "IMAGE_TEXTURES", "save_mode": "INTERNAL",
                "use_clear": True, "use_split_materials": False, "use_automatic_name": False,
                "use_cage": False, "uv_layer": uv_layer or "",
            }
            if pass_filter is not None:
                arguments["pass_filter"] = set(pass_filter)
            with self._transaction([*sources, obj], obj):
                self._run(self.bpy.ops.object.bake, **arguments)
            image.pack()
        finally:
            for tree, node, previous in reversed(temporary):
                try:
                    tree.nodes.remove(node)
                    if previous is not None and tree.nodes.get(previous.name) == previous:
                        tree.nodes.active = previous
                except Exception:
                    pass
            scene.render.engine = saved_engine
            if saved_samples is not None:
                scene.cycles.samples = saved_samples
        self.store.changed()
        return {
            "ref": self._object_ref(obj),
            "image_ref": self.store._ref("images", image.name),
            "type": bake_type,
            "width": int(image.size[0]),
            "height": int(image.size[1]),
            "packed": image.packed_file is not None,
            "changed": True,
            "generation": self.store.generation,
        }
