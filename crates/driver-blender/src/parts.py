"""What a typed change would reach outside the collections one task was given.

Read-only: nothing here changes the document. The broker asks before a change runs, and asks the
owner when the answer names anything outside, or when this module cannot tell.

An Object is inside when every collection that holds it is one of the given ones, below them, or
made by the task. Anything made in this session after the document was opened belongs to the task.
Everything else, including scene settings and data that nothing uses, is outside.
"""
import contextlib

from .semantic import MAX_NAME, SemanticError, _is_id, _targets_id, _text, _write_owner

MAX_COLLECTIONS = 64
NAMED_ITEMS = 8
NAMED_COLLECTIONS = 4

# Commands that add new data, write a file or replace the open document. They change nothing that
# another task made; what they name is only read, except the collection a new Object goes into.
# `armature.build` gives that one by its name; see CREATES_IN.
CREATES = {
    "driver.blender.object.create": (),
    "driver.blender.collection.create": (),
    "driver.blender.material.create": (),
    "driver.blender.asset.load": (),
    "driver.blender.semantic.datablock.create": (),
    "driver.blender.semantic.datablock.copy": (),
    "driver.blender.semantic.object.create": ("collection_ref",),
    "driver.blender.file.open": (),
    "driver.blender.file.save": (),
    "driver.blender.file.save_current": (),
    "driver.blender.file.save_new": (),
    "driver.blender.export.glb": (),
    "driver.blender.render": (),
    "driver.blender.render.animation": (),
    "driver.blender.render.video": (),
    "driver.blender.model.import": (),
    "driver.blender.armature.build": (),
    "driver.blender.mesh.array.read": (),
}

# Commands that create an Object in a collection given by its name, and the argument with that name.
CREATES_IN = {"driver.blender.armature.build": "collection"}

# Curated commands name their target instead of passing a reference.
NAMED_TARGETS = {
    "driver.blender.object.transform": (("objects", "name"),),
    "driver.blender.object.delete": (("objects", "name"),),
    "driver.blender.material.assign": (("objects", "object"),),
    "driver.blender.collection.link": (("collections", "collection"), ("objects", "object")),
}

SCENE_SETTINGS = {"driver.blender.render.settings"}

# References a command only reads. A relation target is read too, unless it is put into or taken
# out of a collection.
READ_ONLY_REFERENCES = {
    "driver.blender.semantic.relation.set": {"target_ref"},
    "driver.blender.semantic.relation.link": {"target_ref"},
    "driver.blender.semantic.relation.unlink": {"target_ref"},
    "driver.blender.nla.strip.add": {"action_ref"},
    "driver.blender.sequence.datablock.add": {"source_ref"},
    "driver.blender.bake.texture": {"source_refs"},
    "driver.blender.armature.bind": {"armature_ref"},
    "driver.blender.mesh.materials.set": {"material_refs"},
    "driver.blender.animation.retarget": {"source_ref"},
}
COLLECTION_MEMBERSHIP = {
    "driver.blender.semantic.relation.link", "driver.blender.semantic.relation.unlink",
    "driver.blender.collection.link",
}

# Commands on an Object that leave its data alone. Every other one may write the data too, which
# other Objects can share.
OBJECT_ONLY = {
    "driver.blender.object.transform", "driver.blender.object.delete",
    "driver.blender.modifier.add", "driver.blender.modifier.remove",
}
OBJECT_ONLY_FAMILIES = (
    "driver.blender.semantic.", "driver.blender.constraint.", "driver.blender.pose_constraint.",
    "driver.blender.nla.", "driver.blender.animation.", "driver.blender.simulation.",
)
# One of a family above that also writes the movement of the data: shape keys, a lens, a light.
WRITES_DATA_TOO = {"driver.blender.animation.write"}
# Commands that write the Action of their target.
ACTION_FAMILIES = ("driver.blender.animation.",)

# Commands that change the shape or the looks of their target and leave it where it is. What only
# follows the place of the target sees nothing of it.
KEEPS_PLACE = {
    "driver.blender.material.assign", "driver.blender.semantic.rename",
    "driver.blender.semantic.custom.set", "driver.blender.semantic.custom.remove",
}
KEEPS_PLACE_FAMILIES = (
    "driver.blender.mesh.", "driver.blender.modifier.", "driver.blender.shape_key.",
    "driver.blender.vertex_group.", "driver.blender.uv.", "driver.blender.curve.",
    "driver.blender.hair_curves.", "driver.blender.metaball.", "driver.blender.node.",
)
# Commands that keep the place when they write one of these pieces of an Object, or data of the
# types below.
GENERIC_WRITES = {
    "driver.blender.semantic.property.set", "driver.blender.semantic.property.reset",
    "driver.blender.semantic.relation.set",
}
SHAPE_PIECES = {"modifiers", "material_slots", "vertex_groups", "particle_systems"}
SHAPE_PROPERTIES = {
    "color", "display_type", "hide_render", "hide_select", "hide_viewport", "is_holdout",
    "is_shadow_catcher", "pass_index",
}
SHAPE_DATA = (
    "Camera", "Curve", "Curves", "Image", "Key", "Lattice", "Light", "Material", "Mesh", "MetaBall",
    "NodeTree", "ParticleSettings", "PointCloud", "Texture", "Volume",
)
# Where a datablock can name an Object and use nothing but its place, with the name of a part of
# that Object, such as a bone or a vertex group, that would make it more than that.
PLACE_CONSTRAINTS = {
    "CHILD_OF", "COPY_LOCATION", "COPY_ROTATION", "COPY_SCALE", "COPY_TRANSFORMS", "DAMPED_TRACK",
    "FLOOR", "LIMIT_DISTANCE", "LOCKED_TRACK", "STRETCH_TO", "TRACK_TO", "TRANSFORM",
}
PLACE_VARIABLES = {"LOC_DIFF", "ROTATION_DIFF", "TRANSFORMS"}
MAX_STRUCTS = 20_000

# Changing how something looks does not move or reshape what depends on it.
APPEARANCE = {"materials", "images", "textures", "lights", "cameras", "speakers", "brushes"}
# Windows and editors showing something are not part of the scene.
INTERFACE_TYPES = ("Screen", "WorkSpace", "WindowManager")


def _references(value):
    return [value] if isinstance(value, str) else list(value) if isinstance(value, list) else []


class Parts:
    def __init__(self, bpy, semantic):
        self.bpy = bpy
        self.semantic = semantic
        self.opened = set()
        self.asked = (None, set())
        self.altered = set()
        # Whether structs of an RNA type can lead to an Object. One that others are based on can: a
        # collection of modifiers says nothing about what each kind of modifier holds.
        kinds = (getattr(getattr(bpy.types, name), "bl_rna", None) for name in dir(bpy.types))
        self.pointing = {kind.base.identifier: True for kind in kinds if kind is not None and kind.base is not None}
        self.document_opened()

    def document_opened(self):
        """Remember what the document holds now: none of it was made by this task."""
        self.opened = {item.session_uid for item in self.bpy.data.user_map()}
        # The scenes that the changes since then can have altered. None when it is not known.
        self.altered = set()

    @contextlib.contextmanager
    def running(self, command, args):
        """Keep which scenes a command can alter while it runs. That is only known when it was the
        last one asked about: a question alone, such as one the owner declined, alters nothing."""
        before = self.semantic.generation
        asked, scenes = self.asked
        known = asked == (command, args) or command == "driver.blender.file.open"
        if asked == (command, args) and self.altered is not None:
            self.altered |= scenes
        try:
            yield
        finally:
            if not known and self.semantic.generation != before:
                self.altered = None

    def _showing(self, reached):
        """The scenes that hold any of the reached items."""
        return {
            scene.session_uid for scene in self.bpy.data.scenes
            if not reached.isdisjoint((scene, top := scene.collection, *top.children_recursive, *scene.objects))
        }

    def altered_scenes(self):
        """The names of the scenes that can have changed, or None when that can be any of them."""
        if self.altered is None:
            return None
        scenes = list(self.bpy.data.scenes)
        found = {
            scene for scene in scenes
            if scene.session_uid in self.altered or self._created(scene) or any(map(self._created, scene.objects))
        }
        # A scene also shows the one set as its background.
        while more := {scene for scene in scenes if scene.background_set in found} - found:
            found |= more
        return sorted(scene.name for scene in found)

    def _created(self, item):
        # An embedded one, such as the scene's own collection, is not listed on its own.
        return not item.is_embedded_data and item.session_uid not in self.opened

    def _given(self, names):
        if (
            not isinstance(names, list) or not 1 <= len(names) <= MAX_COLLECTIONS
            or not all(isinstance(name, str) and 0 < len(name) <= MAX_NAME for name in names)
        ):
            raise SemanticError("InvalidArgument", "collections must list the names of 1 to 64 collections")
        collections = self.bpy.data.collections
        named = {item for name in names if (item := collections.get((name, None))) is not None}
        given = set(named)
        for item in named:
            given.update(item.children_recursive)
        # A collection that is also below one that was not given is shared, so it is outside.
        parents = {}
        for parent in [*collections, *(scene.collection for scene in self.bpy.data.scenes)]:
            for child in parent.children:
                parents.setdefault(child, set()).add(parent)
        while True:
            shared = {item for item in given - named if parents.get(item, set()) - given}
            if not shared:
                return given
            given -= shared

    def _written(self, command, args):
        """(owners, moved): what the command writes, and what it puts in or takes out of a
        collection. None when this module does not know what the command writes."""
        bpy = self.bpy
        if command in SCENE_SETTINGS:
            return [bpy.context.scene], []
        owners, moved = [], []
        if command in CREATES:
            for key in CREATES[command]:
                owners += [_write_owner(self.semantic, item)[0] for item in _references(args.get(key))]
            name = args.get(CREATES_IN.get(command))
            if name is not None:
                holder = bpy.data.collections.get((name, None)) if isinstance(name, str) else None
                if holder is None:
                    raise SemanticError("NotFound", "Collection does not exist")
                owners.append(holder)
            if command == "driver.blender.object.create" and args.get("primitive") != "empty":
                # Blender puts a new mesh into the collection that was active when the file was saved.
                active = bpy.context.collection
                if active is not None and not active.is_embedded_data:
                    owners.append(active)
            return owners, moved
        if command in NAMED_TARGETS:
            for root, key in NAMED_TARGETS[command]:
                name = args.get(key)
                item = getattr(bpy.data, root).get(name) if isinstance(name, str) else None
                if item is None:
                    raise SemanticError("NotFound", "Datablock does not exist in the open document")
                (moved if command in COLLECTION_MEMBERSHIP and root == "objects" else owners).append(item)
        else:
            keys = [key for key in args if key == "ref" or key.endswith(("_ref", "_refs"))]
            read = READ_ONLY_REFERENCES.get(command, set())
            if command == "driver.blender.mesh.boolean" and args.get("operand_action", "KEEP") == "KEEP":
                read = {"operand_ref"}
            for key in keys:
                for reference in _references(args[key]):
                    if key not in read:
                        prop = "name" if command == "driver.blender.semantic.rename" else args.get("property")
                        owners.append(_write_owner(self.semantic, reference, prop if isinstance(prop, str) else None)[0])
                    elif command in COLLECTION_MEMBERSHIP:
                        moved.append(self.semantic._resolve(reference)[3])
            if not owners:
                return None
            if not any(isinstance(owner, (bpy.types.Collection, bpy.types.Scene)) for owner in owners):
                moved = []
            elif command in COLLECTION_MEMBERSHIP and "ref" in args and self._own_in_scene(args["ref"], moved):
                # Like creating an Object: the scene gets or loses something new and nothing else changes.
                return [], moved
        if command in WRITES_DATA_TOO or (
            command not in OBJECT_ONLY and not command.startswith(OBJECT_ONLY_FAMILIES)
        ):
            data = [item.data for item in owners if isinstance(item, bpy.types.Object) and _is_id(item.data)]
            if command == "driver.blender.material.assign":
                # The Object holds the material when others share its data. Only the first slot is
                # added to the data itself.
                data = [item for item in data if not len(getattr(item, "materials", ()))]
            owners += data
        if command.startswith(ACTION_FAMILIES):
            for item in list(owners):
                action = getattr(getattr(item, "animation_data", None), "action", None)
                if _is_id(action):
                    owners.append(action)
        return owners, moved

    def _own_in_scene(self, reference, moved):
        """Whether only what the task made itself goes into or out of the scene's own collection."""
        holder = self.semantic._resolve(reference)[3]
        return (
            isinstance(holder, self.bpy.types.Collection) and holder.is_embedded_data
            and all(self._created(item) for item in moved)
        )

    def _keeps_place(self, command, args):
        """Whether the Objects that `command` changes certainly stay where they are."""
        if command == "driver.blender.mesh.boolean" and args.get("operand_action", "KEEP") != "KEEP":
            return False
        if command in KEEPS_PLACE or command.startswith(KEEPS_PLACE_FAMILIES):
            return True
        if command not in GENERIC_WRITES:
            return False
        types = self.bpy.types
        owner = _write_owner(self.semantic, args["ref"], args.get("property"))[0]
        if isinstance(owner, types.Object):
            _root, _name, path, _item = self.semantic._resolve(args["ref"])
            return path[0][1] in SHAPE_PIECES if path else args.get("property") in SHAPE_PROPERTIES
        return isinstance(owner, tuple(kind for name in SHAPE_DATA if (kind := getattr(types, name, None))))

    def _moved_by_itself(self, item):
        """Whether a change to the shape or the settings of an Object can move it."""
        drivers = item.animation_data.drivers if item.animation_data else ()
        return item.rigid_body is not None or any(
            variable.type not in PLACE_VARIABLES for curve in drivers for variable in curve.driver.variables
        )

    def _can_point(self, kind):
        name = kind.identifier
        if name not in self.pointing:
            self.pointing[name] = True  # what leads back here is decided by the rest
            self.pointing[name] = any(
                prop.identifier != "rna_type" and prop.type in {"POINTER", "COLLECTION"} and prop.fixed_type is not None
                and (_targets_id(prop) or self._can_point(prop.fixed_type))
                for prop in kind.properties
            )
        return self.pointing[name]

    def _names(self, user, item):
        """Every (struct, property) of `user` that points to `item`. None when it has too much to look at."""
        found, seen, frontier = [], set(), [user]
        while frontier:
            struct = frontier.pop()
            if (struct.bl_rna.identifier, struct.as_pointer()) in seen:
                continue
            seen.add((struct.bl_rna.identifier, struct.as_pointer()))
            if len(seen) > MAX_STRUCTS:
                return None
            for prop in struct.bl_rna.properties:
                if prop.identifier == "rna_type" or prop.type not in {"POINTER", "COLLECTION"} or prop.fixed_type is None:
                    continue
                if not _targets_id(prop) and not self._can_point(prop.fixed_type):
                    continue
                value = getattr(struct, prop.identifier, None)
                for part in value if prop.type == "COLLECTION" and value is not None else (value,):
                    if part is None:
                        continue
                    if part == item:
                        found.append((struct, prop.identifier))
                    elif not _is_id(part) and part.id_data == user and self._can_point(part.bl_rna):
                        frontier.append(part)
        return found

    def _only_place(self, user, item):
        """Whether `user` certainly uses nothing of the Object `item` but where it is."""
        types = self.bpy.types
        if isinstance(user, types.Object):
            if item.instance_type != "NONE" or any(modifier.type == "NODES" for modifier in user.modifiers):
                return False
        names = self._names(user, item)
        return bool(names) and not any(key for key in user.keys() if user[key] == item) and all(
            # A child of a curve can move along it.
            (isinstance(struct, types.Object) and prop == "parent" and struct.parent_type == "OBJECT" and item.type != "CURVE")
            or (isinstance(struct, types.Constraint) and prop == "target" and struct.type in PLACE_CONSTRAINTS
                and not getattr(struct, "subtarget", ""))
            or (isinstance(struct, types.DriverTarget) and prop == "id" and not struct.bone_target
                and self._reads_place(user, struct))
            or (isinstance(struct, types.CameraDOFSettings) and prop == "focus_object" and not struct.focus_subtarget)
            or (isinstance(struct, types.MirrorModifier) and prop == "mirror_object")
            or (isinstance(struct, types.ArrayModifier) and prop == "offset_object")
            for struct, prop in names
        )

    def _reads_place(self, user, target):
        return any(
            variable.type in PLACE_VARIABLES
            for curve in user.animation_data.drivers for variable in curve.driver.variables
            if any(one == target for one in variable.targets)
        )

    def _dependents(self, users, changed, kept=()):
        """Objects that follow, use or show one of the changed Objects, however indirectly. Those in
        `kept` stayed where they are, so what only follows their place is not reached."""
        types = self.bpy.types
        moved = {item: item not in kept or self._moved_by_itself(item) for item in changed}
        frontier, found = list(changed), set()
        while frontier:
            item = frontier.pop()
            for user in users.get(item, ()):
                # Every Object is in a scene; that does not make the scene part of the change.
                if moved.get(user) or isinstance(user, types.Scene):
                    continue
                if not moved[item] and self._only_place(user, item):
                    continue
                moved[user] = True
                frontier.append(user)
                if isinstance(user, types.Object):
                    found.add(user)
        return found

    def _reached(self, users, owner, keeps_place):
        """(objects, others) that see a change to `owner`, itself included."""
        types = self.bpy.types
        if isinstance(owner, types.Object):
            return {owner} | self._dependents(users, [owner], {owner} if keeps_place else ()), set()
        if isinstance(owner, types.Scene):
            return set(), {owner}
        if isinstance(owner, types.Collection):
            objects = set(owner.all_objects)
            return objects | self._dependents(users, [owner]), {owner}
        interface = tuple(getattr(types, name) for name in INTERFACE_TYPES)
        objects, others = set(), set()
        seen, frontier = {owner}, [owner]
        while frontier:
            item = frontier.pop()
            following = [user for user in users.get(item, ()) if not isinstance(user, interface)]
            if not following:
                others.add(item)
            for user in following:
                if user in seen:
                    continue
                seen.add(user)
                if isinstance(user, types.Object):
                    objects.add(user)
                elif isinstance(user, types.Scene):
                    others.add(user)
                else:
                    frontier.append(user)
        if objects and not self._appearance(owner):
            objects |= self._dependents(users, objects, objects if keeps_place else ())
        return objects, others

    def _appearance(self, owner):
        if getattr(owner, "bl_idname", "") == "ShaderNodeTree":
            return True
        return any(getattr(self.bpy.data, root).get(owner.name_full) == owner for root in APPEARANCE)

    def _inside(self, item, given):
        if self._created(item) or item in given:
            return True
        holders = item.users_collection if isinstance(item, self.bpy.types.Object) else ()
        return bool(holders) and all(holder in given or self._created(holder) for holder in holders)

    def outside(self, command, args, collections):
        if not isinstance(command, str) or not isinstance(args, dict):
            raise SemanticError("InvalidArgument", "A command and its arguments are required")
        self.asked = (None, set())
        given = self._given(collections)
        written = self._written(command, args)
        if written is None:
            return {"known": False, "outside": [], "count": 0}
        owners, moved = written
        users = self.bpy.data.user_map()
        keeps_place = self._keeps_place(command, args)
        reached = set(moved)
        for item in moved:
            if isinstance(item, self.bpy.types.Collection):
                reached |= set(item.all_objects)
        for owner in owners:
            if isinstance(owner, self.bpy.types.Collection) and (command in COLLECTION_MEMBERSHIP or command in CREATES):
                # Only what enters or leaves changes; the rest of the collection stays as it is.
                reached.add(owner)
                reached |= self._dependents(users, [owner])
                continue
            objects, others = self._reached(users, owner, keeps_place)
            reached |= objects | others
        self.asked = ((command, args), self._showing(reached))
        outside = [item for item in reached if not self._inside(item, given)]
        # What the change writes itself comes first, then the Objects it reaches.
        direct = {*owners, *moved}
        outside.sort(key=lambda item: (item not in direct, not isinstance(item, self.bpy.types.Object), item.name_full))
        return {
            "known": True,
            "outside": [self._describe(item) for item in outside[:NAMED_ITEMS]],
            "count": len(outside),
        }

    def _describe(self, item):
        holders = item.users_collection if isinstance(item, self.bpy.types.Object) else ()
        return {
            "type": _text(item.bl_rna.identifier, 64),
            "name": _text(item.name, MAX_NAME),
            "collections": sorted(_text(holder.name, MAX_NAME) for holder in holders)[:NAMED_COLLECTIONS],
        }
