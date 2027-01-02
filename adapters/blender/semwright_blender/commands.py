"""Application-native commands. No eval, exec, arbitrary operators, or script arguments."""
import contextlib
import json
import hashlib
import struct
import tempfile
import os
import re
import secrets
import shutil
import stat
import time
from pathlib import Path

from .validation import CommandError, ensure_nodes, validate
from .export_scope import inspect_export_closure

SCHEMAS = json.loads(Path(__file__).with_name("commands.json").read_text())
# What Python must not release while Blender runs.
KEPT = []

# A list stops before the limits of one answer, 256 KiB and 16,384 JSON values.
MAX_LISTED_BYTES = 200_000
MAX_LISTED_VALUES = 16_000

# New files stop here, so that a disk one task keeps filling still has room for everybody's saves.
KEPT_FREE_BYTES = 2 << 30

# Copies of work that nobody saved go here, inside the workspace. Semwright never deletes one, so it
# writes no more of them once they take this much space.
RECOVERY_FOLDER = "semwright-recovery"
RECOVERY_BYTES = 2 << 30
RECOVERY_NAME = re.compile(r"(.+)-\d{8}-\d{6}Z-[0-9a-f]{4}\.blend", re.DOTALL)


def canonical_existing(path):
    """Canonical form of an existing path.

    Inside the Windows AppContainer sandbox the final-path query behind ``resolve`` needs the
    mount manager, which is denied. The Host already hands over canonical grant paths, so there
    the path itself is accepted when it exists and is not a reparse point.
    """
    try:
        return path.resolve(strict=True)
    except OSError:
        if os.name != "nt":
            raise
    if path.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise OSError("path is a reparse point")
    return path


def require_named(items, name):
    value = items.get(name)
    if value is None:
        raise CommandError("NotFound", "Named application object does not exist")
    return value


def require_new(items, name):
    if not name.strip() or items.get(name) is not None:
        raise CommandError("Conflict", "Name is empty or already exists; implicit suffixing is forbidden")


class Workspace:
    def __init__(self, root):
        root = Path(root)
        if not root.is_absolute():
            raise ValueError("Blender workspace must be an absolute directory")
        # The owner names the root once; keep its canonical form so later checks compare like
        # with like (macOS /var -> /private/var, Windows 8.3 short names).
        try:
            self.root = canonical_existing(root)
        except OSError:
            raise ValueError("Blender workspace must exist") from None
        if self.root.parent == self.root:
            raise ValueError("Blender workspace must not be a filesystem root")
        if not self.root.is_dir():
            raise ValueError("Blender workspace must exist")

    def path(self, relative, suffix, existing=False):
        # Workspace paths use "/" on every OS; backslashes and drive or stream colons are refused.
        if (not isinstance(relative, str) or not relative or any(c in relative for c in "\x00\\:")
                or relative.startswith("/") or any(p in ("", ".", "..") for p in relative.split("/"))):
            raise CommandError("PolicyDenied", "Path must be a clean relative workspace path")
        path = self.root.joinpath(relative)
        if path.suffix.lower() != suffix:
            raise CommandError("InvalidArgument", "Filename extension does not match the operation")
        current = self.root
        for segment in Path(relative).parts[:-1]:
            current = current / segment
            meta = current.lstat()
            if (not stat.S_ISDIR(meta.st_mode)
                    or getattr(meta, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
                raise CommandError("PolicyDenied", "Directory links and missing parents are not allowed")
        try:
            meta = path.lstat()
            if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1:
                raise CommandError("PolicyDenied", "Target must be a single-link regular file")
        except FileNotFoundError:
            if existing:
                raise CommandError("NotFound", "Input file does not exist")
        if canonical_existing(current) != current:
            raise CommandError("PolicyDenied", "Workspace path has changed")
        return str(path)

    def output(self, relative, suffix):
        """`path` for a command that writes. A new file is refused on a disk that is almost full; a
        save over a file is not."""
        path = self.path(relative, suffix)
        if not os.path.lexists(path):
            # A sandbox or a network drive may not say how much is left.
            with contextlib.suppress(OSError):
                if shutil.disk_usage(os.path.dirname(path)).free < KEPT_FREE_BYTES:
                    raise FileRefusal("disk_almost_full")
        return path


def object_info(obj):
    return {"name": obj.name, "type": obj.type, "location": list(obj.location),
            "rotation": list(obj.rotation_euler), "scale": list(obj.scale),
            "collections": [collection.name for collection in obj.users_collection],
            "materials": [slot.material.name for slot in list(getattr(obj, "material_slots", ()))[:256]
                          if slot.material is not None]}


def listed_objects(objects):
    """As many Objects as fit in one answer: Semwright refuses a longer one, and then none arrives."""
    listed, size, values = [], 0, 0
    for obj in list(objects)[:2000]:
        info = object_info(obj)
        size += len(json.dumps(info)) + 1
        values += 17 + len(info["collections"]) + len(info["materials"])
        if size > MAX_LISTED_BYTES or values > MAX_LISTED_VALUES:
            break
        listed.append(info)
    return listed


def assign_material(obj, material):
    """Put a material in the first slot of one Object, without repainting any other Object.

    A slot normally stores its material in the Object data. When other Objects use that data, or it
    is linked from another .blend file, the Object itself holds the material instead.
    """
    data = obj.data
    linked = data.library is not None
    shared = data.users - int(bool(data.use_fake_user)) > 1
    if obj.library is not None or (linked and not len(data.materials)):
        raise CommandError("PolicyDenied", "Semwright does not change data linked from another .blend file")
    if not len(data.materials):
        # Slots are counted in the Object data, so its other users get an empty slot and look the same.
        data.materials.append(None)
    slot = obj.material_slots[0]
    if linked or shared:
        slot.link = "OBJECT"
    slot.material = material
    if slot.material != material:
        raise CommandError("BackendFailed", "Blender did not keep the assigned material")


def file_digest(path):
    digest = hashlib.sha256()
    size = 0
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
            size += len(block)
    return digest.hexdigest(), size


def file_state(path):
    """Size and write time of a file, or None. Saving a file again changes at least one of them."""
    try:
        meta = os.stat(path)
    except OSError:
        return None
    return meta.st_mtime_ns, meta.st_size


class SeenFiles:
    """The state each .blend had when the open scene was read from it or saved to it.

    Another person or program can save the same file while a scene is open here. Comparing this
    state before a save keeps their work from being replaced unnoticed. Opening a file starts over:
    the new scene holds nothing of the files seen before it, so it must not replace them either.
    """

    def __init__(self, bpy):
        self.bpy = bpy
        self.states = {}
        self.written = {}
        # Whether the last file Blender was asked to open is the open one now; None: it did not say.
        self.loaded = None
        self.started = False
        self.handlers = getattr(bpy.app, "handlers", None)
        self.registered = []
        self.start()
        if self.handlers is None:
            return
        # A person can also open or save from Blender's own interface. The state is taken before
        # the load, so a save that lands while Blender reads the file is noticed later.
        pending = {}

        def before_load(path, *_):
            pending.clear()
            if path:
                pending[self.key(path)] = file_state(path)

        def after_load(path, *_):
            self.loaded = True
            self.states = dict(pending)
            pending.clear()

        def load_failed(path, *_):
            self.loaded = False

        def after_save(path, *_):
            if path:
                self.note(path)

        for name, handler in (("load_pre", before_load), ("load_post", after_load),
                              ("load_post_fail", load_failed), ("save_post", after_save)):
            handler = self.handlers.persistent(handler)
            getattr(self.handlers, name).append(handler)
            self.registered.append((name, handler))

    def start(self):
        """Note the file that is already open. Blender hides `bpy.data` while it enables an
        add-on, so the first command tries again."""
        if self.started:
            return
        path = getattr(self.bpy.data, "filepath", None)
        if path is None:
            return
        self.started = True
        if path and self.key(path) not in self.states:
            self.note(path)

    def forget(self, path):
        self.states.pop(self.key(path), None)

    @staticmethod
    def key(path):
        return os.path.normcase(os.path.realpath(path))

    def note(self, path, state=None):
        self.states[self.key(path)] = state or file_state(path)

    def opened(self, path, state):
        self.states = {self.key(path): state}

    def wrote(self, path):
        """Whether what is in `path` now is what this session put there."""
        state = file_state(path)
        return state is not None and self.written.get(self.key(path)) == state

    def refusal(self, path):
        """Why saving over `path` would replace work this session has not read, or None."""
        state = file_state(path)
        if state is None:
            return None
        known = self.states.get(self.key(path))
        if known is None:
            return "not_opened"
        return None if known == state else "changed_on_disk"

    def close(self):
        for name, handler in self.registered:
            installed = getattr(self.handlers, name)
            if handler in installed:
                installed.remove(handler)
        self.registered.clear()


# Names listed in one save report; the count is always complete.
MAX_REPORTED = 64
# Room for one list, in an answer that holds two and may take 256 KiB. The answer comes after the
# file was written, so one that is too long would tell of a failure that did not happen.
MAX_REPORTED_BYTES = 64 * 1024
# Kinds of data that are no content of a document: Blender writes them by rules of its own.
NOT_CONTENT = {"brushes", "libraries", "palettes", "screens", "window_managers", "workspaces"}
# Outside files are read up to this much in all, to tell a new picture from one written again as it
# was. Beyond it, the size and the write time decide.
READ_OUTSIDE = 64 << 20
# Kinds of data that can read a file outside the .blend.
WITH_FILES = ("cache_files", "fonts", "images", "libraries", "movieclips", "sounds", "volumes")


def outside_digest(path, size):
    """Digest of an outside file that had `size` bytes, or None. A document can name anything: a
    device that never ends, a pipe nobody writes to, a file that grows. So only a regular file is
    read, without waiting, and never past the size that was checked."""
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOCTTY", 0)
    with contextlib.suppress(OSError):
        if not stat.S_ISREG(os.stat(path).st_mode):
            return None
        with open(os.open(path, flags), "rb", buffering=0) as handle:
            meta = os.fstat(handle.fileno())
            if not stat.S_ISREG(meta.st_mode) or meta.st_size != size:
                return None
            digest, left = hashlib.sha256(), size
            while left:
                block = handle.read(min(left, 1 << 20))
                if not block:
                    return None
                digest.update(block)
                left -= len(block)
            return digest.hexdigest()
    return None


def listed(items):
    """The first items, as text that can be sent: a path can hold bytes that are not text."""
    shown, room = [], MAX_REPORTED_BYTES
    for item in items[:MAX_REPORTED]:
        item = {key: value.encode("utf-8", "replace").decode() for key, value in item.items()}
        room -= len(json.dumps(item))
        if room < 0:
            break
        shown.append(item)
    return {"count": len(items), "items": shown}


def left_out(bpy, path):
    """What is open and is not in the file that was just written. Blender leaves out data that
    nothing uses, such as a new material no object has yet, and says nothing about it."""
    missing = []
    with bpy.data.libraries.load(path, link=False) as (written, _wanted):
        for kind in dir(written):
            names = getattr(written, kind, None)
            if kind.startswith("_") or kind in NOT_CONTENT or not isinstance(names, list):
                continue
            kept = {str(name) for name in names}
            for item in getattr(bpy.data, kind, None) or ():
                # Linked data stays in its own file. Render results and viewers exist only while
                # Blender runs.
                if (item.library is None and item.name not in kept
                        and not getattr(item, "is_runtime_data", False)
                        and getattr(item, "source", None) != "VIEWER"):
                    missing.append({"type": kind, "name": item.name})
    return missing


class ExternalFiles:
    """The state of each file that the open document reads from outside, from the first time this
    session saw it. Someone can replace a picture while the work goes on: the document shows
    another one from then on, although nothing in it changed."""

    def __init__(self, bpy):
        self.bpy = bpy
        self.states = {}
        self.unread = READ_OUTSIDE

    def look(self, path):
        """Size and write time of the file, and its digest while there is room to read it."""
        state = file_state(path)
        digest = None
        if state and state[1] <= self.unread:
            self.unread -= state[1]
            digest = outside_digest(path, state[1])
        return state, digest

    def used(self):
        for kind in WITH_FILES:
            for item in getattr(self.bpy.data, kind, None) or ():
                path = getattr(item, "filepath", "")
                if (path and path != "<builtin>" and getattr(item, "packed_file", None) is None
                        and not len(getattr(item, "packed_files", ()))):
                    yield kind, item, self.bpy.path.abspath(path, library=getattr(item, "library", None))

    def note(self):
        """Remember the files that the document has started to use."""
        for _kind, _item, path in self.used():
            if path not in self.states:
                self.states[path] = self.look(path)

    def changed(self, settle=False):
        """Files that are not what this session saw first. `settle` takes them as they are now."""
        found = []
        for kind, item, path in self.used():
            if path not in self.states:
                self.states[path] = self.look(path)
            before, digest = self.states[path]
            now = file_state(path)
            if now == before:
                continue
            if now and before and digest and now[1] == before[1] and outside_digest(path, now[1]) == digest:
                self.states[path] = now, digest
            else:
                found.append({"type": kind, "name": item.name, "file": item.filepath[:512],
                              "change": "missing" if now is None else "replaced" if before else "appeared"})
            if settle:
                self.states[path] = self.look(path)
        return found


OPENED_WITH_PROBLEMS = (
    "The file is open, but Blender reported problems reading it. Something in it, or in a file it "
    "links to, may be missing or damaged. Look at what is there before saving over it, and tell the user"
)


class FileRefusal(CommandError):
    """Nothing was changed; `reason` is one of a few fixed words."""

    def __init__(self, reason):
        super().__init__("Conflict", {
            "changed_on_disk": "The file changed on disk after this session read it",
            "not_opened": "The file exists and is not the one open in this session",
            "exists": "The file exists and this command does not replace files it did not make",
            "not_written": "The file could not be written",
            "not_readable": "The file could not be read",
            "disk_almost_full": "The disk has too little space left for another file",
        }[reason])
        self.file_refusal = reason


def replace_with_backup(temporary, target, backups):
    """Put a finished save in place, keeping the replaced version the way Blender does (.blend1)."""
    if backups > 0 and os.path.lexists(target):
        for number in range(backups, 1, -1):
            if os.path.lexists(f"{target}{number - 1}"):
                os.replace(f"{target}{number - 1}", f"{target}{number}")
        os.replace(target, f"{target}1")
    try:
        os.replace(temporary, target)
    except OSError:
        if backups > 0 and not os.path.lexists(target) and os.path.lexists(f"{target}1"):
            os.replace(f"{target}1", target)
        raise


def publish_new(temporary, target):
    """Move a finished file into place without ever replacing an existing one."""
    if os.name == "nt":
        os.rename(temporary, target)  # Windows rename refuses an existing target.
        return
    try:
        os.link(temporary, target)  # link() refuses an existing target atomically.
    except FileExistsError:
        raise
    except OSError:
        # Some drives, such as exFAT ones, have no hard links. "x" refuses an existing target too.
        with open(temporary, "rb") as source, open(target, "xb") as copy:
            try:
                shutil.copyfileobj(source, copy)
            except BaseException:
                os.unlink(target)
                raise
        with contextlib.suppress(OSError):
            shutil.copystat(temporary, target)
    # The file is in place, whatever happens to its other name.
    with contextlib.suppress(OSError):
        os.unlink(temporary)


def _cycles_devices(preferences):
    devices = []
    for item in preferences.devices:
        if len(devices) == 64:
            raise CommandError("ResourceExhausted", "Cycles device list exceeds its bounded contract")
        devices.append(item)
    return devices


def _cycles_device_info(device):
    result = {"name": device.name, "type": device.type, "id": device.id}
    if result["type"] not in {"CPU", "CUDA", "OPTIX"}:
        raise CommandError("Unsupported", "Enabled Cycles device type is unsupported")
    for key in ("name", "id"):
        if not isinstance(result[key], str) or len(result[key]) > 256 or "\x00" in result[key]:
            raise CommandError("ResourceExhausted", "Cycles device identity exceeds its bounded contract")
    return result


EEVEE_IDENTIFIERS = ("BLENDER_EEVEE", "BLENDER_EEVEE_NEXT")


def render_engine_identifier(scene, engine):
    """Map either EEVEE spelling to the one this Blender build registers.

    Blender 4.2-4.5 calls EEVEE `BLENDER_EEVEE_NEXT`; Blender 5 renamed it back to `BLENDER_EEVEE`.
    """
    if engine not in EEVEE_IDENTIFIERS:
        return engine
    available = {item.identifier for item in scene.render.bl_rna.properties["engine"].enum_items}
    for candidate in (engine,) + EEVEE_IDENTIFIERS:
        if candidate in available:
            return candidate
    return engine


def configure_cycles(bpy, scene, device, backend):
    """Select finite process-local Cycles devices; never save global preferences."""
    if scene.render.engine != "CYCLES":
        raise CommandError("Unsupported", "Device selection is supported for Cycles only")
    if device == "CPU":
        if backend != "AUTO":
            raise CommandError("InvalidArgument", "CPU does not use a GPU backend")
        scene.cycles.device = "CPU"
        return {"device": "CPU", "backend": None, "devices": [], "fallback": None}
    addon = bpy.context.preferences.addons.get("cycles")
    preferences = addon.preferences if addon else None
    previous_backend = preferences.compute_device_type if preferences else None
    failures = []
    if preferences:
        # CUDA is the conservative automatic choice for NVIDIA, including GTX cards.
        for candidate in (["CUDA", "OPTIX"] if backend == "AUTO" else [backend]):
            try:
                preferences.compute_device_type = candidate
                preferences.refresh_devices()
                devices = _cycles_devices(preferences)
                gpus = [item for item in devices if item.type == candidate]
                if not gpus:
                    failures.append(candidate + ": no compatible GPU detected")
                    continue
                selected = [item for item in devices
                            if item.type == candidate or (device == "BOTH" and item.type == "CPU")]
                # Validate exact identities before changing enabled flags; never truncate IDs.
                for item in selected:
                    _cycles_device_info(item)
                for item in devices:
                    item.use = item in selected
                enabled = [item for item in devices if item.use]
                if enabled != selected or preferences.compute_device_type != candidate:
                    raise CommandError("BackendFailed", "Cycles device selection readback disagrees")
                scene.cycles.device = "GPU"
                return {"device": "BOTH" if device == "BOTH" else "GPU",
                        "backend": preferences.compute_device_type,
                        "devices": [_cycles_device_info(item) for item in enabled], "fallback": None}
            except CommandError:
                preferences.compute_device_type = previous_backend
                raise
            except (TypeError, ValueError, RuntimeError) as error:
                failures.append(candidate + ": " + str(error).replace("\x00", "")[:256])
        preferences.compute_device_type = previous_backend
    else:
        failures.append("Cycles preferences are unavailable")
    reason = "; ".join(failures)
    if device != "AUTO":
        raise CommandError("Unsupported", "Requested GPU is unavailable: " + reason)
    scene.cycles.device = "CPU"
    return {"device": "CPU", "backend": None, "devices": [], "fallback": reason}


class Commands:
    def __init__(self, bpy, workspace):
        self.bpy = bpy
        self.workspace = Workspace(workspace)
        self.seen = SeenFiles(bpy)
        self.external = ExternalFiles(bpy)
        self.rendered = {}  # The state of each picture this session rendered.

    def __call__(self, command, args):
        schema = SCHEMAS.get(command)
        if schema is None:
            raise CommandError("Unsupported", "Command is not in the Blender allowlist")
        validate(args, schema)
        self.seen.start()
        bpy = self.bpy
        data = bpy.data
        scene = bpy.context.scene
        if command == "blender.status":
            return {"connected": True, "version": list(bpy.app.version), "protocol": 1,
                    "arbitrary_python": False, "path_scope": "configured_workspace",
                    "filesystem_race_guarantee": "Blender path APIs are not fd-relative; trusted workspace required"}
        if command == "blender.scene.inspect":
            return {"name": scene.name, "frame": scene.frame_current, "object_count": len(scene.objects),
                    "camera": scene.camera.name if scene.camera else None, "engine": scene.render.engine,
                    "resolution": [scene.render.resolution_x, scene.render.resolution_y]}
        if command == "blender.object.list":
            listed = listed_objects(data.objects)
            return {"objects": listed, "truncated": len(data.objects) > len(listed)}
        if command == "blender.object.get":
            return {"object": object_info(require_named(data.objects, args["name"]))}
        if command == "blender.object.create":
            require_new(data.objects, args["name"])
            primitive = args["primitive"]
            selected = list(bpy.context.selected_objects)
            active = bpy.context.view_layer.objects.active
            try:
                for obj in selected:
                    obj.select_set(False)
                if primitive == "empty":
                    obj = data.objects.new(args["name"], None)
                    scene.collection.objects.link(obj)
                else:
                    operations = {"cube": bpy.ops.mesh.primitive_cube_add,
                                  "uv_sphere": bpy.ops.mesh.primitive_uv_sphere_add,
                                  "cylinder": bpy.ops.mesh.primitive_cylinder_add,
                                  "plane": bpy.ops.mesh.primitive_plane_add}
                    result = operations[primitive]()
                    if "FINISHED" not in result:
                        raise CommandError("Conflict", "Mesh operator requires object mode and a usable scene")
                    obj = bpy.context.active_object
                    obj.name = args["name"]
                obj.location = args.get("location", [0, 0, 0])
                return {"object": object_info(obj), "changed": True}
            finally:
                for item in list(bpy.context.selected_objects):
                    item.select_set(False)
                for item in selected:
                    if data.objects.get(item.name) is item:
                        item.select_set(True)
                if active is not None and data.objects.get(active.name) is active:
                    bpy.context.view_layer.objects.active = active
        if command == "blender.object.delete":
            obj = require_named(data.objects, args["name"])
            data.objects.remove(obj, do_unlink=True)
            return {"changed": True}
        if command == "blender.object.transform":
            obj = require_named(data.objects, args["name"])
            for field, attribute in (("location", "location"), ("rotation", "rotation_euler"), ("scale", "scale")):
                if field in args:
                    setattr(obj, attribute, args[field])
            return {"object": object_info(obj), "changed": True}
        if command == "blender.collection.list":
            return {"collections": [{"name": item.name, "objects": len(item.objects)} for item in list(data.collections)[:2000]]}
        if command == "blender.collection.create":
            require_new(data.collections, args["name"])
            collection = data.collections.new(args["name"])
            scene.collection.children.link(collection)
            return {"name": collection.name, "changed": True}
        if command == "blender.collection.link":
            obj = require_named(data.objects, args["object"])
            collection = require_named(data.collections, args["collection"])
            already = collection.objects.get(obj.name) is not None
            if not already:
                collection.objects.link(obj)
            return {"changed": not already}
        if command == "blender.material.list":
            return {"materials": [{"name": item.name, "color": list(item.diffuse_color),
                                    "roughness": item.roughness, "metallic": item.metallic}
                                   for item in list(data.materials)[:2000]]}
        if command == "blender.material.create":
            require_new(data.materials, args["name"])
            material = data.materials.new(args["name"])
            material.diffuse_color = args.get("color", [0.8, 0.8, 0.8, 1.0])
            material.roughness = args.get("roughness", 0.5)
            material.metallic = args.get("metallic", 0.0)
            ensure_nodes(material)
            shader = material.node_tree.nodes.get("Principled BSDF")
            if shader is not None:
                shader.inputs["Base Color"].default_value = material.diffuse_color
                shader.inputs["Roughness"].default_value = material.roughness
                shader.inputs["Metallic"].default_value = material.metallic
            return {"name": material.name, "changed": True}
        if command == "blender.material.assign":
            obj = require_named(data.objects, args["object"])
            material = require_named(data.materials, args["material"])
            if not hasattr(obj.data, "materials"):
                raise CommandError("Unsupported", "Object has no material slots")
            assign_material(obj, material)
            return {"changed": True}
        if command == "blender.render.settings":
            target_engine = render_engine_identifier(scene, args.get("engine", scene.render.engine))
            if ("device" in args or "backend" in args) and target_engine != "CYCLES":
                raise CommandError("Unsupported", "Device selection is supported for Cycles only")
            if args.get("device") == "CPU" and args.get("backend", "AUTO") != "AUTO":
                raise CommandError("InvalidArgument", "CPU does not use a GPU backend")
            if "width" in args:
                scene.render.resolution_x = args["width"]
            if "height" in args:
                scene.render.resolution_y = args["height"]
            scene.render.resolution_percentage = 100
            if "engine" in args:
                try:
                    scene.render.engine = render_engine_identifier(scene, args["engine"])
                except TypeError as error:
                    raise CommandError("Unsupported", "Requested render engine is absent") from error
            if "samples" in args:
                if scene.render.engine != "CYCLES":
                    raise CommandError("Unsupported", "Sample setting is supported for Cycles only")
                scene.cycles.samples = args["samples"]
            selection = {}
            if "device" in args or "backend" in args:
                selection = configure_cycles(bpy, scene, args.get("device", "GPU"), args.get("backend", "AUTO"))
            return {"changed": True, "engine": scene.render.engine, **selection}
        if command == "blender.render":
            return self.render(args)
        if command == "blender.export.glb":
            return self.export_glb(args)
        if command == "blender.file.save":
            return self.save(args)
        if command == "blender.file.save_new":
            return self.save_new(args)
        if command == "blender.file.save_current":
            return self.save_current(args)
        if command == "blender.file.inspect":
            target = self.workspace.path(args["path"], ".blend", existing=True)
            digest, size = file_digest(target)
            # Reading names through the library loader leaves the open scene untouched.
            with bpy.data.libraries.load(target, link=False) as (source, _destination):
                objects = [str(name) for name in list(source.objects)[:2000]]
                materials = [str(name) for name in list(source.materials)[:2000]]
            return {"path": args["path"], "bytes": size, "sha256": digest,
                    "objects": objects, "materials": materials}
        if command == "blender.file.open":
            target = self.workspace.path(args["path"], ".blend", existing=True)
            state = file_state(target)
            # Opening user-provided .blend files must not authorize embedded Python/driver scripts.
            # A save writes the windows that are open. Without its own, a file would lose its layout,
            # and at the next save every text, image or mask that only one of its editors was using.
            filepaths = getattr(getattr(bpy.context, "preferences", None), "filepaths", None)
            windows = getattr(filepaths, "use_load_ui", True)
            answer = {"changed": True, "path": args["path"], "use_scripts": False}
            self.seen.loaded = None
            try:
                result = bpy.ops.wm.open_mainfile(filepath=target, load_ui=windows, use_scripts=False)
                opened = "FINISHED" in result
            except RuntimeError as error:
                # Blender raises this for any problem it reports, also when it did open the file.
                if self.seen.loaded is False:
                    raise FileRefusal("not_readable") from error
                opened = self.seen.loaded
                answer["warning"] = OPENED_WITH_PROBLEMS
            if not opened:
                raise CommandError("BackendFailed", "Open did not finish")
            self.seen.opened(target, state)
            self.report_external(answer, settle=True)
            return answer
        raise CommandError("Unsupported", "Unimplemented host command")

    def _save_as_it_is(self, **arguments):
        """Save without working the scene out. Every operator called from Python does that first, and
        again at the end, for the view layer in use. A scene can be too heavy for it: Blender closes
        and takes the unsaved work along. Where there is a window, it has shown the scene already."""
        if not getattr(self.bpy.app, "background", False):
            return self.bpy.ops.wm.save_as_mainfile(**arguments)
        import _bpy
        if hasattr(_bpy.ops, "call"):
            return _bpy.ops.call("wm.save_as_mainfile", arguments)
        # Since Blender 5.1 it is part of the call itself. So the call gets the view layer of an
        # empty scene, which belongs to no document.
        holder = self.bpy.data.temp_data()
        with holder as apart:
            # Before 5.2.6, Blender hands this out without counting the reference.
            KEPT.append((holder, apart))
            scene = apart.scenes.new("Semwright")
            with self.bpy.context.temp_override(scene=scene, view_layer=scene.view_layers[0]):
                return self.bpy.ops.wm.save_as_mainfile(**arguments)

    def write_copy(self, path):
        """Write the scene to a file of our own. The open document keeps its name and its file."""
        try:
            result = self._save_as_it_is(filepath=path, check_existing=False, copy=True)
            if "FINISHED" not in result:
                raise CommandError("BackendFailed", "Save did not finish")
            os.chmod(path, 0o600)
        except RuntimeError as error:
            raise FileRefusal("not_written") from error
        finally:
            self.seen.forget(path)

    @contextlib.contextmanager
    def written_copy(self, target):
        """The scene saved under a temporary name next to `target`, removed if it is still there."""
        temporary = os.path.join(os.path.dirname(target), f".semwright-save-{secrets.token_hex(8)}.blend")
        try:
            self.write_copy(temporary)
            yield temporary
        finally:
            for leftover in (temporary, temporary + "1"):
                # What stays behind is a spare copy. It must not turn a finished save into a failure.
                with contextlib.suppress(OSError):
                    os.unlink(leftover)

    def report_external(self, answer, settle=False):
        """Add the outside files that changed during this session. Looking must not fail a command
        that did its work."""
        with contextlib.suppress(Exception):
            changed = self.external.changed(settle)
            if changed:
                answer["external_changed"] = listed(changed)

    def report_save(self, temporary):
        """What the person should know about the file in `temporary`, which is about to be theirs."""
        report = {}
        try:
            dropped = left_out(self.bpy, temporary)
            if dropped:
                report["dropped"] = listed(dropped)
        except Exception:
            report["dropped_unknown"] = True
        self.report_external(report)
        return report

    def check_replace(self, target, replace):
        """Refuse a save over work that this session has not read, unless it may replace it."""
        reason = None if replace else self.seen.refusal(target)
        if reason:
            raise FileRefusal(reason)

    def save(self, args, own_versions=True):
        target = self.workspace.output(args["path"], ".blend")
        replace = args.get("replace", False)
        self.check_replace(target, replace)
        filepaths = getattr(getattr(self.bpy.context, "preferences", None), "filepaths", None)
        backups = getattr(filepaths, "save_version", 0)
        if not own_versions:
            # Without a question before each save, the version from before the work has to stay: also
            # when Blender keeps none, and when two saves in a row would push it out. What this
            # session wrote itself is not worth a place among them.
            backups = 0 if self.seen.wrote(target) else max(1, backups)
        with self.written_copy(target) as temporary:
            report = self.report_save(temporary)
            # Writing a large scene takes a while; look again right before replacing the file.
            self.check_replace(target, replace)
            # Moving the file keeps this state. Reading it again afterwards could take a save that
            # someone else makes in that moment for ours.
            state = file_state(temporary)
            replace_with_backup(temporary, target, backups)
        self.seen.note(target, state)
        self.seen.written[self.seen.key(target)] = state
        return {"changed": True, "path": args["path"], "copy": True, **report}

    def save_current(self, args):
        """Like `save`, but only over a file the scene came from, so nobody else's work is at stake."""
        target = self.workspace.path(args["path"], ".blend")
        if not os.path.lexists(target):
            raise CommandError("NotFound", "File does not exist; save_new creates it")
        return self.save({"path": args["path"]}, own_versions=False)

    def save_new(self, args, kept_space=False):
        """`kept_space` lets this copy use the space that other new files leave free."""
        place = self.workspace.path if kept_space else self.workspace.output
        target = place(args["path"], ".blend")
        if os.path.lexists(target):
            raise FileRefusal("exists")
        with self.written_copy(target) as temporary:
            report = self.report_save(temporary)
            state = file_state(temporary)
            digest, size = file_digest(temporary)
            try:
                publish_new(temporary, target)
            except FileExistsError as error:
                raise FileRefusal("exists") from error
        self.seen.note(target, state)
        self.seen.written[self.seen.key(target)] = state
        return {"changed": True, "path": args["path"], "copy": True, "bytes": size, "sha256": digest,
                **report}

    def render(self, args):
        """One PNG of the scene. A picture this session rendered can be rendered again; any other
        file with that name stays as it is."""
        scene = self.bpy.context.scene
        target = self.workspace.output(args["path"], ".png")

        def check():
            state = file_state(target)
            if state is not None and state != self.rendered.get(target):
                raise FileRefusal("exists")
            return state

        check()
        temporary = os.path.join(os.path.dirname(target), f".semwright-render-{secrets.token_hex(8)}.png")
        previous_path = scene.render.filepath
        previous_format = scene.render.image_settings.file_format
        try:
            scene.render.filepath = temporary
            scene.render.image_settings.file_format = "PNG"
            result = self.bpy.ops.render.render(write_still=True)
            if "FINISHED" not in result:
                raise CommandError("BackendFailed", "Render did not finish")
            os.chmod(temporary, 0o600)
            state = file_state(temporary)
            # A render takes a while; look again right before the picture takes its place.
            if check():
                os.replace(temporary, target)
            else:
                try:
                    publish_new(temporary, target)
                except FileExistsError as error:
                    raise FileRefusal("exists") from error
            self.rendered[target] = state
            return {"changed": True, "path": args["path"], "format": "png"}
        finally:
            scene.render.filepath = previous_path
            scene.render.image_settings.file_format = previous_format
            with contextlib.suppress(FileNotFoundError):
                os.unlink(temporary)

    def keep_unsaved(self, path):
        """Save the open scene, which came from `path` if from any file, to the recovery folder."""
        folder = self.workspace.root / RECOVERY_FOLDER
        folder.mkdir(exist_ok=True)
        stem = self.recovery_stem(path or "untitled.blend")
        when = time.strftime("%Y%m%d-%H%M%SZ", time.gmtime())
        args = {"path": f"{RECOVERY_FOLDER}/{stem}-{when}-{secrets.token_hex(2)}.blend"}
        self.workspace.path(args["path"], ".blend")
        if self.recovery_full():
            raise CommandError("ResourceExhausted", "The recovery folder is full")
        # The copies belong in no Git history, and Godot must not import them.
        for name, text in ((".gitignore", "*\n"), (".gdignore", "")):
            with contextlib.suppress(FileExistsError), open(folder / name, "x") as marker:
                marker.write(text)
        return self.save_new(args, kept_space=True)["path"]

    @staticmethod
    def recovery_stem(path):
        """The start of the name of each copy of `path`. A copy of a copy starts like the first."""
        name = Path(path).name
        copied = RECOVERY_NAME.fullmatch(name)
        stem = copied.group(1) if copied else Path(name).stem
        return stem.encode()[:120].decode(errors="ignore")

    def recovery_full(self):
        """Whether the recovery folder takes no more copies."""
        used = 0
        with contextlib.suppress(OSError):
            for entry in os.scandir(self.workspace.root / RECOVERY_FOLDER):
                used += entry.stat(follow_symlinks=False).st_size
        return used >= RECOVERY_BYTES

    def recovery_copies(self, path=None):
        """The copies in the recovery folder, newest first. With `path`, those of a file with that
        name that are newer than it."""
        found = []
        with contextlib.suppress(OSError):
            for entry in os.scandir(self.workspace.root / RECOVERY_FOLDER):
                copied = RECOVERY_NAME.fullmatch(entry.name)
                if copied and (path is None or copied.group(1) == self.recovery_stem(path)):
                    found.append((entry.stat(follow_symlinks=False).st_mtime_ns, entry.name))
            if path is not None:
                saved = os.stat(self.workspace.root / path).st_mtime_ns
                found = [copy for copy in found if copy[0] > saved]
        return [f"{RECOVERY_FOLDER}/{name}" for _, name in sorted(found, reverse=True)]

    def export_glb(self, args):
        """One fixed exporter, a closed collection and a new atomic artifact."""
        bpy = self.bpy
        target = self.workspace.output(args["path"], ".glb")
        if os.path.lexists(target):
            raise FileRefusal("exists")
        collection = require_named(bpy.data.collections, args["collection"])
        objects = list(collection.all_objects)
        if not 1 <= len(objects) <= 2048:
            raise CommandError("InvalidArgument", "Collection must contain 1 to 2048 objects")
        names = {obj.name for obj in objects}
        for obj in objects:
            if obj.type not in {"MESH", "ARMATURE", "EMPTY"}:
                raise CommandError("Unsupported", "GLB collection accepts meshes, armatures and empties only")
            if obj.is_instancer:
                raise CommandError("Unsupported", "GLB collection must contain concrete objects, not instancers")
            if obj.parent is not None and obj.parent.name not in names:
                raise CommandError("Conflict", "Export collection must include object parents")
            for modifier in obj.modifiers:
                if modifier.type == "ARMATURE" and modifier.object is not None and modifier.object.name not in names:
                    raise CommandError("Conflict", "Export collection must include its armature dependencies")
        if bpy.context.mode != "OBJECT":
            raise CommandError("Conflict", "GLB export requires object mode")
        inspect_export_closure(bpy, self.workspace, collection, args.get("animations", True))
        selected = list(bpy.context.selected_objects)
        active = bpy.context.view_layer.objects.active
        scene = bpy.context.scene
        frame_current = scene.frame_current
        frame_subframe = scene.frame_subframe
        # The glTF exporter evaluates animated transforms while sampling.  Source RNA TRS can
        # legitimately differ from the value evaluated at the current frame (for example after
        # an explicit writer restored managed source state).  Preserve that source state rather
        # than assuming frame restoration alone is sufficient.
        source_transforms = [
            (
                obj,
                obj.rotation_mode,
                tuple(obj.location),
                tuple(obj.rotation_euler),
                tuple(obj.scale),
            )
            for obj in objects
        ]
        fd, temporary = tempfile.mkstemp(prefix=".semwright-export-", suffix=".glb", dir=os.path.dirname(target))
        os.close(fd)
        try:
            for obj in selected:
                obj.select_set(False)
            for obj in objects:
                obj.select_set(True)
            if {obj.name for obj in bpy.context.selected_objects} != names:
                raise CommandError("Conflict", "Collection includes objects unavailable in the active view layer")
            bpy.context.view_layer.objects.active = objects[0]
            result = bpy.ops.export_scene.gltf(
                filepath=temporary, check_existing=False, export_format="GLB",
                use_selection=True, export_extras=True, export_cameras=False,
                export_lights=False, export_animations=args.get("animations", True),
                export_animation_mode="ACTIONS", export_draco_mesh_compression_enable=False,
            )
            if "FINISHED" not in result:
                raise CommandError("BackendFailed", "GLB export did not finish")
            size = os.stat(temporary).st_size
            if not 12 <= size <= 268435456:
                raise CommandError("BackendFailed", "GLB export exceeds artifact budget or is empty")
            digest = hashlib.sha256()
            with open(temporary, "rb") as stream:
                header = stream.read(12)
                if struct.unpack("<4sII", header) != (b"glTF", 2, size):
                    raise CommandError("BackendFailed", "Exporter did not produce a GLB 2 artifact")
                digest.update(header)
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(block)
            self.workspace.path(args["path"], ".glb")
            os.chmod(temporary, 0o600)
            try:
                os.link(temporary, target)
            except FileExistsError as error:
                raise FileRefusal("exists") from error
            return {"changed": True, "path": args["path"], "format": "glb",
                    "sha256": digest.hexdigest(), "bytes": size, "objects": len(objects)}
        finally:
            if os.path.exists(temporary):
                os.unlink(temporary)
            for obj in list(bpy.context.selected_objects):
                obj.select_set(False)
            for obj in selected:
                if bpy.data.objects.get(obj.name) is obj:
                    obj.select_set(True)
            bpy.context.view_layer.objects.active = active
            # The glTF animation exporter samples multiple frames.  Its frame counter may
            # already equal the entry frame when it returns while evaluated object TRS still
            # reflects the last sampled action.  Always force one final evaluation at the
            # caller's exact frame/subframe; a numeric equality shortcut can leave a managed
            # object transform observably drifted after an otherwise read-only export.
            scene.frame_set(frame_current, subframe=frame_subframe)
            # frame_set intentionally flushes the exporter's sampled evaluation first.  Restore
            # the exact managed source TRS afterwards so export remains observationally read-only
            # even when source RNA did not equal the animation value at the entry frame.
            for obj, rotation_mode, location, rotation, scale in source_transforms:
                if bpy.data.objects.get(obj.name) is not obj:
                    continue
                obj.rotation_mode = rotation_mode
                obj.location = location
                obj.rotation_euler = rotation
                obj.scale = scale
