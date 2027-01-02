"""Bring a whole model or a recorded movement into the open document from one workspace file.

The importers that come with Blender do the reading. They get a private copy of the file, alone in
its folder. A GLB or an .obj cannot make Blender open another file: one is refused, the other loses the
lines that ask for it. An .fbx can name a picture by its path; the sandbox decides what Blender can
open, and no such picture stays in the document. What is too large is refused before it is
read where the format says so, and right after where it does not. An import that fails leaves nothing.
"""
import hashlib
import io
import json
import math
import os
import re
import secrets
import shutil
import stat
import struct

from .semantic import (
    MAX_DECODED_IMAGE, MAX_NAME, SemanticError, _decoded_size, _finite, _require_few_texts, _text,
)

MAX_FILE = 512 * 1024 * 1024
# The size of these is only known once they are read.
MAX_UNDECLARED_FILE = 256 * 1024 * 1024
MAX_GLB_JSON = 64 * 1024 * 1024
MAX_VERTICES = 4_000_000
MAX_ELEMENTS = 64_000_000
MAX_NODES = 16_384
MAX_IMAGES = 256
MAX_PIXEL_BYTES = 2 * 1024 * 1024 * 1024
LISTED = 128
FORMATS = {".glb", ".fbx", ".obj", ".ply", ".stl", ".bvh"}
# A line of an .obj that asks for a file with materials. Blender skips spaces before it, and a backslash
# at the end of a line joins it to the next one.
MATERIAL_FILE = re.compile(rb"^[\x00-\x09\x0b-\x20\\]*mtllib", re.MULTILINE)


def _too_large(what):
    return SemanticError("ResourceExhausted", f"The model has too many {what}")


def _glb_document(data):
    """The JSON part and the binary part of a GLB, as positions in the file."""
    if len(data) < 20 or data[:4] != b"glTF":
        raise SemanticError("InvalidArgument", "The file is not a GLB")
    version, length, json_length, json_kind = struct.unpack_from("<IIII", data, 4)
    if version != 2 or length > len(data) or json_kind != 0x4E4F534A or 20 + json_length > length:
        raise SemanticError("InvalidArgument", "The file is not a complete GLB 2")
    if json_length > MAX_GLB_JSON:
        raise _too_large("parts")
    try:
        document = json.loads(bytes(data[20:20 + json_length]))
    except (ValueError, RecursionError) as error:
        raise SemanticError("InvalidArgument", "The GLB describes itself in a way that cannot be read") from error
    if not isinstance(document, dict):
        raise SemanticError("InvalidArgument", "The GLB describes itself in a way that cannot be read")
    at, binary = 20 + json_length, b""
    if at + 8 <= length:
        size, kind = struct.unpack_from("<II", data, at)
        if kind == 0x004E4942 and at + 8 + size <= length:
            binary = memoryview(data)[at + 8:at + 8 + size]
    return document, binary


def _check_picture(data):
    _require_few_texts(io.BytesIO(data))
    try:
        size = _decoded_size(data)
    except (struct.error, ValueError, LookupError) as error:
        raise SemanticError("Unsupported", "The model has a picture that is damaged or of an unknown kind") from error
    if size > MAX_DECODED_IMAGE:
        raise SemanticError("ResourceExhausted", "The model has a picture with too many pixels")
    return size


def check_glb(data):
    """Refuse a GLB that reaches outside itself or declares more than fits."""
    document, binary = _glb_document(data)
    try:
        for kind in ("buffers", "images"):
            if any("uri" in item and not str(item["uri"]).startswith("data:") for item in document.get(kind, ())):
                raise SemanticError("Unsupported", "The GLB needs other files. Export it with everything inside")
        accessors = document.get("accessors", [])
        counts = [item["count"] for item in accessors]
        if any(type(count) is not int or count < 0 for count in counts) or sum(counts) > MAX_ELEMENTS:
            raise _too_large("numbers")
        vertices = 0
        for mesh in document.get("meshes", ()):
            for primitive in mesh["primitives"]:
                position = primitive.get("attributes", {}).get("POSITION")
                vertices += 0 if position is None else counts[position]
        if vertices > MAX_VERTICES:
            raise _too_large("vertices")
        parts = 0
        for node in document.get("nodes", ()):
            # Blender makes an Object of each instance.
            instances = node.get("extensions", {}).get("EXT_mesh_gpu_instancing", {}).get("attributes", {})
            parts += 1 + max((counts[item] for item in instances.values()), default=0)
        if parts > MAX_NODES:
            raise _too_large("parts")
        images = document.get("images", ())
        if len(images) > MAX_IMAGES:
            raise _too_large("pictures")
        pixels = 0
        for image in images:
            if "bufferView" not in image:
                continue
            view = document["bufferViews"][image["bufferView"]]
            start, size = view.get("byteOffset", 0), view["byteLength"]
            if view.get("buffer", 0) != 0 or start < 0 or size < 0 or start + size > len(binary):
                raise ValueError("picture outside the file")
            pixels += _check_picture(bytes(binary[start:start + size]))
        if pixels > MAX_PIXEL_BYTES:
            raise _too_large("pixels")
    except SemanticError:
        raise
    except (KeyError, IndexError, TypeError, ValueError, AttributeError) as error:
        raise SemanticError("InvalidArgument", "The GLB describes itself in a way that cannot be read") from error


class ModelImport:
    def __init__(self, bpy, semantic, private):
        self.bpy = bpy
        self.semantic = semantic
        self.private = private

    def _copy(self, relative, folder):
        """A private copy of the file under a fixed name, its digest and its size."""
        source, size = self.semantic._asset_path(relative, FORMATS)
        kind = source.suffix.casefold()
        limit = MAX_FILE if kind == ".glb" else MAX_UNDECLARED_FILE
        if not 0 < size <= limit:
            raise SemanticError("ResourceExhausted", "The model file is empty or too large")
        target = os.path.join(folder, "model" + kind)
        digest, copied = hashlib.sha256(), 0
        try:
            # The file can be another one by now, so what was opened is checked again.
            flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
            with os.fdopen(os.open(source, flags), "rb") as stream, open(target, "xb") as copy:
                opened = os.fstat(stream.fileno())
                if not stat.S_ISREG(opened.st_mode) or opened.st_nlink != 1:
                    raise SemanticError("PolicyDenied", "Asset must be a single-link regular file")
                while block := stream.read(1 << 20):
                    copied += len(block)
                    if copied > limit:
                        raise SemanticError("ResourceExhausted", "The model file is too large")
                    digest.update(block)
                    copy.write(block)
        except OSError as error:
            raise SemanticError("BackendFailed", "The model file could not be read") from error
        if kind == ".glb":
            with open(target, "rb") as stream:
                check_glb(stream.read())
        left_out = self._without_material_files(target) if kind == ".obj" else 0
        return target, kind, digest.hexdigest(), copied, left_out

    @staticmethod
    def _without_material_files(target):
        """Turn the lines that ask for a file with materials into comments. How many there were."""
        with open(target, "r+b") as stream:
            text, count = MATERIAL_FILE.subn(b"#", stream.read())
            if count:
                stream.seek(0)
                stream.write(text)
                stream.truncate()
        return count

    def _read(self, path, kind, scale):
        ops = self.bpy.ops
        if kind == ".glb":
            # A longer bone than the file says only looks better in an editor; the guess keeps the
            # names, the places and the turns of the file.
            result = ops.import_scene.gltf(
                filepath=path, import_pack_images=True, disable_bone_shape=True, import_scene_extras=False,
                import_select_created_objects=False, import_scene_as_collection=False,
            )
        elif kind == ".fbx" and hasattr(self.bpy.types, "WM_OT_fbx_import"):
            result = ops.wm.fbx_import(filepath=path, global_scale=scale, validate_meshes=True, use_custom_props=False)
        elif kind == ".fbx":
            result = ops.import_scene.fbx(filepath=path, global_scale=scale, use_image_search=False, use_custom_props=False)
        elif kind == ".obj":
            result = ops.wm.obj_import(filepath=path, global_scale=scale, validate_meshes=True, import_vertex_groups=True)
        elif kind == ".ply":
            result = ops.wm.ply_import(filepath=path, global_scale=scale, import_colors="SRGB", import_attributes=True)
        elif kind == ".stl":
            result = ops.wm.stl_import(filepath=path, global_scale=scale, use_mesh_validate=True)
        else:
            result = ops.import_anim.bvh(
                filepath=path, target="ARMATURE", global_scale=scale, frame_start=1, use_fps_scale=True,
                rotate_mode="QUATERNION", update_scene_fps=False, update_scene_duration=False,
            )
        if "FINISHED" not in result:
            raise SemanticError("Unsupported", "Blender could not read the model file")

    def _held(self):
        return set(self.bpy.data.user_map())

    def _drop_outside_pictures(self, new):
        """Remove the pictures that are not inside the file, and check those that are."""
        dropped = 0
        for image in [item for item in new if isinstance(item, self.bpy.types.Image)]:
            packed = [item.packed_file for item in image.packed_files if item.packed_file is not None]
            # A movie, a numbered sequence and a picture in tiles have sources of their own, and one
            # that is packed in part still reads the rest.
            whole = len(packed) >= (len(image.tiles) if image.source == "TILED" else 1)
            if not whole and (image.filepath_raw or image.source not in {"GENERATED", "VIEWER"}):
                new.discard(image)
                self.bpy.data.images.remove(image)
                dropped += 1
                continue
            for item in packed:
                _check_picture(item.data)
        return dropped

    def _gather(self, new, name):
        """Put every new Object into one new collection, and nowhere else."""
        bpy, types = self.bpy, self.bpy.types
        collection = bpy.data.collections.new(name)
        if collection.name != name:
            bpy.data.collections.remove(collection)
            raise SemanticError("Conflict", "Blender rewrote the requested collection name")
        bpy.context.scene.collection.children.link(collection)
        objects = [item for item in new if isinstance(item, types.Object)]
        for item in objects:
            for holder in item.users_collection:
                holder.objects.unlink(item)
            collection.objects.link(item)
        for item in [item for item in new if isinstance(item, types.Collection)]:
            new.discard(item)
            bpy.data.collections.remove(item)
        new.add(collection)
        return collection, objects

    def import_model(self, path, collection, scale=1.0):
        """Generator; see jobs.py. The importer itself is one step."""
        bpy, semantic = self.bpy, self.semantic
        if not isinstance(collection, str) or not collection.strip() or len(collection.encode()) > 63 or "\x00" in collection:
            raise SemanticError("InvalidArgument", "Collection name is invalid")
        if bpy.data.collections.get(collection) is not None:
            raise SemanticError("Conflict", "Collection name already exists")
        if not _finite(scale) or not 1e-4 <= float(scale) <= 1e4:
            raise SemanticError("InvalidArgument", "Scale is out of range")
        if bpy.context.mode != "OBJECT":
            raise SemanticError("Conflict", "A model is imported in object mode")
        scene, layer = bpy.context.scene, bpy.context.view_layer
        kept = {key: getattr(scene, key) for key in ("frame_start", "frame_end", "frame_current", "world", "camera")}
        rate = (scene.render.fps, scene.render.fps_base)
        selected, active = list(bpy.context.selected_objects), layer.objects.active
        # The folder it is in belongs to this session alone. `mkdtemp` would close this one on Windows
        # to everybody but the account, and so to the sandbox itself.
        folder = os.path.join(self.private, f"import-{secrets.token_hex(8)}")
        os.mkdir(folder)
        before, done = self._held(), False
        try:
            source, kind, digest, size, left_out = self._copy(path, folder)
            if kind == ".glb" and float(scale) != 1.0:
                raise SemanticError("InvalidArgument", "A GLB is always in meters; scale applies to the other formats")
            yield 1, 3
            try:
                self._read(source, kind, float(scale))
            except SemanticError:
                raise
            except Exception as error:
                raise SemanticError("Unsupported", "Blender could not read the model file") from error
            yield 2, 3
            new = self._held() - before
            dropped = self._drop_outside_pictures(new)
            holder, objects = self._gather(new, collection)
            if not objects:
                raise SemanticError("Unsupported", "The file has nothing to show")
            meshes = [item for item in new if isinstance(item, bpy.types.Mesh)]
            if sum(len(mesh.vertices) for mesh in meshes) > MAX_VERTICES:
                raise _too_large("vertices")
            for mesh in meshes:
                mesh.validate()
            # Blender does not save what nothing uses, such as the second movement of a character.
            for item in new:
                if isinstance(item, bpy.types.Action):
                    item.use_fake_user = True
            result = self._describe(new, holder, objects)
            result.update({
                "path": path, "format": kind[1:], "bytes": size, "sha256": digest, "dropped_textures": dropped,
                "dropped_material_files": left_out,
            })
            done = True
        finally:
            shutil.rmtree(folder, ignore_errors=True)
            if not done:
                self._remove(self._held() - before)
            for key, value in kept.items():
                if getattr(scene, key) != value:
                    setattr(scene, key, value)
            scene.render.fps, scene.render.fps_base = rate
            for item in list(bpy.context.selected_objects):
                item.select_set(False)
            for item in selected:
                item.select_set(True)
            layer.objects.active = active
        semantic.changed()
        # References hold the revision, so they are made after the last change.
        result["collection_ref"] = semantic._ref("collections", holder.name)
        for root, rows in (("objects", result["objects"]), ("actions", result["actions"])):
            for row in rows:
                row["ref"] = semantic._ref(root, row["name"])
        result.update({"changed": True, "generation": semantic.generation})
        return result

    def _remove(self, items):
        if items:
            self.bpy.data.batch_remove(items)

    def _describe(self, new, holder, objects):
        bpy, types = self.bpy, self.bpy.types
        bpy.context.view_layer.update()
        low, high = [math.inf] * 3, [-math.inf] * 3
        for item in objects:
            if item.type not in {"MESH", "CURVE", "ARMATURE"}:
                continue
            matrix = item.matrix_world
            for x, y, z in item.bound_box:
                for axis in range(3):
                    row = matrix[axis]
                    value = row[0] * x + row[1] * y + row[2] * z + row[3]
                    low[axis], high[axis] = min(low[axis], value), max(high[axis], value)
        count = lambda kind: sum(isinstance(item, kind) for item in new)  # noqa: E731
        objects.sort(key=lambda item: (item.type != "ARMATURE", item.type != "MESH", item.name))
        actions = sorted((item for item in new if isinstance(item, types.Action)), key=lambda item: item.name)
        meshes = [item for item in new if isinstance(item, types.Mesh)]
        keys = [mesh.shape_keys for mesh in meshes if mesh.shape_keys is not None]
        finite = all(_finite(value) for value in low + high)
        return {
            "collection": holder.name,
            "objects": [{
                "name": _text(item.name, MAX_NAME), "type": item.type,
                "parent": _text(item.parent.name, MAX_NAME) if item.parent else None,
            } for item in objects[:LISTED]],
            "actions": [{
                "name": _text(item.name, MAX_NAME), "frame_start": round(item.frame_range[0], 4),
                "frame_end": round(item.frame_range[1], 4),
            } for item in actions[:LISTED]],
            "truncated": len(objects) > LISTED or len(actions) > LISTED,
            "counts": {
                "objects": len(objects), "meshes": len(meshes),
                "vertices": sum(len(mesh.vertices) for mesh in meshes),
                "faces": sum(len(mesh.polygons) for mesh in meshes),
                "materials": count(types.Material), "images": count(types.Image),
                "armatures": count(types.Armature),
                "bones": sum(len(item.bones) for item in new if isinstance(item, types.Armature)),
                "shape_keys": sum(len(key.key_blocks) for key in keys), "actions": len(actions),
                "cameras": count(types.Camera), "lights": count(types.Light),
            },
            "bounds": {"min": low, "max": high} if finite else None,
        }
