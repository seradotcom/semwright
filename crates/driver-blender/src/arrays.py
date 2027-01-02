"""Large data in one call: numbers for a whole mesh or a whole movement.

The numbers come in the call when they are few, or from one NumPy .npy file of the workspace when they
are many. Such a file is read as plain numbers only; one that holds Python objects is refused.
"""
import os
import secrets
import stat

import numpy

from .semantic import (
    CURVE_ATTRIBUTE_LIMITS, GEOMETRY_STRUCTURE_ATTRIBUTES, MAX_NAME, SemanticError, _finite, _require_local, _text, require_own_data,
)

MAX_NUMBERS = 64_000_000
MAX_INLINE = 50_000
MAX_COORDINATE = 1_000_000.0
MAX_GROUPS = 1024
MAX_KEYS = 512
MAX_WEIGHTS = 16_000_000
# Attribute type: the RNA name of its numbers, how many each element has, and how they are kept.
ATTRIBUTES = {
    "FLOAT": ("value", 1, "float32"), "INT": ("value", 1, "int32"), "INT8": ("value", 1, "int32"),
    "BOOLEAN": ("value", 1, "bool"), "FLOAT2": ("vector", 2, "float32"), "FLOAT_VECTOR": ("vector", 3, "float32"),
    "FLOAT_COLOR": ("color", 4, "float32"), "BYTE_COLOR": ("color", 4, "float32"),
    "QUATERNION": ("value", 4, "float32"), "INT32_2D": ("value", 2, "int32"),
}
INTEGER_LIMITS = {"INT": (-2**31, 2**31 - 1), "INT32_2D": (-2**31, 2**31 - 1), "INT8": (-128, 127)}
DOMAINS = {"POINT": "vertices", "EDGE": "edges", "FACE": "polygons", "CORNER": "loops"}


def require_name(value, what, maximum=63):
    """A name that Blender keeps as it is: it cuts longer ones."""
    if not isinstance(value, str) or not value.strip() or len(value.encode()) > maximum or "\x00" in value:
        raise SemanticError("InvalidArgument", f"{what} name is invalid")
    return value


def require_names(values, what, maximum):
    if not isinstance(values, list) or not 1 <= len(values) <= maximum or len(set(map(str, values))) != len(values):
        raise SemanticError("InvalidArgument", f"{what} names must be a list without repetitions")
    return [require_name(value, what) for value in values]


def foreach_type(kind):
    return {"float32": numpy.float32, "int32": numpy.int32, "bool": numpy.bool_}[kind]


class Numbers:
    """Reads and writes the arrays of one workspace."""

    def __init__(self, semantic, workspace, publish):
        self.semantic = semantic
        self.workspace = workspace
        self.publish = publish

    def load(self, path=None, values=None):
        if (path is None) == (values is None):
            raise SemanticError("InvalidArgument", "Give either path or values")
        if values is not None:
            return self._inline(values)
        source, _size = self.semantic._asset_path(path, {".npy"})
        flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        try:
            with os.fdopen(os.open(source, flags), "rb") as stream:
                opened = os.fstat(stream.fileno())
                if not stat.S_ISREG(opened.st_mode) or opened.st_nlink != 1:
                    raise SemanticError("PolicyDenied", "Asset must be a single-link regular file")
                # The header says how much memory the array takes, so it is looked at first.
                version = numpy.lib.format.read_magic(stream)
                reader = {(1, 0): numpy.lib.format.read_array_header_1_0, (2, 0): numpy.lib.format.read_array_header_2_0}.get(version)
                if reader is None:
                    raise SemanticError("Unsupported", "The .npy file has an unknown version")
                shape, _order, kind = reader(stream)
                count = 1
                for length in shape:
                    count *= length
                if kind.hasobject or kind.kind not in "fiub" or kind.itemsize > 8:
                    raise SemanticError("Unsupported", "The .npy file must hold plain numbers")
                if not 1 <= len(shape) <= 3 or not 0 < count <= MAX_NUMBERS:
                    raise SemanticError("ResourceExhausted", "The .npy file is empty, has too many numbers or too many dimensions")
                if opened.st_size - stream.tell() != count * kind.itemsize:
                    raise SemanticError("InvalidArgument", "The .npy file is not as long as it says")
                stream.seek(0)
                return numpy.lib.format.read_array(stream, allow_pickle=False)
        except SemanticError:
            raise
        except OSError as error:
            raise SemanticError("BackendFailed", "The .npy file could not be read") from error
        except Exception as error:
            raise SemanticError("InvalidArgument", "The file is not a readable .npy array") from error

    @staticmethod
    def _inline(values):
        flat, pending = 0, [values]
        while pending:
            for item in pending.pop():
                if isinstance(item, list):
                    pending.append(item)
                elif not isinstance(item, bool) and not _finite(item):
                    raise SemanticError("InvalidArgument", "Values must be finite numbers")
                else:
                    flat += 1
                if flat > MAX_INLINE:
                    raise SemanticError("ResourceExhausted", "Too many values for one call; use a .npy file")
        try:
            array = numpy.array(values, dtype=numpy.float64)
        except ValueError as error:
            raise SemanticError("InvalidArgument", "Every row of values must be equally long") from error
        if not array.size or array.ndim > 3:
            raise SemanticError("InvalidArgument", "Values are empty or nested too deeply")
        return array

    def save(self, path, array):
        target = self.workspace.output(path, ".npy")
        if os.path.lexists(target):
            raise SemanticError("Conflict", "The file exists and this command does not replace files")
        temporary = os.path.join(os.path.dirname(target), f".semwright-array-{secrets.token_hex(8)}.npy")
        try:
            with open(temporary, "xb") as stream:
                numpy.lib.format.write_array(stream, array, allow_pickle=False)
            os.chmod(temporary, 0o600)
            try:
                self.publish(temporary, target)
            except FileExistsError as error:
                raise SemanticError("Conflict", "The file exists and this command does not replace files") from error
        finally:
            if os.path.lexists(temporary):
                os.unlink(temporary)
        return {"path": path, "shape": list(array.shape), "data_type": str(array.dtype)}


def shaped(array, shape, what):
    """The array in `shape`. One without the last dimensions is accepted when the count is the same."""
    if array.shape != shape and not (array.ndim == 1 and array.size == int(numpy.prod(shape))) and not (
        array.ndim == len(shape) + 1 and array.shape == shape + (1,)
    ):
        raise SemanticError("InvalidArgument", f"{what} must have the shape {list(shape)}, not {list(array.shape)}")
    return array.reshape(shape)


def numbers(array, low, high, what, kind=numpy.float32):
    """The array as `kind`, if everything in it is finite and inside the limits."""
    if array.dtype.kind == "f" and not numpy.isfinite(array).all():
        raise SemanticError("InvalidArgument", f"{what} must be finite")
    if array.dtype.kind != "b" and (array.min() < low or array.max() > high):
        raise SemanticError("InvalidArgument", f"{what} must be between {low:g} and {high:g}")
    return numpy.ascontiguousarray(array, dtype=kind)


def weights_of(item, names):
    """The weight of every vertex in each named vertex group."""
    columns = {item.vertex_groups[name].index: at for at, name in enumerate(names)}
    array = numpy.zeros((len(item.data.vertices), len(names)), dtype=numpy.float32)
    for vertex in item.data.vertices:
        for entry in vertex.groups:
            column = columns.get(entry.group)
            if column is not None:
                array[vertex.index, column] = entry.weight
    return array


class BulkMesh:
    def __init__(self, bpy, semantic, files):
        self.bpy = bpy
        self.semantic = semantic
        self.files = files

    def _mesh_object(self, reference, write=True, allow_shared=False):
        root, name, path, item = self.semantic._require_object(reference)
        if path or item.type != "MESH":
            raise SemanticError("InvalidArgument", "This needs a mesh Object")
        if write:
            _require_local(self.semantic, reference, object_data=True)
            require_own_data(self.semantic, item.data, allow_shared)
            if item.mode != "OBJECT":
                raise SemanticError("Conflict", "The Object is being edited")
        return root, name, item

    def attribute_write(self, mesh_ref, name, data_type=None, domain=None, path=None, values=None, allow_shared=False):
        semantic = self.semantic
        root, mesh_name, inner, mesh = semantic._require_mesh(mesh_ref)
        _require_local(semantic, mesh_ref)
        require_own_data(semantic, mesh, allow_shared)
        require_name(name, "Attribute", 67)
        if name.startswith(".") or name in GEOMETRY_STRUCTURE_ATTRIBUTES or name in CURVE_ATTRIBUTE_LIMITS:
            raise SemanticError("PolicyDenied", "This attribute holds the mesh together and is not written directly")
        attribute = mesh.attributes.get(name)
        if name == "position" and mesh.shape_keys is not None:
            raise SemanticError("Conflict", "The Mesh has shape keys, which hold its points; use shape_key.write")
        if attribute is not None:
            if data_type not in (None, attribute.data_type) or domain not in (None, attribute.domain):
                raise SemanticError("Conflict", "The attribute exists with another type or domain")
            data_type, domain = attribute.data_type, attribute.domain
        if data_type not in ATTRIBUTES or domain not in DOMAINS:
            raise SemanticError("InvalidArgument", "A new attribute needs a supported data_type and domain")
        field, width, kind = ATTRIBUTES[data_type]
        count = len(getattr(mesh, DOMAINS[domain]))
        array = shaped(self.files.load(path, values), (count, width) if width > 1 else (count,), "Values")
        if kind == "bool":
            array = numbers(array, 0, 1, "Values", numpy.bool_)
        elif kind == "int32":
            low, high = INTEGER_LIMITS[data_type]
            if array.dtype.kind == "f" and not (numpy.isfinite(array).all() and (array == numpy.rint(array)).all()):
                raise SemanticError("InvalidArgument", "Values must be whole numbers")
            if name == "material_index":
                low, high = 0, 32767
            array = numbers(array, low, high, "Values", numpy.int32)
        else:
            limit = MAX_COORDINATE if name == "position" else 1e9
            array = numbers(array, -limit, limit, "Values")
        created = attribute is None
        if created:
            attribute = mesh.attributes.new(name=name, type=data_type, domain=domain)
            if attribute is None or attribute.name != name:
                if attribute is not None:
                    mesh.attributes.remove(attribute)
                raise SemanticError("Conflict", "Blender did not keep the attribute name")
        attribute.data.foreach_set(field, array.ravel())
        mesh.update()
        semantic.changed()
        index = list(mesh.attributes).index(mesh.attributes[name])
        return {
            "ref": semantic._ref(root, mesh_name, inner + [["c", "attributes", index]]), "name": name,
            "data_type": data_type, "domain": domain, "elements": count, "created": created,
            "changed": True, "generation": semantic.generation,
        }

    def materials_set(self, mesh_ref, material_refs, allow_shared=False):
        """Which material each slot has. Faces choose their slot in the attribute `material_index`."""
        bpy, semantic = self.bpy, self.semantic
        root, name, inner, mesh = semantic._require_mesh(mesh_ref)
        _require_local(semantic, mesh_ref)
        require_own_data(semantic, mesh, allow_shared)
        if not isinstance(material_refs, list) or not 1 <= len(material_refs) <= 64:
            raise SemanticError("InvalidArgument", "Name between 1 and 64 materials")
        materials = []
        for reference in material_refs:
            _root, _name, path, item = semantic._resolve(reference)
            if path or not isinstance(item, bpy.types.Material) or item.is_grease_pencil:
                raise SemanticError("InvalidArgument", "Only materials for meshes go in the slots of a mesh")
            materials.append(item)
        slots = mesh.materials
        for at, item in enumerate(materials):
            if at < len(slots):
                slots[at] = item
            else:
                slots.append(item)
        # From the last one, so that no face changes its slot.
        while len(slots) > len(materials):
            slots.pop(index=len(slots) - 1)
        mesh.update()
        semantic.changed()
        return {
            "ref": semantic._ref(root, name, inner), "materials": [_text(item.name, MAX_NAME) for item in slots],
            "changed": True, "generation": semantic.generation,
        }

    def weights_write(self, object_ref, groups, path=None, values=None, normalize=False, allow_shared=False):
        """Generator; see jobs.py. One step for each group."""
        semantic = self.semantic
        root, name, item = self._mesh_object(object_ref, allow_shared=allow_shared)
        groups = require_names(groups, "Vertex-group", MAX_GROUPS)
        count = len(item.data.vertices)
        array = shaped(self.files.load(path, values), (count, len(groups)), "Weights")
        array = numbers(array, 0.0, 1.0, "Weights").copy()
        if numpy.count_nonzero(array) > MAX_WEIGHTS:
            raise SemanticError("ResourceExhausted", "Too many weights")
        if normalize:
            total = array.sum(axis=1, keepdims=True)
            numpy.divide(array, total, out=array, where=total > 0)
        created = [group for group in groups if item.vertex_groups.get(group) is None]
        everything = list(range(count))
        held = [group for group in groups if group not in created]
        before = weights_of(item, held) if held else None
        written, finished = [], False
        try:
            for column, group_name in enumerate(groups):
                group = item.vertex_groups.get(group_name)
                if group is None:
                    group = item.vertex_groups.new(name=group_name)
                written.append(group_name)
                self._put(group, array[:, column], everything)
                yield column + 1, len(groups)
            finished = True
        finally:
            if not finished:
                for column, group_name in enumerate(held):
                    if group_name in written:
                        self._put(item.vertex_groups[group_name], before[:, column], everything)
                for group_name in created:
                    group = item.vertex_groups.get(group_name)
                    if group is not None:
                        item.vertex_groups.remove(group)
        item.data.update()
        semantic.changed()
        return {
            "ref": semantic._ref(root, name), "groups": len(groups), "created": len(created), "vertices": count,
            "weights": int(numpy.count_nonzero(array)),
            "without_weight": int(count - numpy.count_nonzero(array.any(axis=1))),
            "changed": True, "generation": semantic.generation,
        }

    @staticmethod
    def _put(group, weights, everything):
        group.remove(everything)
        held = numpy.flatnonzero(weights)
        if not held.size:
            return
        # Vertices with the same weight go in one call, which is most of them on a stiff part.
        order = held[numpy.argsort(weights[held], kind="stable")]
        sorted_weights = weights[order]
        starts = numpy.flatnonzero(numpy.diff(sorted_weights, prepend=-1.0))
        for start, end in zip(starts, [*starts[1:], len(order)]):
            group.add(order[start:end].tolist(), float(sorted_weights[start]), "REPLACE")

    def shape_keys_write(self, object_ref, names, path=None, values=None, mode="OFFSETS", allow_shared=False):
        """Generator; see jobs.py. One step for each shape key."""
        semantic = self.semantic
        root, name, item = self._mesh_object(object_ref, allow_shared=allow_shared)
        names = require_names(names, "Shape-key", MAX_KEYS)
        if mode not in {"OFFSETS", "POSITIONS"}:
            raise SemanticError("InvalidArgument", "mode must be OFFSETS or POSITIONS")
        mesh, count = item.data, len(item.data.vertices)
        if not count:
            raise SemanticError("Conflict", "The Mesh has no vertices")
        array = self.files.load(path, values)
        if len(names) == 1 and array.shape == (count, 3):
            array = array[None]
        array = shaped(array, (len(names), count, 3), "Shape keys")
        array = numbers(array, -MAX_COORDINATE, MAX_COORDINATE, "Shape keys")
        keys = mesh.shape_keys
        if keys is not None and not keys.use_relative:
            raise SemanticError("Unsupported", "The shape keys of this Mesh follow each other in time")
        started = keys is None
        if started:
            item.shape_key_add(name="Basis", from_mix=False)
            keys = mesh.shape_keys
        reference = keys.reference_key
        finished, made, before = False, [], {}
        try:
            if reference.name in names:
                raise SemanticError("Conflict", "The first shape key is the shape the others start from")
            basis = numpy.empty(count * 3, dtype=numpy.float32)
            reference.data.foreach_get("co", basis)
            for index, key_name in enumerate(names):
                key = keys.key_blocks.get(key_name)
                if key is None:
                    key = item.shape_key_add(name=key_name, from_mix=False)
                    key.value = 0.0
                    made.append(key_name)
                    if key.name != key_name:
                        made[-1] = key.name
                        raise SemanticError("Conflict", "Blender did not keep the shape key name")
                else:
                    before[key_name] = numpy.empty(count * 3, dtype=numpy.float32)
                    key.data.foreach_get("co", before[key_name])
                points = array[index].ravel()
                key.data.foreach_set("co", basis + points if mode == "OFFSETS" else points)
                yield index + 1, len(names)
            finished = True
        finally:
            if not finished:
                for key_name, points in before.items():
                    keys.key_blocks[key_name].data.foreach_set("co", points)
                for key_name in made:
                    item.shape_key_remove(keys.key_blocks[key_name])
                if started:
                    item.shape_key_clear()
        mesh.update()
        semantic.changed()
        return {
            "ref": semantic._ref(root, name), "shape_keys": len(names), "created": len(made), "vertices": count,
            "changed": True, "generation": semantic.generation,
        }

    def read(self, object_ref, kind, path, names=None):
        _root, _name, item = self._mesh_object(object_ref, write=False)
        mesh, count = item.data, len(item.data.vertices)
        if kind == "ATTRIBUTE":
            if names is None or len(require_names(names, "Attribute", 1)) != 1:
                raise SemanticError("InvalidArgument", "Name the attribute to read")
            attribute = mesh.attributes.get(names[0])
            if attribute is None:
                raise SemanticError("NotFound", "The Mesh has no attribute with this name")
            if attribute.data_type not in ATTRIBUTES:
                raise SemanticError("Unsupported", "This type of attribute is not read")
            field, width, form = ATTRIBUTES[attribute.data_type]
            length = len(attribute.data)
            array = numpy.empty(length * width, dtype=foreach_type(form))
            attribute.data.foreach_get(field, array)
            array = array.reshape((length, width) if width > 1 else (length,))
        elif kind == "WEIGHTS":
            held = [group.name for group in item.vertex_groups]
            names = held[:MAX_GROUPS] if names is None else require_names(names, "Vertex-group", MAX_GROUPS)
            if not names:
                raise SemanticError("NotFound", "The Object has no vertex groups")
            if set(names) - set(held):
                raise SemanticError("NotFound", "The Object has no vertex group with this name")
            if count * len(names) > MAX_NUMBERS:
                raise SemanticError("ResourceExhausted", "Too many weights for one file; name fewer groups")
            array = weights_of(item, names)
        elif kind == "SHAPE_KEYS":
            keys = mesh.shape_keys
            if keys is None or len(keys.key_blocks) < 2:
                raise SemanticError("NotFound", "The Mesh has no shape keys")
            held = [key.name for key in keys.key_blocks if key != keys.reference_key]
            names = held[:MAX_KEYS] if names is None else require_names(names, "Shape-key", MAX_KEYS)
            if set(names) - set(held):
                raise SemanticError("NotFound", "The Mesh has no shape key with this name")
            if count * 3 * len(names) > MAX_NUMBERS:
                raise SemanticError("ResourceExhausted", "Too many points for one file; name fewer shape keys")
            basis = numpy.empty(count * 3, dtype=numpy.float32)
            keys.reference_key.data.foreach_get("co", basis)
            array = numpy.empty((len(names), count * 3), dtype=numpy.float32)
            for at, key_name in enumerate(names):
                keys.key_blocks[key_name].data.foreach_get("co", array[at])
            array = (array - basis).reshape(len(names), count, 3)
        else:
            raise SemanticError("InvalidArgument", "kind must be ATTRIBUTE, WEIGHTS or SHAPE_KEYS")
        saved = self.files.save(path, array)
        return {**saved, "kind": kind, "names": [_text(name, MAX_NAME) for name in names], "changed": True}
