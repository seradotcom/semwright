"""Fixed Blender-side bridge for the sandboxed Semwright DriverProvider.

This file is compiled into the Rust driver. It accepts only the driver's curated command namespace
and bounded introspection. There is no eval/exec, arbitrary Python, generic operator invocation, TCP
listener, or user-site import.
"""
import json
import math
import os
import socket
import struct
import sys

import addon_utils
import bpy

MAX_FRAME = 1_048_576
MAX_TEXT = 2048

try:
    marker = sys.argv.index("--")
    socket_path, workspace, runtime = sys.argv[marker + 1:marker + 4]
except (ValueError, IndexError):
    raise SystemExit(2)

sys.path.insert(0, runtime)
from semwright_blender_runtime.commands import Commands  # noqa: E402
from semwright_blender_runtime.validation import CommandError  # noqa: E402
from semwright_blender_runtime.semantic import SemanticError, SemanticStore  # noqa: E402
from semwright_blender_runtime import semantic as semantic_module  # noqa: E402
from semwright_blender_runtime.authoring_native import AuthoringRuntime  # noqa: E402
from semwright_blender_runtime.operations import ProfessionalOperations  # noqa: E402
from semwright_blender_runtime.inspection import GeometryInspection  # noqa: E402
from semwright_blender_runtime.parts import Parts  # noqa: E402
from semwright_blender_runtime.still_opens import StillOpens  # noqa: E402
from semwright_blender_runtime.commands import publish_new  # noqa: E402
from semwright_blender_runtime.jobs import Jobs  # noqa: E402
from semwright_blender_runtime.model_import import ModelImport  # noqa: E402
from semwright_blender_runtime.arrays import BulkMesh, Numbers  # noqa: E402
from semwright_blender_runtime.animation import Animation  # noqa: E402
from semwright_blender_runtime.film import Film  # noqa: E402

commands = Commands(bpy, workspace)
semantic = SemanticStore(bpy, commands.workspace.root)
authoring = AuthoringRuntime(bpy, commands, semantic)
operations = ProfessionalOperations(bpy, semantic)
inspection = GeometryInspection(bpy, semantic)
parts = Parts(bpy, semantic)
still_opens = StillOpens(bpy, commands, parts, runtime)
jobs = Jobs()
numbers = Numbers(semantic, commands.workspace, publish_new)
models = ModelImport(bpy, semantic, runtime)
bulk = BulkMesh(bpy, semantic, numbers)
animation = Animation(bpy, semantic, numbers)
film = Film(bpy, commands)

# Commands on whole models and whole movements: command -> (method, required args, optional args).
SCENE_COMMANDS = {
    "driver.blender.armature.build": (animation.armature_build, {"name", "bones"}, {"collection"}),
    "driver.blender.armature.describe": (animation.armature_describe, {"armature_ref"}, {"offset", "limit"}),
    "driver.blender.mesh.attribute.write": (bulk.attribute_write, {"mesh_ref", "name"}, {"data_type", "domain", "path", "values", "allow_shared"}),
    "driver.blender.mesh.materials.set": (bulk.materials_set, {"mesh_ref", "material_refs"}, {"allow_shared"}),
    "driver.blender.mesh.array.read": (bulk.read, {"object_ref", "kind", "path"}, {"names"}),
    "driver.blender.simulation.clear": (animation.simulation_clear, {"object_refs"}, set()),
    "driver.blender.render.video": (film.video, {"folder", "path", "frame_start", "frame_end", "fps"}, {"step", "name", "quality", "audio"}),
}
# The same for those that take long and run one step at a time; see jobs.py.
STEPPED_COMMANDS = {
    "driver.blender.model.import": (models.import_model, {"path", "collection"}, {"scale"}),
    "driver.blender.armature.bind": (animation.armature_bind, {"armature_ref", "mesh_refs"}, {"method", "allow_shared"}),
    "driver.blender.vertex_group.weights.write": (bulk.weights_write, {"object_ref", "groups"}, {"path", "values", "normalize", "allow_shared"}),
    "driver.blender.shape_key.write": (bulk.shape_keys_write, {"object_ref", "names"}, {"path", "values", "mode", "allow_shared"}),
    "driver.blender.animation.write": (animation.write, {"object_ref", "action", "channels", "frames"}, {"path", "values", "interpolation", "keep_outside", "allow_shared"}),
    "driver.blender.animation.bake": (animation.bake, {"object_ref", "action", "frame_start", "frame_end"}, {"step", "bones", "constraints"}),
    "driver.blender.animation.retarget": (animation.retarget, {"source_ref", "target_ref", "bones", "action", "frame_start", "frame_end"}, {"step", "root", "scale", "match_rest"}),
    "driver.blender.animation.measure": (animation.measure, {"frame_start", "frame_end"}, {"step", "bones", "pairs", "floor"}),
    "driver.blender.simulation.bake": (animation.simulation_bake, {"object_refs", "frame_start", "frame_end"}, set()),
    "driver.blender.render.animation": (film.animation, {"folder", "frame_start", "frame_end"}, {"step", "name", "transparent"}),
}


def scene_call(table, command, args, **extra):
    method, required, optional = table[command]
    if not required <= set(args) <= required | optional:
        raise CommandError("InvalidArgument", "Arguments do not match the schema of the command")
    return method(**args, **extra)


def start_job(args):
    command, inner, seconds = args["command"], args["args"], args["seconds"]
    extra = {"seconds": seconds} if command == "driver.blender.render.animation" else {}
    return jobs.start(command, inner, scene_call(STEPPED_COMMANDS, command, inner, **extra))


@bpy.app.handlers.persistent
def _document_opened(*_):
    parts.document_opened()
    still_opens.document_opened()


bpy.app.handlers.load_post.append(_document_opened)


class Unsaved:
    """Whether the scene changed after it was last opened or saved. Blender keeps no such mark while
    it runs in the background, and saves nothing when it ends there."""

    def __init__(self):
        self.path = None
        self.settled = semantic.generation
        self.composed = None

    def settle(self, path):
        self.path = path
        self.settled = semantic.generation

    def authored(self, step, before):
        """A managed composition goes to its own file, and the open scene stays as it is. It counts as
        saved then, unless something else had changed too."""
        if before in (self.settled, self.composed):
            self.composed = semantic.generation
            if step in {"persist", "reopen"}:
                self.settled = self.composed

    def keep(self):
        """Copy the unsaved scene to the recovery folder. Nothing is written when all is saved."""
        if self.settled == semantic.generation:
            return None
        return commands.keep_unsaved(self.path)


unsaved = Unsaved()

# Fixed professional operations: command -> (method, required args, optional args).
OPERATION_COMMANDS = {
    "driver.blender.modifier.apply": (operations.modifier_apply, {"ref"}, set()),
    "driver.blender.mesh.boolean": (operations.boolean, {"object_ref", "operand_ref", "operation"}, {"solver", "operand_action"}),
    "driver.blender.mesh.remesh": (operations.remesh, {"object_ref"}, {"mode", "voxel_size", "adaptivity", "octree_depth", "scale", "sharpness", "remove_disconnected", "smooth_shading"}),
    "driver.blender.mesh.decimate": (operations.decimate, {"object_ref"}, {"mode", "ratio", "iterations", "angle_limit", "use_symmetry", "symmetry_axis", "triangulate"}),
    "driver.blender.mesh.normals.recalculate": (operations.normals_recalculate, {"object_ref"}, {"inside"}),
    "driver.blender.mesh.shade.set": (operations.shade_set, {"object_ref", "mode"}, {"angle", "keep_sharp_edges"}),
    "driver.blender.mesh.merge_by_distance": (operations.merge_by_distance, {"object_ref"}, {"distance"}),
    "driver.blender.mesh.triangulate": (operations.triangulate, {"object_ref"}, {"quad_method", "ngon_method"}),
    "driver.blender.mesh.separate": (operations.separate, {"object_ref"}, {"mode"}),
    "driver.blender.object.join": (operations.join, {"object_ref", "source_refs"}, set()),
    "driver.blender.object.origin.set": (operations.origin_set, {"object_ref", "mode"}, {"point"}),
    "driver.blender.object.transform.apply": (operations.transform_apply, {"object_ref"}, {"location", "rotation", "scale"}),
    "driver.blender.object.convert.mesh": (operations.convert_to_mesh, {"object_ref"}, set()),
    "driver.blender.uv.unwrap": (operations.uv_unwrap, {"object_ref"}, {"method", "uv_layer", "margin", "angle_limit", "correct_aspect", "fill_holes"}),
    "driver.blender.uv.pack": (operations.uv_pack, {"object_ref"}, {"uv_layer", "margin", "rotate"}),
    "driver.blender.bake.texture": (operations.bake, {"object_ref", "image_ref", "type"}, {"samples", "margin", "uv_layer", "source_refs", "cage_extrusion", "max_ray_distance", "normal_space", "pass_filter"}),
}

OPERATION_ARGUMENT_NAMES = {
    "driver.blender.modifier.apply": {"ref": "modifier_ref"},
    "driver.blender.bake.texture": {"type": "bake_type"},
}


def run_operation(command, args):
    method, required, optional = OPERATION_COMMANDS[command]
    if not required.issubset(args) or not set(args).issubset(required | optional):
        raise CommandError("InvalidArgument", "Operation arguments do not match its schema")
    names = OPERATION_ARGUMENT_NAMES.get(command, {})
    try:
        return method(**{names.get(key, key): value for key, value in args.items()})
    except (CommandError, SemanticError):
        raise
    except Exception as error:
        # A failed operation must never take down the bridge loop; disclose only the class.
        raise SemanticError("BackendFailed", "Blender failed while running the operation") from error


def exact(stream, size):
    pieces = []
    while size:
        block = stream.recv(size)
        if not block:
            raise EOFError("truncated frame")
        pieces.append(block)
        size -= len(block)
    return b"".join(pieces)


def read_frame(stream):
    length = struct.unpack(">I", exact(stream, 4))[0]
    if not 0 < length <= MAX_FRAME:
        raise ValueError("invalid frame size")
    return json.loads(
        exact(stream, length),
        object_pairs_hook=_unique_object,
        parse_constant=lambda _: (_ for _ in ()).throw(ValueError("non-finite number")),
    )


def write_frame(stream, value):
    body = json.dumps(
        value, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode()
    if not 0 < len(body) <= MAX_FRAME:
        raise ValueError("output exceeds frame limit")
    stream.sendall(struct.pack(">I", len(body)) + body)


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def text(value, maximum=MAX_TEXT):
    value = str(value or "").replace("\x00", "")
    return value[:maximum]


def limit_arg(args):
    value = args.get("limit", 50)
    if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= 256:
        raise CommandError("InvalidArgument", "Introspection limit is invalid")
    return value


def query_arg(args):
    value = args.get("query", "")
    if not isinstance(value, str) or len(value) > 256 or "\x00" in value:
        raise CommandError("InvalidArgument", "Introspection query is invalid")
    return value.casefold()


def operator_parts(identifier):
    if (
        not isinstance(identifier, str)
        or len(identifier) > 256
        or identifier.count(".") != 1
    ):
        raise CommandError("InvalidArgument", "Operator identifier is invalid")
    category, name = identifier.split(".")
    allowed = "abcdefghijklmnopqrstuvwxyz0123456789_"
    if not category or not name or any(ch not in allowed for ch in category + name):
        raise CommandError("InvalidArgument", "Operator identifier is invalid")
    return category, name


def operator_object(identifier):
    category_name, operator_name = operator_parts(identifier)
    category = getattr(bpy.ops, category_name, None)
    operator = getattr(category, operator_name, None) if category is not None else None
    if operator is None or not hasattr(operator, "get_rna_type"):
        raise CommandError("NotFound", "Blender operator does not exist")
    try:
        rna = operator.get_rna_type()
    except Exception as error:
        raise CommandError("NotFound", "Blender operator RNA is unavailable") from error
    return operator, rna


def operator_available(operator):
    try:
        return bool(operator.poll())
    except Exception:
        return False


def property_info(prop):
    result = {
        "id": text(getattr(prop, "identifier", ""), 256),
        "name": text(getattr(prop, "name", ""), 512),
        "description": text(getattr(prop, "description", "")),
        "type": text(getattr(prop, "type", ""), 64),
        "subtype": text(getattr(prop, "subtype", ""), 64),
        "readonly": bool(getattr(prop, "is_readonly", False)),
        "required": bool(getattr(prop, "is_required", False)),
    }
    for source, target in [
        ("hard_min", "minimum"),
        ("hard_max", "maximum"),
        ("array_length", "array_length"),
    ]:
        value = getattr(prop, source, None)
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            if isinstance(value, int) or math.isfinite(value):
                result[target] = value
    if result["type"] == "ENUM":
        try:
            values = []
            for item in list(prop.enum_items)[:64]:
                values.append(
                    {
                        "id": text(item.identifier, 256),
                        "name": text(item.name, 512),
                    }
                )
            result["enum"] = values
        except Exception:
            result["enum"] = []
    return result


def describe_operator(identifier):
    operator, rna = operator_object(identifier)
    properties = []
    for prop in list(rna.properties):
        if getattr(prop, "identifier", "") == "rna_type":
            continue
        properties.append(property_info(prop))
        if len(properties) == 128:
            break
    return {
        "id": identifier,
        "name": text(getattr(rna, "name", ""), 512),
        "description": text(getattr(rna, "description", "")),
        "available": operator_available(operator),
        "properties": properties,
    }

def iter_operators():
    for category_name in sorted(name for name in dir(bpy.ops) if not name.startswith("_")):
        category = getattr(bpy.ops, category_name, None)
        if category is None:
            continue
        for operator_name in sorted(name for name in dir(category) if not name.startswith("_")):
            operator = getattr(category, operator_name, None)
            if operator is None or not hasattr(operator, "get_rna_type"):
                continue
            try:
                rna = operator.get_rna_type()
            except Exception:
                continue
            yield f"{category_name}.{operator_name}", operator, rna


def search_operators(args):
    query = query_arg(args)
    limit = limit_arg(args)
    items = []
    matched = 0
    for identifier, operator, rna in iter_operators():
        haystack = " ".join(
            [identifier, str(getattr(rna, "name", "")), str(getattr(rna, "description", ""))]
        ).casefold()
        if query and query not in haystack:
            continue
        matched += 1
        if len(items) < limit:
            count = max(0, len(list(rna.properties)) - 1)
            items.append(
                {
                    "id": identifier,
                    "name": text(getattr(rna, "name", ""), 512),
                    "description": text(getattr(rna, "description", "")),
                    "available": operator_available(operator),
                    "properties": min(count, 4096),
                }
            )
    return {"items": items, "truncated": matched > len(items)}


def iter_types(exact_identifier=None):
    # bpy.types exposes part of its RNA surface lazily, so dir(bpy.types) alone can omit
    # valid classes such as Mesh on some Blender builds. Resolve an exact identifier first,
    # then combine visible attributes with the actual bpy_struct subclass graph.
    candidates = {}

    def remember(candidate):
        rna = getattr(candidate, "bl_rna", None)
        identifier = str(getattr(rna, "identifier", "")) if rna is not None else ""
        if identifier:
            candidates.setdefault(identifier, (candidate, rna))

    if (
        isinstance(exact_identifier, str)
        and exact_identifier
        and len(exact_identifier) <= 256
        and exact_identifier.replace("_", "").isalnum()
    ):
        remember(getattr(bpy.types, exact_identifier, None))
        root_type = getattr(bpy.types, "bpy_struct", None)
        resolver = getattr(root_type, "bl_rna_get_subclass_py", None)
        if callable(resolver):
            try:
                remember(resolver(exact_identifier, None))
            except Exception:
                pass

    for attr_name in sorted(name for name in dir(bpy.types) if not name.startswith("_")):
        remember(getattr(bpy.types, attr_name, None))

    root = getattr(bpy.types, "bpy_struct", None)
    pending = [root] if root is not None else []
    seen = set()
    while pending and len(seen) < 100000:
        candidate = pending.pop()
        if candidate in seen:
            continue
        seen.add(candidate)
        remember(candidate)
        try:
            pending.extend(candidate.__subclasses__())
        except Exception:
            pass

    identifiers = sorted(candidates)
    if exact_identifier in candidates:
        yield candidates[exact_identifier]
        identifiers.remove(exact_identifier)
    for identifier in identifiers:
        yield candidates[identifier]


def search_types(args):
    raw_query = args.get("query", "")
    query = query_arg(args)
    limit = limit_arg(args)
    items = []
    matched = 0
    for _candidate, rna in iter_types(raw_query):
        identifier = text(getattr(rna, "identifier", ""), 256)
        name = text(getattr(rna, "name", ""), 512)
        description = text(getattr(rna, "description", ""))
        haystack = " ".join([identifier, name, description]).casefold()
        if query and query not in haystack:
            continue
        matched += 1
        if len(items) < limit:
            base = getattr(rna, "base", None)
            items.append(
                {
                    "identifier": identifier,
                    "name": name,
                    "description": description,
                    "base": text(getattr(base, "identifier", ""), 256) if base else None,
                    "properties": min(len(list(rna.properties)), 4096),
                }
            )
    return {"items": items, "truncated": matched > len(items)}


def addon_modules():
    try:
        return list(addon_utils.modules(refresh=False))
    except TypeError:
        return list(addon_utils.modules())


def search_addons(args):
    query = query_arg(args)
    limit = limit_arg(args)
    enabled = set(bpy.context.preferences.addons.keys())
    items = []
    matched = 0
    for module in sorted(addon_modules(), key=lambda value: getattr(value, "__name__", "")):
        module_name = text(getattr(module, "__name__", ""), 512)
        info = getattr(module, "bl_info", {}) or {}
        name = text(info.get("name", module_name), 512)
        version = info.get("version", ())
        if isinstance(version, (tuple, list)):
            version = ".".join(str(part) for part in version[:8])
        version = text(version, 128)
        if query and query not in f"{module_name} {name}".casefold():
            continue
        matched += 1
        if len(items) < limit:
            items.append(
                {
                    "module": module_name,
                    "name": name,
                    "version": version,
                    "enabled": module_name in enabled,
                }
            )
    return {"items": items, "truncated": matched > len(items)}


def features():
    """Probe the Blender APIs that whole operation families depend on.

    The driver disables only the families whose API this Blender build lacks, so versions outside the
    certified set keep every operation they can actually perform.
    """
    types = bpy.types
    sequence_editor = getattr(types, "SequenceEditor", None)
    return {
        "layered_actions": hasattr(types, "ActionSlot") and hasattr(types, "ActionChannelbag"),
        "modern_grease_pencil": hasattr(types, "GreasePencilDrawing"),
        "sequencer_strips": sequence_editor is not None and "strips" in sequence_editor.bl_rna.properties,
        "hair_curves": hasattr(bpy.data, "hair_curves") and hasattr(types, "Curves"),
        "bone_collections": hasattr(types, "BoneCollection"),
        "node_interface": hasattr(types, "NodeTreeInterface"),
        "gltf_export": "io_scene_gltf2" in bpy.context.preferences.addons,
    }


def summary():
    type_count = sum(1 for _ in iter_types())
    categories = set()
    operator_count = 0
    for identifier, _operator, _rna in iter_operators():
        operator_count += 1
        categories.add(identifier.split(".", 1)[0])
    modules = addon_modules()
    enabled = set(bpy.context.preferences.addons.keys())
    return {
        "version": list(bpy.app.version[:3]),
        "version_string": text(bpy.app.version_string, 128),
        "rna_types": type_count,
        "operator_categories": len(categories),
        "operators": operator_count,
        "available_addons": len(modules),
        "enabled_addons": len(enabled),
        "features": features(),
        "recovery_copies": commands.recovery_copies()[:5],
        "recovery_full": commands.recovery_full(),
        "arbitrary_python": False,
        "generic_operator_invoke": False,
    }


# Curated commands that change a named datablock: the root collection and the argument naming
# the target. Linked library data is never changed, and nothing Semwright does not understand is
# deleted (see semantic.adoption_blocker).
CURATED_WRITE_TARGETS = {
    "driver.blender.object.delete": ("objects", "name"),
    "driver.blender.object.transform": ("objects", "name"),
    "driver.blender.material.assign": ("objects", "object"),
    "driver.blender.collection.link": ("collections", "collection"),
}


def _require_curated_write_allowed(command, args):
    target = CURATED_WRITE_TARGETS.get(command)
    if target is None or not isinstance(args, dict):
        return
    root, key = target
    name = args.get(key)
    item = getattr(bpy.data, root).get(name) if isinstance(name, str) else None
    if item is None:
        return
    if getattr(item, "library", None) is not None:
        raise CommandError("PolicyDenied", "Semwright does not change data linked from another .blend file")
    if command == "driver.blender.object.delete" and semantic_module.adoption_blocker(item) is not None:
        raise CommandError("PolicyDenied", "Semwright does not delete data it cannot verify")


def allow_shared_arg(args):
    value = args.get("allow_shared", False)
    if not isinstance(value, bool):
        raise CommandError("InvalidArgument", "allow_shared must be a boolean")
    return value


def dispatch(command, args):
    if not isinstance(command, str) or not isinstance(args, dict):
        raise CommandError("InvalidArgument", "Blender driver request is malformed")
    if command.startswith("driver.blender._authoring."):
        step, before = command[len("driver.blender._authoring."):], semantic.generation
        data = authoring.dispatch(step, args)
        unsaved.authored(step, before)
        return data
    if command == "driver.blender._session.keep":
        return {"kept": unsaved.keep()}
    if command == "driver.blender._session.opened":
        return still_opens.tried(args["result"])
    if command == "driver.blender.file.still_opens":
        if not {"path"} <= set(args) <= {"path", "replace"}:
            raise CommandError("InvalidArgument", "Still-opens check takes only path and replace")
        return still_opens.ask(args["path"], args.get("replace", False))
    if command in OPERATION_COMMANDS:
        return run_operation(command, args)
    if command in SCENE_COMMANDS:
        return scene_call(SCENE_COMMANDS, command, args)
    if command == "driver.blender.semantic.summary":
        if args:
            raise CommandError("InvalidArgument", "Semantic summary accepts no arguments")
        return semantic.summary()
    if command == "driver.blender.semantic.types":
        return semantic.types(args.get("query", ""), limit_arg(args))
    if command == "driver.blender.semantic.type.describe":
        if set(args) != {"root"}:
            raise CommandError("InvalidArgument", "Semantic type description requires root")
        return semantic.type_describe(args["root"])
    if command == "driver.blender._effect.ref":
        # Driver-internal: effect replay addresses datablocks by root/name and needs the ref of
        # the current generation immediately before each typed mutation.
        if set(args) != {"root", "name"}:
            raise CommandError("InvalidArgument", "Effect ref lookup requires root and name")
        root, name = args["root"], args["name"]
        if not isinstance(name, str) or semantic._root(root).get(name) is None:
            raise CommandError("NotFound", "Datablock does not exist in the open document")
        return {"ref": semantic._ref(root, name)}
    if command == "driver.blender.adoption.scan":
        if not set(args).issubset({"max_entries", "offset"}):
            raise CommandError("InvalidArgument", "Adoption scan accepts only max_entries and offset")
        return semantic.adoption(**args)
    if command == "driver.blender.semantic.state":
        if not set(args).issubset({"detail"}):
            raise CommandError("InvalidArgument", "Semantic state accepts only detail")
        return semantic.state(args.get("detail"))
    if command == "driver.blender.semantic.outside":
        if set(args) != {"command", "args", "collections"}:
            raise CommandError("InvalidArgument", "Outside check requires command, args and collections")
        return parts.outside(args["command"], args["args"], args["collections"])
    if command == "driver.blender.semantic.objects":
        if not set(args).issubset({"root", "query", "limit", "offset"}) or "root" not in args:
            raise CommandError("InvalidArgument", "Semantic object listing requires root")
        offset = args.get("offset", 0)
        if isinstance(offset, bool) or not isinstance(offset, int) or not 0 <= offset <= 1_000_000:
            raise CommandError("InvalidArgument", "Semantic object offset is invalid")
        return semantic.objects(args["root"], args.get("query", ""), limit_arg(args), offset)
    if command == "driver.blender.semantic.object.describe":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Semantic object description requires ref")
        return semantic.object_describe(args["ref"])
    if command == "driver.blender.semantic.relations":
        if not set(args).issubset({"ref", "property", "limit", "offset"}) or not {"ref", "property"}.issubset(args):
            raise CommandError("InvalidArgument", "Semantic relation traversal requires ref and property")
        offset = args.get("offset", 0)
        if isinstance(offset, bool) or not isinstance(offset, int) or not 0 <= offset <= 1_000_000:
            raise CommandError("InvalidArgument", "Semantic relation offset is invalid")
        return semantic.relations(args["ref"], args["property"], limit_arg(args), offset)
    if command == "driver.blender.semantic.query":
        if not set(args).issubset({"root", "property", "operator", "value", "limit", "offset"}) or not {"root", "property", "operator", "value"}.issubset(args):
            raise CommandError("InvalidArgument", "Semantic query requires root, property, operator and value")
        offset = args.get("offset", 0)
        if isinstance(offset, bool) or not isinstance(offset, int) or not 0 <= offset <= 1_000_000:
            raise CommandError("InvalidArgument", "Semantic query offset is invalid")
        return semantic.query(args["root"], args["property"], args["operator"], args["value"], limit_arg(args), offset)
    if command == "driver.blender.semantic.rna.describe":
        if set(args) != {"identifier"}:
            raise CommandError("InvalidArgument", "RNA type description requires identifier")
        return semantic.rna_describe(args["identifier"])
    if command == "driver.blender.semantic.rename":
        if set(args) - {"allow_shared"} != {"ref", "name"}:
            raise CommandError("InvalidArgument", "Semantic rename requires ref and name")
        return semantic.rename(args["ref"], args["name"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.custom.list":
        if not set(args).issubset({"ref", "limit", "offset"}) or "ref" not in args:
            raise CommandError("InvalidArgument", "Custom property listing requires ref")
        offset = args.get("offset", 0)
        if isinstance(offset, bool) or not isinstance(offset, int) or not 0 <= offset <= 1_000_000:
            raise CommandError("InvalidArgument", "Custom property offset is invalid")
        return semantic.custom_list(args["ref"], limit_arg(args), offset)
    if command == "driver.blender.semantic.custom.get":
        if set(args) != {"ref", "key"}:
            raise CommandError("InvalidArgument", "Custom property read requires ref and key")
        return semantic.custom_get(args["ref"], args["key"])
    if command == "driver.blender.semantic.custom.set":
        if set(args) - {"allow_shared"} != {"ref", "key", "value"}:
            raise CommandError("InvalidArgument", "Custom property write requires ref, key and value")
        return semantic.custom_set(args["ref"], args["key"], args["value"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.custom.remove":
        if set(args) - {"allow_shared"} != {"ref", "key"}:
            raise CommandError("InvalidArgument", "Custom property removal requires ref and key")
        return semantic.custom_remove(args["ref"], args["key"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.asset.load":
        if set(args) != {"root", "path", "name"}:
            raise CommandError("InvalidArgument", "Asset load requires root, path and name")
        return semantic.asset_load(args["root"], args["path"], args["name"])
    if command == "driver.blender.image.pack":
        if set(args) - {"allow_shared"} != {"image_ref"}:
            raise CommandError("InvalidArgument", "Image pack requires image_ref")
        return semantic.image_pack(args["image_ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.object.create":
        if not set(args).issubset({"name", "data_ref", "collection_ref"}) or "name" not in args:
            raise CommandError("InvalidArgument", "Semantic Object create requires name")
        return semantic.object_create(args["name"], args.get("data_ref"), args.get("collection_ref"))
    if command == "driver.blender.semantic.datablock.create":
        if not set(args).issubset({"root", "name", "kind"}) or not {"root", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Datablock create requires root and name")
        return semantic.datablock_create(args["root"], args["name"], args.get("kind"))
    if command == "driver.blender.semantic.datablock.copy":
        if set(args) != {"ref", "name"}:
            raise CommandError("InvalidArgument", "Datablock copy requires ref and name")
        return semantic.datablock_copy(args["ref"], args["name"])
    if command == "driver.blender.semantic.datablock.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Datablock remove requires ref")
        return semantic.datablock_remove(args["ref"])
    if command == "driver.blender.semantic.relation.link":
        if set(args) - {"allow_shared"} != {"ref", "property", "target_ref"}:
            raise CommandError("InvalidArgument", "Semantic relation link requires ref, property and target_ref")
        return semantic.relation_link(args["ref"], args["property"], args["target_ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.relation.unlink":
        if set(args) - {"allow_shared"} != {"ref", "property", "target_ref"}:
            raise CommandError("InvalidArgument", "Semantic relation unlink requires ref, property and target_ref")
        return semantic.relation_unlink(args["ref"], args["property"], args["target_ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.relation.set":
        if set(args) - {"allow_shared"} != {"ref", "property", "target_ref"}:
            raise CommandError("InvalidArgument", "Semantic relation write requires ref, property and target_ref")
        return semantic.relation_set(args["ref"], args["property"], args["target_ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.relation.single_user":
        if set(args) - {"allow_shared"} != {"ref", "property", "name"}:
            raise CommandError("InvalidArgument", "Single user requires ref, property and name")
        return semantic.relation_single_user(args["ref"], args["property"], args["name"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.mesh.summary":
        if set(args) != {"mesh_ref"}:
            raise CommandError("InvalidArgument", "Mesh summary requires mesh_ref")
        return semantic.mesh_summary(args["mesh_ref"])
    if command == "driver.blender.mesh.audit":
        if "mesh_ref" not in args or set(args) - {"mesh_ref", "tolerance"}:
            raise CommandError("InvalidArgument", "Mesh audit requires mesh_ref")
        return inspection.mesh_audit(**args)
    if command == "driver.blender.mesh.geometry.read":
        if not {"mesh_ref", "domain"} <= set(args) or set(args) - {"mesh_ref", "domain", "offset", "limit"}:
            raise CommandError("InvalidArgument", "Mesh geometry read requires mesh_ref and domain")
        return inspection.mesh_geometry_read(**args)
    if command == "driver.blender.object.distance":
        if not {"a_ref", "b_ref"} <= set(args) or set(args) - {"a_ref", "b_ref", "tolerance", "base_shape"}:
            raise CommandError("InvalidArgument", "Object distance requires a_ref and b_ref")
        return inspection.object_distance(**args)
    if command == "driver.blender.mesh.geometry.initialize":
        if set(args) != {"mesh_ref", "vertices", "edges", "faces"}:
            raise CommandError("InvalidArgument", "Mesh geometry initialize requires mesh_ref, vertices, edges and faces")
        return semantic.mesh_geometry_initialize(args["mesh_ref"], args["vertices"], args["edges"], args["faces"])
    if command == "driver.blender.mesh.geometry.replace":
        if set(args) != {"mesh_ref", "vertices", "edges", "faces"}:
            raise CommandError("InvalidArgument", "Mesh geometry replace requires mesh_ref, vertices, edges and faces")
        return semantic.mesh_geometry_replace(args["mesh_ref"], args["vertices"], args["edges"], args["faces"])
    if command == "driver.blender.mesh.attribute.add":
        if set(args) != {"mesh_ref", "name", "data_type", "domain"}:
            raise CommandError("InvalidArgument", "Mesh attribute add requires mesh_ref, name, data_type and domain")
        return semantic.mesh_attribute_add(args["mesh_ref"], args["name"], args["data_type"], args["domain"])
    if command == "driver.blender.mesh.attribute.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Mesh attribute remove requires ref")
        return semantic.mesh_attribute_remove(args["ref"])
    if command == "driver.blender.mesh.uv_layer.add":
        if not set(args).issubset({"mesh_ref", "name", "do_init"}) or not {"mesh_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "UV layer add requires mesh_ref and name")
        return semantic.mesh_uv_layer_add(args["mesh_ref"], args["name"], args.get("do_init", True))
    if command == "driver.blender.mesh.uv_layer.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "UV layer remove requires ref")
        return semantic.mesh_uv_layer_remove(args["ref"])
    if command == "driver.blender.vertex_group.add":
        if set(args) != {"object_ref", "name"}:
            raise CommandError("InvalidArgument", "Vertex-group add requires object_ref and name")
        return semantic.vertex_group_add(args["object_ref"], args["name"])
    if command == "driver.blender.vertex_group.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Vertex-group remove requires ref")
        return semantic.vertex_group_remove(args["ref"])
    if command == "driver.blender.vertex_group.weights.set":
        if not set(args).issubset({"ref", "indices", "weight", "mode"}) or not {"ref", "indices", "weight"}.issubset(args):
            raise CommandError("InvalidArgument", "Vertex-group weight set requires ref, indices and weight")
        return semantic.vertex_group_weights_set(args["ref"], args["indices"], args["weight"], args.get("mode", "REPLACE"))
    if command == "driver.blender.vertex_group.weights.remove":
        if set(args) != {"ref", "indices"}:
            raise CommandError("InvalidArgument", "Vertex-group weight remove requires ref and indices")
        return semantic.vertex_group_weights_remove(args["ref"], args["indices"])
    if command == "driver.blender.shape_key.add":
        if not set(args).issubset({"object_ref", "name", "from_mix"}) or not {"object_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Shape-key add requires object_ref and name")
        return semantic.shape_key_add(args["object_ref"], args["name"], args.get("from_mix", False))
    if command == "driver.blender.shape_key.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Shape-key remove requires ref")
        return semantic.shape_key_remove(args["ref"])
    if command == "driver.blender.curve.spline.add":
        if not set(args).issubset({"curve_ref", "type", "points"}) or not {"curve_ref", "type"}.issubset(args):
            raise CommandError("InvalidArgument", "Spline add requires curve_ref and type")
        return semantic.spline_add(args["curve_ref"], args["type"], args.get("points", 1))
    if command == "driver.blender.curve.spline.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Spline remove requires ref")
        return semantic.spline_remove(args["ref"])
    if command == "driver.blender.grease.layer.add":
        if not set(args).issubset({"grease_ref", "name", "set_active"}) or not {"grease_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Grease layer add requires grease_ref and name")
        return semantic.grease_layer_add(args["grease_ref"], args["name"], args.get("set_active", True))
    if command == "driver.blender.grease.layer.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Grease layer remove requires ref")
        return semantic.grease_layer_remove(args["ref"])
    if command == "driver.blender.grease.frame.add":
        if set(args) != {"layer_ref", "frame"}:
            raise CommandError("InvalidArgument", "Grease frame add requires layer_ref and frame")
        return semantic.grease_frame_add(args["layer_ref"], args["frame"])
    if command == "driver.blender.grease.frame.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Grease frame remove requires ref")
        return semantic.grease_frame_remove(args["ref"])
    if command == "driver.blender.grease.strokes.add":
        if set(args) != {"drawing_ref", "sizes"}:
            raise CommandError("InvalidArgument", "Grease strokes add requires drawing_ref and sizes")
        return semantic.grease_strokes_add(args["drawing_ref"], args["sizes"])
    if command == "driver.blender.grease.strokes.remove":
        if set(args) != {"drawing_ref", "indices"}:
            raise CommandError("InvalidArgument", "Grease strokes remove requires drawing_ref and indices")
        return semantic.grease_strokes_remove(args["drawing_ref"], args["indices"])
    if command == "driver.blender.grease.strokes.resize":
        if set(args) != {"drawing_ref", "sizes", "indices"}:
            raise CommandError("InvalidArgument", "Grease strokes resize requires drawing_ref, sizes and indices")
        return semantic.grease_strokes_resize(args["drawing_ref"], args["sizes"], args["indices"])
    if command == "driver.blender.hair_curves.add":
        if set(args) != {"curves_ref", "sizes"}:
            raise CommandError("InvalidArgument", "Curves add requires curves_ref and sizes")
        return semantic.hair_curves_add(args["curves_ref"], args["sizes"])
    if command == "driver.blender.hair_curves.remove":
        if set(args) != {"curves_ref", "indices"}:
            raise CommandError("InvalidArgument", "Curves remove requires curves_ref and indices")
        return semantic.hair_curves_remove(args["curves_ref"], args["indices"])
    if command == "driver.blender.hair_curves.resize":
        if set(args) != {"curves_ref", "sizes", "indices"}:
            raise CommandError("InvalidArgument", "Curves resize requires curves_ref, sizes and indices")
        return semantic.hair_curves_resize(args["curves_ref"], args["sizes"], args["indices"])
    if command == "driver.blender.hair_curves.reorder":
        if set(args) != {"curves_ref", "new_indices"}:
            raise CommandError("InvalidArgument", "Curves reorder requires curves_ref and new_indices")
        return semantic.hair_curves_reorder(args["curves_ref"], args["new_indices"])
    if command == "driver.blender.hair_curves.types.set":
        if set(args) != {"curves_ref", "type", "indices"}:
            raise CommandError("InvalidArgument", "Curves type set requires curves_ref, type and indices")
        return semantic.hair_curves_set_types(args["curves_ref"], args["type"], args["indices"])
    if command == "driver.blender.metaball.element.add":
        if not set(args).issubset({"metaball_ref", "type"}) or "metaball_ref" not in args:
            raise CommandError("InvalidArgument", "Metaball element add requires metaball_ref")
        return semantic.metaball_element_add(args["metaball_ref"], args.get("type", "BALL"))
    if command == "driver.blender.metaball.element.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Metaball element remove requires ref")
        return semantic.metaball_element_remove(args["ref"])
    if command == "driver.blender.armature.bone.add":
        if not set(args).issubset({"object_ref", "name", "head", "tail", "parent_name", "connected"}) or not {"object_ref", "name", "head", "tail"}.issubset(args):
            raise CommandError("InvalidArgument", "Bone add requires object_ref, name, head and tail")
        return semantic.armature_bone_add(args["object_ref"], args["name"], args["head"], args["tail"], args.get("parent_name"), args.get("connected", False))
    if command == "driver.blender.armature.bone.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Bone remove requires ref")
        return semantic.armature_bone_remove(args["ref"])
    if command == "driver.blender.armature.bone.parent.set":
        if not set(args).issubset({"ref", "parent_ref", "connected"}) or not {"ref", "parent_ref"}.issubset(args):
            raise CommandError("InvalidArgument", "Bone parent set requires ref and parent_ref")
        return semantic.armature_bone_parent_set(args["ref"], args["parent_ref"], args.get("connected", False))
    if command == "driver.blender.pose_constraint.add":
        if set(args) != {"pose_bone_ref", "name", "type"}:
            raise CommandError("InvalidArgument", "Pose constraint add requires pose_bone_ref, name and type")
        return semantic.pose_constraint_add(args["pose_bone_ref"], args["name"], args["type"])
    if command == "driver.blender.pose_constraint.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Pose constraint remove requires ref")
        return semantic.pose_constraint_remove(args["ref"])
    if command == "driver.blender.bone_collection.add":
        if not set(args).issubset({"armature_ref", "name", "parent_ref"}) or not {"armature_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Bone collection add requires armature_ref and name")
        return semantic.bone_collection_add(args["armature_ref"], args["name"], args.get("parent_ref"))
    if command == "driver.blender.bone_collection.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Bone collection remove requires ref")
        return semantic.bone_collection_remove(args["ref"])
    if command == "driver.blender.bone_collection.assign":
        if set(args) != {"collection_ref", "bone_ref"}:
            raise CommandError("InvalidArgument", "Bone collection assign requires collection_ref and bone_ref")
        return semantic.bone_collection_assign(args["collection_ref"], args["bone_ref"], True)
    if command == "driver.blender.bone_collection.unassign":
        if set(args) != {"collection_ref", "bone_ref"}:
            raise CommandError("InvalidArgument", "Bone collection unassign requires collection_ref and bone_ref")
        return semantic.bone_collection_assign(args["collection_ref"], args["bone_ref"], False)
    if command == "driver.blender.action.slot.add":
        if set(args) != {"action_ref", "id_type", "name"}:
            raise CommandError("InvalidArgument", "Action slot add requires action_ref, id_type and name")
        return semantic.action_slot_add(args["action_ref"], args["id_type"], args["name"])
    if command == "driver.blender.action.slot.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Action slot remove requires ref")
        return semantic.action_slot_remove(args["ref"])
    if command == "driver.blender.action.layer.add":
        if set(args) != {"action_ref", "name"}:
            raise CommandError("InvalidArgument", "Action layer add requires action_ref and name")
        return semantic.action_layer_add(args["action_ref"], args["name"])
    if command == "driver.blender.action.layer.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Action layer remove requires ref")
        return semantic.action_layer_remove(args["ref"])
    if command == "driver.blender.action.strip.add":
        if set(args) != {"layer_ref"}:
            raise CommandError("InvalidArgument", "Action strip add requires layer_ref")
        return semantic.action_strip_add(args["layer_ref"])
    if command == "driver.blender.action.strip.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Action strip remove requires ref")
        return semantic.action_strip_remove(args["ref"])
    if command == "driver.blender.action.channelbag.ensure":
        if set(args) != {"strip_ref", "slot_ref"}:
            raise CommandError("InvalidArgument", "Action channelbag ensure requires strip_ref and slot_ref")
        return semantic.action_channelbag_ensure(args["strip_ref"], args["slot_ref"])
    if command == "driver.blender.action.fcurve.ensure":
        if not set(args).issubset({"channelbag_ref", "data_path", "index", "group_name"}) or not {"channelbag_ref", "data_path"}.issubset(args):
            raise CommandError("InvalidArgument", "Action F-Curve ensure requires channelbag_ref and data_path")
        return semantic.action_fcurve_ensure(args["channelbag_ref"], args["data_path"], args.get("index", 0), args.get("group_name", ""))
    if command == "driver.blender.action.fcurve.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Action F-Curve remove requires ref")
        return semantic.action_fcurve_remove(args["ref"])
    if command == "driver.blender.nla.track.add":
        if not set(args).issubset({"owner_ref", "name", "previous_ref"}) or not {"owner_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "NLA track add requires owner_ref and name")
        return semantic.nla_track_add(args["owner_ref"], args["name"], args.get("previous_ref"))
    if command == "driver.blender.nla.track.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "NLA track remove requires ref")
        return semantic.nla_track_remove(args["ref"])
    if command == "driver.blender.nla.strip.add":
        if set(args) != {"track_ref", "name", "start", "action_ref"}:
            raise CommandError("InvalidArgument", "NLA strip add requires track_ref, name, start and action_ref")
        return semantic.nla_strip_add(args["track_ref"], args["name"], args["start"], args["action_ref"])
    if command == "driver.blender.nla.strip.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "NLA strip remove requires ref")
        return semantic.nla_strip_remove(args["ref"])
    if command == "driver.blender.fcurve.keyframe.add":
        if not set(args).issubset({"fcurve_ref", "frame", "value", "keyframe_type"}) or not {"fcurve_ref", "frame", "value"}.issubset(args):
            raise CommandError("InvalidArgument", "F-Curve keyframe add requires fcurve_ref, frame and value")
        return semantic.fcurve_keyframe_add(args["fcurve_ref"], args["frame"], args["value"], args.get("keyframe_type", "KEYFRAME"))
    if command == "driver.blender.fcurve.keyframe.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "F-Curve keyframe remove requires ref")
        return semantic.fcurve_keyframe_remove(args["ref"])
    if command == "driver.blender.fcurve.modifier.add":
        if set(args) != {"fcurve_ref", "type"}:
            raise CommandError("InvalidArgument", "F-Curve modifier add requires fcurve_ref and type")
        return semantic.fcurve_modifier_add(args["fcurve_ref"], args["type"])
    if command == "driver.blender.fcurve.modifier.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "F-Curve modifier remove requires ref")
        return semantic.fcurve_modifier_remove(args["ref"])
    if command == "driver.blender.scene.view_layer.add":
        if set(args) != {"scene_ref", "name"}:
            raise CommandError("InvalidArgument", "View-layer add requires scene_ref and name")
        return semantic.view_layer_add(args["scene_ref"], args["name"])
    if command == "driver.blender.scene.view_layer.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "View-layer remove requires ref")
        return semantic.view_layer_remove(args["ref"])
    if command == "driver.blender.scene.view_layer.move":
        if set(args) != {"ref", "to_index"}:
            raise CommandError("InvalidArgument", "View-layer move requires ref and to_index")
        return semantic.view_layer_move(args["ref"], args["to_index"])
    if command == "driver.blender.scene.marker.add":
        if set(args) != {"scene_ref", "name", "frame"}:
            raise CommandError("InvalidArgument", "Timeline-marker add requires scene_ref, name and frame")
        return semantic.timeline_marker_add(args["scene_ref"], args["name"], args["frame"])
    if command == "driver.blender.scene.marker.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Timeline-marker remove requires ref")
        return semantic.timeline_marker_remove(args["ref"])
    if command == "driver.blender.sequence.ensure":
        if set(args) != {"scene_ref"}:
            raise CommandError("InvalidArgument", "Sequence ensure requires scene_ref")
        return semantic.sequence_editor_ensure(args["scene_ref"])
    if command == "driver.blender.sequence.media.add":
        if not set(args).issubset({"scene_ref", "kind", "name", "path", "channel", "frame_start", "fit_method"}) or not {"scene_ref", "kind", "name", "path", "channel", "frame_start"}.issubset(args):
            raise CommandError("InvalidArgument", "Sequence media add requires scene_ref, kind, name, path, channel and frame_start")
        return semantic.sequence_media_add(args["scene_ref"], args["kind"], args["name"], args["path"], args["channel"], args["frame_start"], args.get("fit_method", "ORIGINAL"))
    if command == "driver.blender.sequence.datablock.add":
        if set(args) != {"scene_ref", "kind", "name", "source_ref", "channel", "frame_start"}:
            raise CommandError("InvalidArgument", "Sequence datablock add requires scene_ref, kind, name, source_ref, channel and frame_start")
        return semantic.sequence_datablock_add(args["scene_ref"], args["kind"], args["name"], args["source_ref"], args["channel"], args["frame_start"])
    if command == "driver.blender.sequence.meta.add":
        if set(args) != {"scene_ref", "name", "channel", "frame_start"}:
            raise CommandError("InvalidArgument", "Sequence meta add requires scene_ref, name, channel and frame_start")
        return semantic.sequence_meta_add(args["scene_ref"], args["name"], args["channel"], args["frame_start"])
    if command == "driver.blender.sequence.effect.add":
        if not set(args).issubset({"scene_ref", "name", "type", "channel", "frame_start", "frame_end", "input1_ref", "input2_ref"}) or not {"scene_ref", "name", "type", "channel", "frame_start"}.issubset(args):
            raise CommandError("InvalidArgument", "Sequence effect add requires scene_ref, name, type, channel and frame_start")
        return semantic.sequence_effect_add(args["scene_ref"], args["name"], args["type"], args["channel"], args["frame_start"], args.get("frame_end", 0), args.get("input1_ref"), args.get("input2_ref"))
    if command == "driver.blender.sequence.strip.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Sequence strip remove requires ref")
        return semantic.sequence_strip_remove(args["ref"])
    if command == "driver.blender.sequence.modifier.add":
        if set(args) != {"strip_ref", "name", "type"}:
            raise CommandError("InvalidArgument", "Sequence modifier add requires strip_ref, name and type")
        return semantic.sequence_modifier_add(args["strip_ref"], args["name"], args["type"])
    if command == "driver.blender.sequence.modifier.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Sequence modifier remove requires ref")
        return semantic.sequence_modifier_remove(args["ref"])
    if command == "driver.blender.mask.layer.add":
        if set(args) != {"mask_ref", "name"}:
            raise CommandError("InvalidArgument", "Mask layer add requires mask_ref and name")
        return semantic.mask_layer_add(args["mask_ref"], args["name"])
    if command == "driver.blender.mask.layer.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Mask layer remove requires ref")
        return semantic.mask_layer_remove(args["ref"])
    if command == "driver.blender.mask.spline.add":
        if not set(args).issubset({"layer_ref", "points"}) or "layer_ref" not in args:
            raise CommandError("InvalidArgument", "Mask spline add requires layer_ref")
        return semantic.mask_spline_add(args["layer_ref"], args.get("points", 1))
    if command == "driver.blender.mask.spline.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Mask spline remove requires ref")
        return semantic.mask_spline_remove(args["ref"])
    if command == "driver.blender.mask.points.add":
        if set(args) != {"spline_ref", "count"}:
            raise CommandError("InvalidArgument", "Mask points add requires spline_ref and count")
        return semantic.mask_points_add(args["spline_ref"], args["count"])
    if command == "driver.blender.mask.point.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Mask point remove requires ref")
        return semantic.mask_point_remove(args["ref"])
    if command == "driver.blender.tracking.object.add":
        if set(args) != {"tracking_ref", "name"}:
            raise CommandError("InvalidArgument", "Tracking object add requires tracking_ref and name")
        return semantic.tracking_object_add(args["tracking_ref"], args["name"])
    if command == "driver.blender.tracking.object.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Tracking object remove requires ref")
        return semantic.tracking_object_remove(args["ref"])
    if command == "driver.blender.tracking.track.add":
        if not set(args).issubset({"object_ref", "name", "frame", "co"}) or not {"object_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Tracking track add requires object_ref and name")
        return semantic.tracking_track_add(args["object_ref"], args["name"], args.get("frame", 1), args.get("co"))
    if command == "driver.blender.tracking.marker.add":
        if set(args) != {"track_ref", "frame", "co"}:
            raise CommandError("InvalidArgument", "Tracking marker add requires track_ref, frame and co")
        return semantic.tracking_marker_add(args["track_ref"], args["frame"], args["co"])
    if command == "driver.blender.tracking.marker.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Tracking marker remove requires ref")
        return semantic.tracking_marker_remove(args["ref"])
    if command == "driver.blender.modifier.add":
        if set(args) != {"object_ref", "name", "type"}:
            raise CommandError("InvalidArgument", "Modifier add requires object_ref, name and type")
        return semantic.modifier_add(args["object_ref"], args["name"], args["type"])
    if command == "driver.blender.modifier.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Modifier remove requires ref")
        return semantic.modifier_remove(args["ref"])
    if command == "driver.blender.constraint.add":
        if set(args) != {"object_ref", "name", "type"}:
            raise CommandError("InvalidArgument", "Constraint add requires object_ref, name and type")
        return semantic.constraint_add(args["object_ref"], args["name"], args["type"])
    if command == "driver.blender.constraint.remove":
        if set(args) != {"ref"}:
            raise CommandError("InvalidArgument", "Constraint remove requires ref")
        return semantic.constraint_remove(args["ref"])
    if command == "driver.blender.animation.keyframe.insert":
        if not set(args).issubset({"ref", "property", "frame", "index"}) or not {"ref", "property", "frame"}.issubset(args):
            raise CommandError("InvalidArgument", "Keyframe insert requires ref, property and frame")
        return semantic.keyframe_insert(args["ref"], args["property"], args["frame"], args.get("index", -1))
    if command == "driver.blender.animation.keyframe.delete":
        if not set(args).issubset({"ref", "property", "frame", "index"}) or not {"ref", "property", "frame"}.issubset(args):
            raise CommandError("InvalidArgument", "Keyframe delete requires ref, property and frame")
        return semantic.keyframe_delete(args["ref"], args["property"], args["frame"], args.get("index", -1))
    if command == "driver.blender.node.types":
        return semantic.node_types(args.get("query", ""), limit_arg(args))
    if command == "driver.blender.node.interface.socket.add":
        if not set(args).issubset({"interface_ref", "name", "in_out", "socket_type", "description", "parent_ref"}) or not {"interface_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Interface socket add requires interface_ref and name")
        return semantic.node_interface_socket_add(args["interface_ref"], args["name"], args.get("in_out", "INPUT"), args.get("socket_type", "DEFAULT"), args.get("description", ""), args.get("parent_ref"))
    if command == "driver.blender.node.interface.panel.add":
        if not set(args).issubset({"interface_ref", "name", "description", "default_closed"}) or not {"interface_ref", "name"}.issubset(args):
            raise CommandError("InvalidArgument", "Interface panel add requires interface_ref and name")
        return semantic.node_interface_panel_add(args["interface_ref"], args["name"], args.get("description", ""), args.get("default_closed", False))
    if command == "driver.blender.node.interface.item.remove":
        if not set(args).issubset({"ref", "move_content_to_parent"}) or "ref" not in args:
            raise CommandError("InvalidArgument", "Interface item remove requires ref")
        return semantic.node_interface_item_remove(args["ref"], args.get("move_content_to_parent", True))
    if command == "driver.blender.node.interface.item.move":
        if set(args) != {"ref", "to_position"}:
            raise CommandError("InvalidArgument", "Interface item move requires ref and to_position")
        return semantic.node_interface_item_move(args["ref"], args["to_position"])
    if command == "driver.blender.node.interface.item.move_to_parent":
        if set(args) != {"ref", "parent_ref", "to_position"}:
            raise CommandError("InvalidArgument", "Interface item reparent requires ref, parent_ref and to_position")
        return semantic.node_interface_item_move_to_parent(args["ref"], args["parent_ref"], args["to_position"])
    if command == "driver.blender.node.add":
        if not set(args).issubset({"tree_ref", "type", "name", "allow_shared"}) or not {"tree_ref", "type"}.issubset(args):
            raise CommandError("InvalidArgument", "Node add requires tree_ref and type")
        return semantic.node_add(args["tree_ref"], args["type"], args.get("name"), allow_shared=allow_shared_arg(args))
    if command == "driver.blender.node.remove":
        if set(args) - {"allow_shared"} != {"ref"}:
            raise CommandError("InvalidArgument", "Node remove requires ref")
        return semantic.node_remove(args["ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.node.link":
        if set(args) - {"allow_shared"} != {"tree_ref", "from_socket_ref", "to_socket_ref"}:
            raise CommandError("InvalidArgument", "Node link requires tree_ref and two socket refs")
        return semantic.node_link(args["tree_ref"], args["from_socket_ref"], args["to_socket_ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.node.unlink":
        if set(args) - {"allow_shared"} != {"ref"}:
            raise CommandError("InvalidArgument", "Node unlink requires ref")
        return semantic.node_unlink(args["ref"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.property.get":
        if set(args) != {"ref", "property"}:
            raise CommandError("InvalidArgument", "Semantic property read requires ref and property")
        return semantic.property_get(args["ref"], args["property"])
    if command == "driver.blender.semantic.property.set":
        if set(args) - {"allow_shared"} != {"ref", "property", "value"}:
            raise CommandError("InvalidArgument", "Semantic property write requires ref, property and value")
        return semantic.property_set(args["ref"], args["property"], args["value"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.semantic.property.reset":
        if set(args) - {"allow_shared"} != {"ref", "property"}:
            raise CommandError("InvalidArgument", "Semantic property reset requires ref and property")
        return semantic.property_reset(args["ref"], args["property"], allow_shared=allow_shared_arg(args))
    if command == "driver.blender.introspect.summary":
        if args:
            raise CommandError("InvalidArgument", "Summary accepts no arguments")
        return summary()
    if command == "driver.blender.introspect.operators":
        return search_operators(args)
    if command == "driver.blender.introspect.operator.describe":
        if set(args) != {"id"}:
            raise CommandError("InvalidArgument", "Operator description requires only id")
        return describe_operator(args["id"])
    if command == "driver.blender.introspect.types":
        return search_types(args)
    if command == "driver.blender.introspect.addons":
        return search_addons(args)
    if command.startswith("driver.blender."):
        _require_curated_write_allowed(command, args)
        data = commands("blender." + command[len("driver.blender."):], args)
        if command in {
            "driver.blender.object.create", "driver.blender.object.delete",
            "driver.blender.object.transform", "driver.blender.collection.create",
            "driver.blender.collection.link", "driver.blender.material.create",
            "driver.blender.material.assign", "driver.blender.render.settings",
            "driver.blender.file.open",
        }:
            semantic.changed()
        if command in {
            "driver.blender.file.open", "driver.blender.file.save",
            "driver.blender.file.save_current", "driver.blender.file.save_new",
        }:
            unsaved.settle(args["path"])
        if command == "driver.blender.file.open":
            newer = commands.recovery_copies(args["path"])
            if newer:
                data["recovery_copy"] = newer[0]
        return data
    raise CommandError("Unsupported", "Command is outside the Blender driver namespace")


class _PipeConnection:
    """One accepted Windows named-pipe instance with the socket calls the framing uses."""

    def __init__(self, handle):
        self.handle = handle

    def recv(self, size):
        try:
            data, _ = _winapi.ReadFile(self.handle, size)
        except BrokenPipeError:
            return b""
        return data

    def sendall(self, data):
        view = memoryview(data)
        while view:
            written, _ = _winapi.WriteFile(self.handle, bytes(view))
            view = view[written:]

    def __enter__(self):
        return self

    def __exit__(self, *_):
        # Closing the server end can discard bytes the runner has not read yet, so wait for
        # the runner to close its end after it has the whole response.
        try:
            while _winapi.ReadFile(self.handle, 1)[0]:
                pass
        except OSError:
            pass
        _winapi.CloseHandle(self.handle)
        return False


class _PipeListener:
    """Windows has no AF_UNIX in Blender's Python: serve a local named pipe instead.

    The next instance is always created before a connected one is served, so the name is never
    released for another process to take over between requests.
    """

    PIPE_REJECT_REMOTE_CLIENTS = 0x8
    ERROR_PIPE_CONNECTED = 535

    def __init__(self, name):
        self.name = name
        self.pending = self._instance(first=True)

    def _instance(self, first):
        flags = _winapi.PIPE_ACCESS_DUPLEX
        if first:
            flags |= _winapi.FILE_FLAG_FIRST_PIPE_INSTANCE
        return _winapi.CreateNamedPipe(
            self.name,
            flags,
            _winapi.PIPE_WAIT | self.PIPE_REJECT_REMOTE_CLIENTS,
            _winapi.PIPE_UNLIMITED_INSTANCES,
            MAX_FRAME,
            MAX_FRAME,
            _winapi.NMPWAIT_WAIT_FOREVER,
            _winapi.NULL,
        )

    def accept(self):
        handle = self.pending
        try:
            _winapi.ConnectNamedPipe(handle)
        except OSError as error:
            if getattr(error, "winerror", None) != self.ERROR_PIPE_CONNECTED:
                raise
        self.pending = self._instance(first=False)
        return _PipeConnection(handle), None


if os.name == "nt":
    import _winapi

    if not socket_path.startswith("\\\\.\\pipe\\LOCAL\\"):
        raise SystemExit(3)
    listener = _PipeListener(socket_path)
else:
    if os.path.exists(socket_path) or os.path.islink(socket_path):
        raise SystemExit(3)

    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(socket_path)
    os.chmod(socket_path, 0o600)
    listener.listen(4)


def run(request):
    if (
        not isinstance(request, dict)
        or set(request) != {"command", "args"}
    ):
        raise CommandError("InvalidArgument", "Malformed Blender driver frame")
    if request["command"] == "driver.blender._effect.call":
        # Driver-internal: what a plan replays is nobody's unsaved work, also when it is cut short.
        # What was unsaved before it, and is still open because the plan's file did not open, is.
        settled = unsaved.settled == semantic.generation
        try:
            return run(request["args"])
        finally:
            if settled:
                unsaved.settled = semantic.generation
    if request["command"] == "driver.blender._job.step":
        jobs.require(request["args"]["job"])
        with parts.running(jobs.command, jobs.args):
            return jobs.advance()
    # Whoever asks for something else no longer waits for the command that was running.
    stopped = jobs.stop()
    if request["command"] == "driver.blender._job.stop":
        return {"stopped": stopped}
    if request["command"] == "driver.blender._job.start":
        with parts.running(request["args"]["command"], request["args"]["args"]):
            return start_job(request["args"])
    with parts.running(request["command"], request["args"]):
        return dispatch(request["command"], request["args"])


while True:
    connection, _ = listener.accept()
    with connection:
        try:
            data = run(read_frame(connection))
            write_frame(connection, {"ok": True, "data": data})
        except (CommandError, SemanticError) as error:
            failure = {"code": error.code}
            shared = getattr(error, "shared", None)
            if isinstance(shared, dict):
                # Bounded structured detail; the driver validates it and writes the message.
                failure["shared"] = shared
            refusal = getattr(error, "file_refusal", None)
            if refusal is not None:
                failure["file"] = refusal
            write_frame(connection, {"ok": False, "error": failure})
        except Exception:
            # Blender raises RuntimeError when it cannot read or write a file, and the open scene is
            # still there. Whatever went wrong, ending this loop would close Blender and lose it.
            try:
                write_frame(connection, {"ok": False, "error": {"code": "BackendFailed"}})
            except Exception:
                pass
