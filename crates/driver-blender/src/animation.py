"""Skeletons and movement in one call: build and bind a skeleton, write, bake, retarget and measure.

Every command that plays the scene puts the frame back where it was. Commands that write movement put
it in an Action of its own, so what an Object did before stays in the document.
"""
import math
from functools import partial

import numpy
from mathutils import Matrix, Quaternion, Vector
from mathutils.bvhtree import BVHTree

from .arrays import numbers, require_name, shaped, weights_of
from .semantic import MAX_ARRAY, MAX_NAME, SemanticError, _finite, _property_status, _require_local, _text, require_own_data

MAX_BONES = 1024
MAX_FRAMES = 20_000
MAX_CHANNELS = 4096
MAX_KEYS = 16_000_000
MAX_TIME = 1_000_000
MAX_MEASURED = 64
MAX_SERIES = 9_000
MAX_MEASURED_VERTICES = 250_000
ROTATIONS = {"rotation_quaternion", "rotation_euler", "rotation_axis_angle"}
# Everything a key holds, in the order in which Blender takes it: the kind of a handle before its place.
KEY_FIELDS = (
    ("handle_left_type", 1, numpy.int32), ("handle_right_type", 1, numpy.int32), ("interpolation", 1, numpy.int32),
    ("easing", 1, numpy.int32), ("type", 1, numpy.int32), ("amplitude", 1, numpy.float32), ("back", 1, numpy.float32),
    ("period", 1, numpy.float32), ("select_control_point", 1, numpy.bool_), ("select_left_handle", 1, numpy.bool_),
    ("select_right_handle", 1, numpy.bool_), ("co", 2, numpy.float32), ("handle_left", 2, numpy.float32),
    ("handle_right", 2, numpy.float32),
)
# What places an Object, apart from what it follows.
PLACE = ("location", "rotation_euler", "rotation_quaternion", "rotation_axis_angle", "scale")


def frame_range(start, end, step=1, maximum=MAX_FRAMES):
    if any(isinstance(value, bool) or not isinstance(value, int) for value in (start, end, step)):
        raise SemanticError("InvalidArgument", "Frames must be whole numbers")
    if not -MAX_TIME <= start <= end <= MAX_TIME or not 1 <= step <= MAX_TIME:
        raise SemanticError("InvalidArgument", "The frame range is not valid")
    frames = range(start, end + 1, step)
    if len(frames) > maximum:
        raise SemanticError("ResourceExhausted", f"Too many frames for one call; the most is {maximum}")
    return frames


def point(value, what):
    if not isinstance(value, list) or len(value) != 3 or any(not _finite(part) or abs(float(part)) > 1e6 for part in value):
        raise SemanticError("InvalidArgument", f"{what} must be three finite numbers")
    return Vector([float(part) for part in value])


class Playing:
    """Plays the scene frame by frame and leaves it at the frame where it was."""

    def __init__(self, bpy):
        self.bpy = bpy
        self.scene = bpy.context.scene

    def __enter__(self):
        self.frame = (self.scene.frame_current, self.scene.frame_subframe)
        return self

    def at(self, frame):
        self.scene.frame_set(frame)
        return self.bpy.context.evaluated_depsgraph_get()

    def __exit__(self, *_):
        self.scene.frame_set(self.frame[0], subframe=self.frame[1])
        return False


class Animation:
    def __init__(self, bpy, semantic, files):
        self.bpy = bpy
        self.semantic = semantic
        self.files = files

    # --- Skeletons -------------------------------------------------------------------------------

    def _armature(self, reference):
        root, name, path, item = self.semantic._require_object(reference)
        if path or item.type != "ARMATURE":
            raise SemanticError("InvalidArgument", "This needs an armature Object")
        return root, name, item

    def armature_build(self, name, bones, collection=None):
        bpy, semantic = self.bpy, self.semantic
        require_name(name, "Armature")
        if bpy.data.objects.get(name) is not None or bpy.data.armatures.get(name) is not None:
            raise SemanticError("Conflict", "An Object or an Armature with this name exists")
        holder = bpy.context.scene.collection
        if collection is not None:
            holder = bpy.data.collections.get((collection, None))
            if holder is None:
                raise SemanticError("NotFound", "Collection does not exist")
        if not isinstance(bones, list) or not 1 <= len(bones) <= MAX_BONES:
            raise SemanticError("InvalidArgument", "A skeleton has between 1 and 1024 bones")
        known = {}
        for bone in bones:
            bone_name = require_name(bone.get("name"), "Bone")
            head, tail = point(bone.get("head"), "Bone head"), point(bone.get("tail"), "Bone tail")
            parent, roll = bone.get("parent"), bone.get("roll", 0.0)
            if bone_name in known:
                raise SemanticError("Conflict", "Two bones have the same name")
            if (tail - head).length < 1e-5:
                raise SemanticError("InvalidArgument", "A bone needs a length")
            # A parent that comes first also keeps a bone from being above itself.
            if parent is not None and parent not in known:
                raise SemanticError("InvalidArgument", "A bone comes after its parent in the list")
            if not _finite(roll) or abs(float(roll)) > 1000:
                raise SemanticError("InvalidArgument", "Bone roll is invalid")
            if bone.get("connected", False) and (parent is None or (known[parent] - head).length > 1e-4):
                raise SemanticError("InvalidArgument", "A connected bone starts where its parent ends")
            known[bone_name] = tail
        data = bpy.data.armatures.new(name)
        item = None
        try:
            item = bpy.data.objects.new(name, data)
            if item.name != name or data.name != name:
                raise SemanticError("Conflict", "Blender did not keep the name")
            holder.objects.link(item)
            bpy.context.view_layer.update()
            if bpy.context.view_layer.objects.get(name) is None:
                raise SemanticError("Conflict", "The collection is not in the open view layer")

            def create(edit_bones):
                for bone in bones:
                    made = edit_bones.new(bone["name"])
                    made.head, made.tail = bone["head"], bone["tail"]
                    made.roll = float(bone.get("roll", 0.0))
                    made.use_deform = bool(bone.get("deform", True))
                    if bone.get("parent") is not None:
                        made.parent = edit_bones[bone["parent"]]
                        made.use_connect = bool(bone.get("connected", False))

            semantic._armature_edit(item, create)
            if [bone.name for bone in item.data.bones if bone.name not in known] or len(item.data.bones) != len(known):
                raise SemanticError("BackendFailed", "Blender did not keep every bone")
        except BaseException:
            if item is not None:
                bpy.data.objects.remove(item)
            bpy.data.armatures.remove(data)
            raise
        semantic.changed()
        return {
            "ref": semantic._ref("objects", name), "data_ref": semantic._ref("armatures", name),
            "bones": len(known), "changed": True, "generation": semantic.generation,
        }

    def armature_describe(self, armature_ref, offset=0, limit=64):
        root, name, item = self._armature(armature_ref)
        bones = item.data.bones
        page = list(bones)[offset:offset + limit]
        return {
            "ref": self.semantic._ref(root, name), "total": len(bones), "offset": offset,
            "truncated": offset + len(page) < len(bones),
            "world": [value for row in item.matrix_world for value in row],
            "bones": [{
                "name": _text(bone.name, MAX_NAME), "parent": _text(bone.parent.name, MAX_NAME) if bone.parent else None,
                "head": list(bone.head_local), "tail": list(bone.tail_local), "deform": bool(bone.use_deform),
                "connected": bool(bone.use_connect), "rotation_mode": item.pose.bones[bone.name].rotation_mode,
                "rest": [value for row in bone.matrix_local for value in row],
            } for bone in page],
        }

    def armature_bind(self, armature_ref, mesh_refs, method="AUTOMATIC", allow_shared=False):
        """Generator; see jobs.py. One step for each mesh."""
        bpy, semantic = self.bpy, self.semantic
        _root, _name, rig = self._armature(armature_ref)
        if method not in {"AUTOMATIC", "ENVELOPE", "KEEP_WEIGHTS"}:
            raise SemanticError("InvalidArgument", "Unknown way to bind")
        if not isinstance(mesh_refs, list) or not 1 <= len(mesh_refs) <= 64 or len(set(mesh_refs)) != len(mesh_refs):
            raise SemanticError("InvalidArgument", "Name between 1 and 64 different mesh Objects")
        deforming = [bone.name for bone in rig.data.bones if bone.use_deform]
        if not deforming:
            raise SemanticError("Conflict", "No bone of this skeleton moves a mesh")
        items = []
        for reference in mesh_refs:
            _require_local(semantic, reference, object_data=True)
            _mesh_root, _mesh_name, path, item = semantic._require_object(reference)
            if path or item.type != "MESH" or not len(item.data.vertices):
                raise SemanticError("InvalidArgument", "Only mesh Objects with vertices are bound")
            if any(modifier.type == "ARMATURE" for modifier in item.modifiers):
                raise SemanticError("Conflict", "A mesh already follows a skeleton; remove that modifier first")
            if item.parent is not None and item.parent != rig:
                raise SemanticError("Conflict", "A mesh already follows another Object")
            if method != "KEEP_WEIGHTS" and any(item.vertex_groups.get(bone) for bone in deforming):
                raise SemanticError("Conflict", "A mesh already has weights for these bones; remove them or use KEEP_WEIGHTS")
            # The weights are in the mesh. Without new ones only the Object changes.
            require_own_data(semantic, item.data, allow_shared or method == "KEEP_WEIGHTS")
            items.append(item)
        context = bpy.context
        if context.mode != "OBJECT" or rig.name not in context.view_layer.objects:
            raise SemanticError("Conflict", "The skeleton is not in the open view layer, or something is being edited")
        active, selected = context.view_layer.objects.active, list(context.selected_objects)
        pose = rig.data.pose_position
        rows, bound, finished = [], [], False
        try:
            # Weights are worked out from the shape the skeleton was made in.
            rig.data.pose_position = "REST"
            context.view_layer.update()
            for count, item in enumerate(items):
                place = self._place(item)
                bound.append((item, {group.name for group in item.vertex_groups}, item.vertex_groups.active_index, place))
                inverse = self._inverse(item, rig)
                if method == "KEEP_WEIGHTS":
                    item.modifiers.new("Armature", "ARMATURE").object = rig
                else:
                    for other in list(context.selected_objects):
                        other.select_set(False)
                    item.select_set(True)
                    rig.select_set(True)
                    context.view_layer.objects.active = rig
                    kind = "ARMATURE_AUTO" if method == "AUTOMATIC" else "ARMATURE_ENVELOPE"
                    if "FINISHED" not in bpy.ops.object.parent_set(type=kind, keep_transform=True):
                        raise SemanticError("Conflict", "Blender could not bind the mesh")
                    for modifier in item.modifiers:
                        if modifier.type == "ARMATURE":
                            modifier.use_vertex_groups, modifier.use_bone_envelopes = method == "AUTOMATIC", method == "ENVELOPE"
                self._put_place(item, {**place, "parent": rig, "parent_type": "OBJECT", "parent_bone": "", "matrix_parent_inverse": inverse})
                rows.append(self._bound(item, deforming, method))
                yield count + 1, len(items)
            finished = True
        finally:
            rig.data.pose_position = pose
            if not finished:
                for item, groups, active_group, place in bound:
                    for modifier in [one for one in item.modifiers if one.type == "ARMATURE"]:
                        item.modifiers.remove(modifier)
                    for group in [one for one in item.vertex_groups if one.name not in groups]:
                        item.vertex_groups.remove(group)
                    item.vertex_groups.active_index = active_group
                    self._put_place(item, place)
            for item in list(context.selected_objects):
                item.select_set(False)
            for item in selected:
                item.select_set(True)
            context.view_layer.objects.active = active
            context.view_layer.update()
        semantic.changed()
        for row in rows:
            row["ref"] = semantic._ref("objects", row["name"])
        return {"meshes": rows, "changed": True, "generation": semantic.generation}

    @staticmethod
    def _inverse(item, rig):
        """The parent inverse that keeps the Object where it is once it follows `rig` as a whole."""
        if item.parent is None:
            return rig.matrix_world.inverted_safe()
        if item.parent_type != "BONE":
            return item.matrix_parent_inverse.copy()
        return rig.matrix_world.inverted_safe() @ item.matrix_world @ item.matrix_basis.inverted_safe()

    @staticmethod
    def _place(item):
        """What an Object follows and its own place, as they are kept. Its world matrix is only their
        result: from that one Blender works out another place, without the shear."""
        return {
            "parent": item.parent, "parent_type": item.parent_type, "parent_bone": item.parent_bone,
            "matrix_parent_inverse": item.matrix_parent_inverse.copy(), **{key: tuple(getattr(item, key)) for key in PLACE},
        }

    @staticmethod
    def _put_place(item, place):
        for key, value in place.items():
            setattr(item, key, value)

    @staticmethod
    def _bound(item, deforming, method):
        count = len(item.data.vertices)
        row = {"name": _text(item.name, MAX_NAME), "vertices": count, "without_weight": None, "examples": []}
        if method != "ENVELOPE":
            held = [bone for bone in deforming if item.vertex_groups.get(bone)]
            moved = weights_of(item, held).any(axis=1) if held else numpy.zeros(count, dtype=bool)
            loose = numpy.flatnonzero(~moved)
            row.update({"without_weight": int(loose.size), "examples": loose[:16].tolist()})
        return row

    # --- Movement --------------------------------------------------------------------------------

    def _channel(self, item, channel):
        """(owner datablock, struct, path of the struct, property, indices) that one channel writes."""
        allowed = {"property", "index", "bone", "constraint", "shape_key", "data"}
        if not isinstance(channel, dict) or set(channel) - allowed:
            raise SemanticError("InvalidArgument", "A channel has an unknown part")
        quoted = self.bpy.utils.escape_identifier
        owner, struct, path = item, item, ""
        if "shape_key" in channel:
            keys = getattr(item.data, "shape_keys", None)
            struct = keys.key_blocks.get(channel["shape_key"]) if keys is not None else None
            if struct is None:
                raise SemanticError("NotFound", "The Object has no shape key with this name")
            owner, path = keys, f'key_blocks["{quoted(struct.name)}"]'
            prop_name = channel.get("property", "value")
        elif channel.get("data", False):
            if item.data is None:
                raise SemanticError("NotFound", "The Object has no data")
            owner = struct = item.data
            *steps, prop_name = str(channel.get("property", "")).split(".")
            for step in steps:
                prop = struct.bl_rna.properties.get(step)
                inner = getattr(struct, step, None) if prop is not None and prop.type == "POINTER" else None
                if inner is None or isinstance(inner, self.bpy.types.ID) or inner.id_data != owner:
                    raise SemanticError("NotFound", "The data of this Object has no such property")
                struct, path = inner, f"{path}.{step}" if path else step
        else:
            if "bone" in channel:
                struct = item.pose.bones.get(channel["bone"]) if item.pose is not None else None
                if struct is None:
                    raise SemanticError("NotFound", "The Object has no bone with this name")
                path = f'pose.bones["{quoted(struct.name)}"]'
            if "constraint" in channel:
                struct = struct.constraints.get(channel["constraint"])
                if struct is None:
                    raise SemanticError("NotFound", "There is no constraint with this name")
                path = f'{path}{"." if path else ""}constraints["{quoted(struct.name)}"]'
            prop_name = channel.get("property", "influence" if "constraint" in channel else "")
        prop = struct.bl_rna.properties.get(prop_name)
        if prop is None or _property_status(prop)[0] != "managed" or not prop.is_animatable or prop.type not in {"FLOAT", "INT", "BOOLEAN"}:
            raise SemanticError("Unsupported", "This property does not take keys")
        width = prop.array_length if prop.is_array else 0
        if width > MAX_ARRAY:
            raise SemanticError("Unsupported", "This property does not take keys")
        index = channel.get("index")
        if index is not None and (isinstance(index, bool) or not isinstance(index, int) or not 0 <= index < width):
            raise SemanticError("InvalidArgument", "The property has no such index")
        return owner, struct, path, prop_name, list(range(width)) if width and index is None else [index or 0]

    def write(self, object_ref, action, channels, frames, path=None, values=None, interpolation="LINEAR", keep_outside=False, allow_shared=False):
        """Generator; see jobs.py. One step for each channel."""
        root, name, inner, item = self.semantic._require_object(object_ref)
        if inner:
            raise SemanticError("InvalidArgument", "This needs an Object")
        if not isinstance(channels, list) or not 1 <= len(channels) <= MAX_CHANNELS:
            raise SemanticError("InvalidArgument", "Name between 1 and 4096 channels")
        targets = [self._channel(item, channel) for channel in channels]
        # A lens, a light or the shape keys of a mesh.
        require_own_data(self.semantic, item.data, allow_shared or all(target[0] == item for target in targets))
        width = sum(len(target[4]) for target in targets)
        if isinstance(frames, dict):
            array = self.files.load(path, values)
            count = len(array) if array.ndim == 2 else (array.size // width if array.size % width == 0 else 0)
            start, step = frames.get("start", 1), frames.get("step", 1)
            if any(not _finite(value) for value in (start, step)) or not 0.001 <= step <= MAX_TIME:
                raise SemanticError("InvalidArgument", "The frames are not valid")
            times = float(start) + float(step) * numpy.arange(count, dtype=numpy.float64)
        else:
            if not isinstance(frames, list) or not frames or any(not _finite(frame) for frame in frames):
                raise SemanticError("InvalidArgument", "The frames are not valid")
            times = numpy.array(frames, dtype=numpy.float64)
            array = self.files.load(path, values)
        if not 1 <= len(times) <= 1_000_000 or abs(times[0]) > MAX_TIME or abs(times[-1]) > MAX_TIME or (numpy.diff(times) <= 1e-3).any():
            raise SemanticError("InvalidArgument", "The frames must grow, and there must be one row of values for each")
        if len(times) * width > MAX_KEYS:
            raise SemanticError("ResourceExhausted", "Too many keys for one call")
        array = numbers(shaped(array, (len(times), width), "Values"), -1e9, 1e9, "Values", numpy.float64)
        result = yield from self._store(item, action, targets, times, array, interpolation, keep_outside)
        return {"ref": self.semantic._ref(root, name), **result}

    def _store(self, item, action_name, targets, times, array, interpolation="LINEAR", keep_outside=False):
        """Put rows of values for some channels into one Action, with a slot for each datablock."""
        bpy, semantic = self.bpy, self.semantic
        require_name(action_name, "Action")
        modes = bpy.types.Keyframe.bl_rna.properties["interpolation"].enum_items
        if interpolation not in {"CONSTANT", "LINEAR", "BEZIER"}:
            raise SemanticError("InvalidArgument", "Unknown interpolation")
        owners = list(dict.fromkeys(target[0] for target in targets))
        for owner in owners:
            if owner.library is not None:
                raise SemanticError("PolicyDenied", "Semwright does not change data linked from another .blend file")
            if owner.animation_data is not None and owner.animation_data.use_tweak_mode:
                raise SemanticError("Conflict", "A strip of this Object is being edited")
        action = bpy.data.actions.get((action_name, None))
        fresh = action is None
        if not fresh:
            users = {user for user in bpy.data.user_map(subset={action})[action]}
            if users - set(owners) or not any(
                owner.animation_data is not None and owner.animation_data.action == action for owner in owners
            ):
                raise SemanticError("Conflict", "An Action with this name exists and is not only the one in use here")
        paths = {}
        for at, (owner, _struct, path, prop, indices) in enumerate(targets):
            for index in indices:
                key = (owner, f"{path}.{prop}" if path else prop, index)
                if key in paths:
                    raise SemanticError("InvalidArgument", "Two channels write the same value")
                paths[key] = at
        previous = [getattr(owner.animation_data, "action", None) for owner in owners]
        # `undo` is what puts everything back, from the last to the first; `replaced` are curves that
        # lose the rest of what they were once every key is written.
        undo, replaced, finished = [], [], False
        try:
            if fresh:
                action = bpy.data.actions.new(action_name)
                undo.append(lambda: bpy.data.actions.remove(action))
                if action.name != action_name:
                    raise SemanticError("Conflict", "Blender did not keep the Action name")
            bags = {owner: self._bag(owner, action, undo) for owner in owners}
            column = written = 0
            for done, (owner, struct, path, prop, indices) in enumerate(targets):
                block = array[:, column:column + len(indices)]
                column += len(indices)
                if prop in ROTATIONS:
                    wanted = {"rotation_quaternion": "QUATERNION", "rotation_axis_angle": "AXIS_ANGLE"}.get(prop)
                    if wanted is None:
                        wanted = struct.rotation_mode if struct.rotation_mode not in {"QUATERNION", "AXIS_ANGLE"} else "XYZ"
                    if struct.rotation_mode != wanted:
                        undo.append(partial(setattr, struct, "rotation_mode", struct.rotation_mode))
                        struct.rotation_mode = wanted
                if prop == "rotation_quaternion" and len(indices) == 4:
                    block = self._steady(block)
                full = f"{path}.{prop}" if path else prop
                group = struct.name if isinstance(struct, bpy.types.PoseBone) else ""
                for offset, index in enumerate(indices):
                    written += self._curve(
                        bags[owner], full, index, group, times, block[:, offset], modes[interpolation].value, keep_outside, undo, replaced,
                    )
                yield done + 1, len(targets)
            finished = True
        finally:
            if not finished:
                for step in reversed(undo):
                    step()
        for curve in replaced:
            for modifier in list(curve.modifiers):
                curve.modifiers.remove(modifier)
            curve.extrapolation, curve.mute = "CONSTANT", False
            curve.update()
        for old in previous:
            if old is not None and old != action and old.library is None:
                # What the Object did before stays in the file although nothing plays it.
                old.use_fake_user = True
        semantic.changed()
        return {
            "action": action.name, "action_ref": semantic._ref("actions", action.name), "created": fresh,
            "channels": len(targets), "frames": len(times), "keys": written,
            "frame_start": float(times[0]), "frame_end": float(times[-1]),
            "changed": True, "generation": semantic.generation,
        }

    @staticmethod
    def _steady(block):
        """Unit quaternions that do not jump to the opposite sign, which would turn the long way round."""
        length = numpy.linalg.norm(block, axis=1, keepdims=True)
        if (length < 1e-6).any():
            raise SemanticError("InvalidArgument", "A quaternion has no direction")
        block = block / length
        turns = numpy.einsum("ij,ij->i", block[1:], block[:-1]) < 0
        signs = numpy.where(numpy.cumsum(turns) % 2, -1.0, 1.0)
        block[1:] *= signs[:, None]
        return block

    def _bag(self, owner, action, undo):
        """Where the curves of one datablock go in the Action, which it plays from now on."""
        data = owner.animation_data
        if data is None:
            data = owner.animation_data_create()
            undo.append(owner.animation_data_clear)
        slot = data.action_slot if data.action == action else None
        if slot is None:
            slot = next((one for one in action.slots if one.target_id_type == owner.id_type and one.name_display == owner.name), None)
        if slot is None:
            slot = action.slots.new(id_type=owner.id_type, name=owner.name)
            undo.append(partial(action.slots.remove, slot))
        undo.append(partial(self._play, data, data.action, data.action_slot))
        data.action = action
        data.action_slot = slot
        layer = action.layers[0] if len(action.layers) else action.layers.new("Layer")
        strip = layer.strips[0] if len(layer.strips) else layer.strips.new(type="KEYFRAME")
        return strip.channelbag(slot, ensure=True)

    @staticmethod
    def _play(data, action, slot):
        data.action = action
        if action is not None and slot is not None:
            data.action_slot = slot

    @staticmethod
    def _keys(curve):
        rows = {}
        for field, width, kind in KEY_FIELDS:
            rows[field] = numpy.empty(len(curve.keyframe_points) * width, dtype=kind)
            curve.keyframe_points.foreach_get(field, rows[field])
            rows[field] = rows[field].reshape(-1, width)
        return rows

    @staticmethod
    def _put_keys(curve, rows):
        curve.keyframe_points.clear()
        curve.keyframe_points.add(len(rows["co"]))
        for field, _width, _kind in KEY_FIELDS:
            curve.keyframe_points.foreach_set(field, rows[field].ravel())
        curve.update()

    def _curve(self, bag, path, index, group, times, column, mode, keep_outside, undo, replaced):
        """Write the keys of one curve. A curve that exists keeps the rest of what it is, such as the
        modifier that makes it a loop, so that only its keys have to be put back."""
        curve = bag.fcurves.find(path, index=index)
        kept = None
        if curve is None:
            curve = bag.fcurves.new(path, index=index)
            undo.append(partial(bag.fcurves.remove, curve))
        elif len(curve.sampled_points):
            raise SemanticError("Unsupported", "A channel holds samples, not keys")
        else:
            kept = self._keys(curve)
            undo.append(partial(self._put_keys, curve, kept))
            if not keep_outside:
                replaced.append(curve)
        if group and curve.group is None:
            held = bag.groups.get(group)
            if held is None:
                held = bag.groups.new(group)
                undo.append(partial(bag.groups.remove, held))
            undo.append(partial(setattr, curve, "group", None))
            curve.group = held
        curve.keyframe_points.clear()
        curve.keyframe_points.add(len(times))
        rows = self._keys(curve)
        rows["co"] = numpy.column_stack((times, column)).astype(numpy.float32)
        rows["interpolation"][:] = mode
        smooth = self.bpy.types.Keyframe.bl_rna.properties["handle_left_type"].enum_items["AUTO_CLAMPED"].value
        rows["handle_left_type"][:] = rows["handle_right_type"][:] = smooth
        if keep_outside and kept is not None:
            at = kept["co"][:, 0]
            outside = (at < times[0] - 1e-3) | (at > times[-1] + 1e-3)
            rows = {field: numpy.concatenate((rows[field], kept[field][outside])) for field in rows}
            order = numpy.argsort(rows["co"][:, 0], kind="stable")
            rows = {field: values[order] for field, values in rows.items()}
        self._put_keys(curve, rows)
        return len(column)

    def _transform_targets(self, item, bones):
        quoted = self.bpy.utils.escape_identifier
        structs = [(item.pose.bones[bone], f'pose.bones["{quoted(bone)}"]') for bone in bones] if bones else [(item, "")]
        return [
            (item, struct, path, prop, list(range(width)))
            for struct, path in structs
            for prop, width in (("location", 3), ("rotation_quaternion", 4), ("scale", 3))
        ]

    def _named_bones(self, item, names):
        if names is None:
            return [bone.name for bone in item.pose.bones]
        if not isinstance(names, list) or not 1 <= len(names) <= MAX_BONES or len(set(names)) != len(names):
            raise SemanticError("InvalidArgument", "Bone names must be a list without repetitions")
        if any(item.pose.bones.get(name) is None for name in names):
            raise SemanticError("NotFound", "The skeleton has no bone with this name")
        return names

    def bake(self, object_ref, action, frame_start, frame_end, step=1, bones=None, constraints="MUTE"):
        """Generator; see jobs.py. What the Object or its bones really do, written as keys."""
        root, name, inner, item = self.semantic._require_object(object_ref)
        if inner:
            raise SemanticError("InvalidArgument", "This needs an Object")
        if constraints not in {"MUTE", "KEEP"}:
            raise SemanticError("InvalidArgument", "constraints must be MUTE or KEEP")
        require_name(action, "Action")
        if self.bpy.data.actions.get(action) is not None:
            raise SemanticError("Conflict", "An Action with this name exists")
        frames = frame_range(frame_start, frame_end, step)
        posed = item.type == "ARMATURE" and bones != []
        names = self._named_bones(item, bones) if posed else []
        if bones is not None and not posed and bones != []:
            raise SemanticError("InvalidArgument", "Only a skeleton has bones")
        count = max(1, len(names))
        if len(frames) * count * 10 > MAX_KEYS:
            raise SemanticError("ResourceExhausted", "Too many keys for one call")
        rows = numpy.empty((len(frames), count * 10), dtype=numpy.float64)
        # A simulation only comes out right when every frame is played in order from its start.
        world = self.bpy.context.scene.rigidbody_world
        simulated = not posed and item.rigid_body is not None and world is not None
        first = min(frame_start, world.point_cache.frame_start) if simulated else frame_start
        if frame_end - first > 100_000:
            raise SemanticError("ResourceExhausted", "The simulation starts too long before these frames")
        played = range(first, frame_end + 1) if simulated else frames
        with Playing(self.bpy) as playing:
            for done, frame in enumerate(played):
                graph = playing.at(frame)
                if frame >= frame_start and (frame - frame_start) % step == 0:
                    rows[(frame - frame_start) // step] = self._places(item.evaluated_get(graph), names, graph)
                yield done, len(played) + count
        targets = self._transform_targets(item, names)
        work = self._store(item, action, targets, numpy.array(frames, dtype=numpy.float64), rows)
        try:
            while True:
                made, _total = next(work)
                yield len(played) + made // 3, len(played) + count
        except StopIteration as finished:
            result = finished.value
        finally:
            work.close()
        muted = 0
        if constraints == "MUTE":
            for struct in [item.pose.bones[bone] for bone in names] if names else [item]:
                for constraint in struct.constraints:
                    if not constraint.mute:
                        constraint.mute = True
                        muted += 1
            if simulated and not item.rigid_body.kinematic:
                item.rigid_body.kinematic = True
                muted += 1
        return {"ref": self.semantic._ref(root, name), **result, "muted": muted}

    @staticmethod
    def _places(item, names, graph):
        row = []
        if names:
            matrices = [
                item.convert_space(pose_bone=item.pose.bones[name], matrix=item.pose.bones[name].matrix, from_space="POSE", to_space="LOCAL")
                for name in names
            ]
        else:
            matrices = [item.convert_space(matrix=item.matrix_world, from_space="WORLD", to_space="LOCAL")]
        for matrix in matrices:
            place, turn, size = matrix.decompose()
            row += [*place, *turn, *size]
        return row

    def retarget(self, source_ref, target_ref, bones, action, frame_start, frame_end, step=1, root=None, scale=None, match_rest=True):
        """Generator; see jobs.py. Move one skeleton like another with other bones and another rest pose.

        Each bone turns as far from its rest pose as its partner does, seen from the world, so the two
        skeletons may have other rolls, lengths and names.
        """
        _source_root, _source_name, source = self._armature(source_ref)
        target_root, target_name, target = self._armature(target_ref)
        _require_local(self.semantic, target_ref)
        if source == target:
            raise SemanticError("InvalidArgument", "A skeleton does not follow itself")
        if not isinstance(bones, list) or not 1 <= len(bones) <= MAX_BONES:
            raise SemanticError("InvalidArgument", "Name between 1 and 1024 pairs of bones")
        pairs = {}
        for pair in bones:
            from_bone, to_bone = source.data.bones.get(pair["source"]), target.data.bones.get(pair["target"])
            if from_bone is None or to_bone is None:
                raise SemanticError("NotFound", "A bone of the list does not exist in its skeleton")
            if to_bone.name in pairs:
                raise SemanticError("InvalidArgument", "A bone follows only one other")
            pairs[to_bone.name] = from_bone.name
        ordered = [bone for bone in self._from_the_top(target.data.bones) if bone.name in pairs]
        if root is None:
            root = ordered[0].name
        elif root not in pairs:
            raise SemanticError("InvalidArgument", "The root is one of the target bones in the list")
        frames = frame_range(frame_start, frame_end, step)
        if len(frames) * len(pairs) * 10 > MAX_KEYS:
            raise SemanticError("ResourceExhausted", "Too many keys for one call")
        require_name(action, "Action")
        if self.bpy.data.actions.get(action) is not None:
            raise SemanticError("Conflict", "An Action with this name exists")
        with Playing(self.bpy) as playing:
            graph = playing.at(frame_start)
            turned = [item.evaluated_get(graph).matrix_world.to_quaternion() for item in (source, target)]
            sizes = [item.evaluated_get(graph).matrix_world.median_scale for item in (source, target)]
            corrections = self._corrections(source, target, pairs, ordered, turned) if match_rest else {}
            if scale is None:
                scale = self._proportion(source, target, pairs, root, sizes)
            elif not _finite(scale) or not 1e-4 <= float(scale) <= 1e4:
                raise SemanticError("InvalidArgument", "Scale is out of range")
            everything = self._from_the_top(target.data.bones)
            needed = {parent.name for bone in ordered for parent in [bone, *bone.parent_recursive]}
            chain = [bone for bone in everything if bone.name in needed]
            to_target = turned[1].inverted() @ turned[0]
            rows = numpy.empty((len(frames), len(ordered) * 10), dtype=numpy.float64)
            column = {bone.name: at * 10 for at, bone in enumerate(ordered)}
            source_rest = {name: source.data.bones[name].matrix_local.to_quaternion().inverted() for name in pairs.values()}
            for done, frame in enumerate(frames):
                posed = source.evaluated_get(playing.at(frame)).pose.bones
                poses = {}
                for bone in chain:
                    parent = bone.parent
                    relation = {} if parent is None else {
                        "parent_matrix": poses[parent.name], "parent_matrix_local": parent.matrix_local,
                    }
                    still = bone.convert_local_to_pose(Matrix(), bone.matrix_local, **relation)
                    if bone.name not in pairs:
                        poses[bone.name] = still
                        continue
                    partner = posed[pairs[bone.name]]
                    delta = partner.matrix.to_quaternion() @ source_rest[partner.name]
                    turn = to_target @ delta @ to_target.inverted()
                    turn = turn @ corrections.get(bone.name, Quaternion()) @ bone.matrix_local.to_quaternion()
                    place = still.to_translation()
                    if bone.name == root:
                        moved = partner.matrix.to_translation() - source.data.bones[partner.name].head_local
                        place = bone.head_local + to_target @ (moved * (float(scale) * sizes[0] / sizes[1]))
                    pose = Matrix.LocRotScale(place, turn, Vector((1, 1, 1)))
                    poses[bone.name] = pose
                    local = bone.convert_local_to_pose(pose, bone.matrix_local, invert=True, **relation)
                    place, turn, _size = local.decompose()
                    at = column[bone.name]
                    rows[done, at:at + 10] = [*(place if bone.name == root else (0, 0, 0)), *turn, 1, 1, 1]
                yield done, len(frames) + len(ordered)
        targets = self._transform_targets(target, [bone.name for bone in ordered])
        work = self._store(target, action, targets, numpy.array(frames, dtype=numpy.float64), rows)
        try:
            while True:
                made, _total = next(work)
                yield len(frames) + made // 3, len(frames) + len(ordered)
        except StopIteration as finished:
            result = finished.value
        finally:
            work.close()
        return {
            "ref": self.semantic._ref(target_root, target_name), **result, "root": _text(root, MAX_NAME),
            "scale": float(scale), "corrected": len(corrections),
        }

    @staticmethod
    def _from_the_top(bones):
        return sorted(bones, key=lambda bone: len(bone.parent_recursive))

    @staticmethod
    def _corrections(source, target, pairs, ordered, turned):
        """How far each bone of the target has to turn so that its rest pose points like the source's.

        The direction of a limb goes from its joint to the next one in the list. A joint where several
        limbs start has no direction of its own, and the last one of a limb follows the one before.
        """
        after = {}
        for bone in ordered:
            above = next((parent.name for parent in bone.parent_recursive if parent.name in pairs), None)
            after.setdefault(above, []).append(bone.name)
        corrections = {}
        for bone in ordered:
            following = after.get(bone.name, [])
            if len(following) == 1:
                ends = []
                for item, turn, names in (
                    (source, turned[0], (pairs[bone.name], pairs[following[0]])), (target, turned[1], (bone.name, following[0])),
                ):
                    first, last = (item.data.bones[name].head_local for name in names)
                    ends.append(turn @ (last - first))
                if min(end.length for end in ends) > 1e-6:
                    turn = ends[1].rotation_difference(ends[0])
                    corrections[bone.name] = turned[1].inverted() @ turn @ turned[1]
            elif not following:
                above = next((parent.name for parent in bone.parent_recursive if parent.name in pairs), None)
                if above in corrections:
                    corrections[bone.name] = corrections[above]
        return corrections

    @staticmethod
    def _proportion(source, target, pairs, root, sizes):
        """How much longer the limbs of the target are, measured along the bones of the list."""
        lengths = []
        for item, size, names in ((source, sizes[0], set(pairs.values())), (target, sizes[1], set(pairs))):
            total = 0.0
            for name in names:
                bone = item.data.bones[name]
                above = next((parent for parent in bone.parent_recursive if parent.name in names), None)
                if above is not None:
                    total += (bone.head_local - above.head_local).length * size
            lengths.append(total)
        return lengths[1] / lengths[0] if min(lengths) > 1e-6 else 1.0

    # --- Measuring -------------------------------------------------------------------------------

    def measure(self, frame_start, frame_end, step=1, bones=(), pairs=(), floor=None):
        """Generator; see jobs.py. Where bones are, how close meshes come and who touches the floor."""
        frames = frame_range(frame_start, frame_end, step)
        touching = [] if floor is None else floor["object_refs"]
        if not 1 <= len(bones) + len(pairs) + len(touching) <= MAX_MEASURED:
            raise SemanticError("InvalidArgument", "Measure between 1 and 64 things at once")
        numbers_per_frame = 3 * len(bones) + len(pairs) + len(touching)
        if len(frames) * numbers_per_frame > MAX_SERIES:
            raise SemanticError("ResourceExhausted", "Too many numbers for one answer; use fewer frames, a larger step or fewer things")
        followed = []
        for one in bones:
            _root, _name, item = self._armature(one["object_ref"])
            if item.pose.bones.get(one["bone"]) is None:
                raise SemanticError("NotFound", "The skeleton has no bone with this name")
            followed.append((item, one["bone"], one.get("end", "HEAD") == "TAIL"))
        meshes = {}

        def mesh(reference):
            _root, _name, path, item = self.semantic._require_object(reference)
            if path or item.type != "MESH":
                raise SemanticError("InvalidArgument", "Only mesh Objects are measured")
            meshes[item] = None
            return item

        close = [(mesh(pair["a_ref"]), mesh(pair["b_ref"])) for pair in pairs]
        if any(first == second for first, second in close):
            raise SemanticError("InvalidArgument", "An Object is not measured against itself")
        standing = [mesh(reference) for reference in touching]
        height = 0.0 if floor is None else float(floor.get("height", 0.0))
        near = 0.005 if floor is None else float(floor.get("tolerance", 0.005))
        places = [[] for _ in followed]
        gaps, crossed, above = [[] for _ in close], [[] for _ in close], [[] for _ in standing]
        in_pairs = {item for pair in close for item in pair}
        with Playing(self.bpy) as playing:
            for done, frame in enumerate(frames):
                graph = playing.at(frame)
                for at, (item, name, tail) in enumerate(followed):
                    evaluated = item.evaluated_get(graph)
                    bone = evaluated.pose.bones[name]
                    places[at].append(
                        [round(value, 5) for value in evaluated.matrix_world @ (bone.tail if tail else bone.head)]
                    )
                shapes = {item: self._shape(item, graph, item in in_pairs) for item in meshes}
                for at, (first, second) in enumerate(close):
                    gap, crosses = self._gap(shapes[first], shapes[second])
                    gaps[at].append(round(gap, 5))
                    if crosses:
                        crossed[at].append(frame)
                for at, item in enumerate(standing):
                    above[at].append(round(float(shapes[item][0][:, 2].min()) - height, 5))
                yield done + 1, len(frames)
        return {
            "frame_start": frame_start, "step": step, "frames": len(frames),
            "bones": [{"object": _text(item.name, MAX_NAME), "bone": _text(name, MAX_NAME), "places": rows}
                      for (item, name, _tail), rows in zip(followed, places)],
            "pairs": [{
                "a": _text(first.name, MAX_NAME), "b": _text(second.name, MAX_NAME), "gaps": rows, "smallest": min(rows),
                "smallest_frame": frames[rows.index(min(rows))], "crossing_frames": crossing,
            } for (first, second), rows, crossing in zip(close, gaps, crossed)],
            "floor": [{
                "object": _text(item.name, MAX_NAME), "heights": rows, "lowest": min(rows),
                "lowest_frame": frames[rows.index(min(rows))],
                "touching_frames": [frame for frame, value in zip(frames, rows) if abs(value) <= near],
                "below_frames": [frame for frame, value in zip(frames, rows) if value < -near],
            } for item, rows in zip(standing, above)],
        }

    def _shape(self, item, graph, solid):
        """The points of a mesh in the world as the scene shows it, and its surface when asked for."""
        evaluated = item.evaluated_get(graph)
        mesh = evaluated.to_mesh()
        try:
            count = len(mesh.vertices)
            if not count:
                raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has nothing to measure")
            if count > MAX_MEASURED_VERTICES:
                raise SemanticError("ResourceExhausted", f"{_text(item.name, MAX_NAME)} has too many points to measure")
            points = numpy.empty(count * 3, dtype=numpy.float32)
            mesh.vertices.foreach_get("co", points)
            matrix = numpy.array(evaluated.matrix_world, dtype=numpy.float64)
            points = points.reshape(count, 3) @ matrix[:3, :3].T + matrix[:3, 3]
            if not solid:
                return points, None
            mesh.calc_loop_triangles()
            triangles = numpy.empty(len(mesh.loop_triangles) * 3, dtype=numpy.int32)
            mesh.loop_triangles.foreach_get("vertices", triangles)
            if not triangles.size:
                raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has no surface to measure")
            return points, BVHTree.FromPolygons(points.tolist(), triangles.reshape(-1, 3).tolist(), all_triangles=True)
        finally:
            evaluated.to_mesh_clear()

    @staticmethod
    def _gap(first, second):
        """The distance from the points of each to the surface of the other, and whether they cross."""
        smallest = math.inf
        low = [shape[0].min(axis=0) for shape in (first, second)]
        high = [shape[0].max(axis=0) for shape in (first, second)]
        apart = (low[0] > high[1]).any() or (low[1] > high[0]).any()
        if not apart and first[1].overlap(second[1]):
            return 0.0, True
        for (points, _tree), (_points, tree), other in ((first, second, 1), (second, first, 0)):
            # A point farther from the box of the other than what was found cannot be the closest.
            away = numpy.linalg.norm(numpy.maximum(0, numpy.maximum(low[other] - points, points - high[other])), axis=1)
            for index in numpy.argsort(away):
                if away[index] >= smallest:
                    break
                found = tree.find_nearest(points[index], smallest if smallest < math.inf else 1.84467e19)
                if found[3] is not None and found[3] < smallest:
                    smallest = found[3]
        return float(smallest), False

    # --- Simulations -----------------------------------------------------------------------------

    def simulation_bake(self, object_refs, frame_start, frame_end):
        """Generator; see jobs.py. Play cloth and the like once and keep the result in the file."""
        bpy, semantic = self.bpy, self.semantic
        frames = frame_range(frame_start, frame_end)
        caches = self._caches(object_refs)
        kept = [(cache, cache.frame_start, cache.frame_end, cache.use_disk_cache) for _item, cache in caches]
        if any(cache.is_baked for _item, cache in caches):
            raise SemanticError("Conflict", "The simulation is already kept; clear it first")
        finished = False
        try:
            for _item, cache in caches:
                cache.use_disk_cache = False
                cache.frame_start, cache.frame_end = frame_start, frame_end
            with Playing(bpy) as playing:
                for done, frame in enumerate(frames):
                    playing.at(frame)
                    yield done + 1, len(frames) + 1
                for item, cache in caches:
                    with bpy.context.temp_override(object=item, active_object=item, point_cache=cache):
                        bpy.ops.ptcache.bake_from_cache()
                    if not cache.is_baked:
                        raise SemanticError("BackendFailed", "Blender did not keep the simulation")
            finished = True
        finally:
            if not finished:
                self._free(caches)
                for cache, start, end, disk in kept:
                    cache.frame_start, cache.frame_end, cache.use_disk_cache = start, end, disk
        semantic.changed()
        return {"simulations": len(caches), "frames": len(frames), "kept": True, "changed": True, "generation": semantic.generation}

    def simulation_clear(self, object_refs):
        caches = self._caches(object_refs)
        self._free(caches)
        self.semantic.changed()
        return {"simulations": len(caches), "kept": False, "changed": True, "generation": self.semantic.generation}

    def _free(self, caches):
        for item, cache in caches:
            if cache.is_baked:
                with self.bpy.context.temp_override(object=item, active_object=item, point_cache=cache):
                    self.bpy.ops.ptcache.free_bake()

    def _caches(self, references):
        if not isinstance(references, list) or not 1 <= len(references) <= 64:
            raise SemanticError("InvalidArgument", "Name between 1 and 64 Objects")
        found = []
        for reference in references:
            _require_local(self.semantic, reference)
            _root, _name, path, item = self.semantic._require_object(reference)
            if path:
                raise SemanticError("InvalidArgument", "This needs an Object")
            caches = [modifier.point_cache for modifier in item.modifiers if modifier.type in {"CLOTH", "SOFT_BODY"}]
            caches += [system.point_cache for system in item.particle_systems]
            if not caches:
                raise SemanticError("Unsupported", f"{_text(item.name, MAX_NAME)} has no cloth, soft body or particles")
            found += [(item, cache) for cache in caches]
        return found
