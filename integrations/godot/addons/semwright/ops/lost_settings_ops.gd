@tool
extends RefCounted
# A scene keeps its own settings for nodes that come from a scene or model it inherits or
# instances. When that file changes and such a node is gone, Godot drops the settings the next time
# it saves the scene, with a warning only in its log. Exporting a model again is enough to get
# there. This finds what a save would erase, so it can be refused while the scene file still has it.

const PersistenceOps = preload("res://addons/semwright/ops/persistence_ops.gd")

static var _engine_properties := {}

# The error response for saving any of these scenes, or {} when their files lose nothing.
static func guard(roots: Array) -> Dictionary:
    for root in roots:
        var lost := find(root)
        if not lost.is_empty():
            return as_error(lost)
    return {}

# The error response for the scenes that Godot saves by itself before it runs the project, or {}.
static func guard_run() -> Dictionary:
    if EditorInterface.has_method("get_open_scene_roots"):
        return guard(_unsaved_roots())
    # Godot 4.4 saves every open scene and only gives the root of the edited one. The others are
    # checked as their files are, so one may be refused for an instance that a person removed in it.
    var edited := EditorInterface.get_edited_scene_root()
    var refused := guard([edited])
    for path in EditorInterface.get_open_scenes():
        if not refused.is_empty(): break
        if (edited != null and path == edited.scene_file_path) or not FileAccess.file_exists(path): continue
        var stored := ResourceLoader.load(path, "PackedScene", ResourceLoader.CACHE_MODE_IGNORE) as PackedScene
        var copy := stored.instantiate(PackedScene.GEN_EDIT_STATE_MAIN) if stored != null else null
        if copy == null: continue
        copy.scene_file_path = path
        refused = guard([copy])
        copy.free()
    return refused

# get_open_scene_roots() is new in Godot 4.5 and get_unsaved_scenes() in 4.7. Without the second, every
# open scene is checked.
static func _unsaved_roots() -> Array:
    var roots: Array = EditorInterface.call("get_open_scene_roots").filter(func(root): return root != null)
    if not EditorInterface.has_method("get_unsaved_scenes"):
        return roots
    var unsaved: PackedStringArray = EditorInterface.call("get_unsaved_scenes")
    return roots.filter(func(root): return root.scene_file_path in unsaved)

static func as_error(lost: Dictionary) -> Dictionary:
    return PersistenceOps.as_error({"reason": "lost_settings", "subject": lost.scene, "names": lost.names}.merged({"file": lost.file} if lost.has("file") else {}))

# What opening, reloading or importing reports about the open scene, or {}.
static func report(root: Node) -> Dictionary:
    var lost := find(root)
    if lost.is_empty():
        return {}
    var detail: Dictionary = as_error(lost)._refusal
    detail.erase("reason")
    return detail

# The settings in the scene's file that saving the open scene would erase, because the node or the
# property they belong to is no longer in the files it uses: {scene, names, file}, or {}. `file` is
# there when a single file explains all of them.
static func find(root: Node) -> Dictionary:
    if root == null or root.scene_file_path.is_empty() or not FileAccess.file_exists(root.scene_file_path):
        return {}
    # The file as it is now, not as the editor remembers it.
    var stored = ResourceLoader.load(root.scene_file_path, "PackedScene", ResourceLoader.CACHE_MODE_IGNORE)
    if not (stored is PackedScene):
        return {}
    var state: SceneState = stored.get_state()
    var suspects: Array[int] = []
    for index in range(1, state.get_node_count()):
        if _is_override(state, index) and not _missing(root, state, index).is_empty():
            suspects.append(index)
    if suspects.is_empty():
        return {}
    # The open scene also misses what somebody removed or renamed in it. Only what a fresh copy of
    # the file misses too was lost elsewhere.
    var fresh: Node = stored.instantiate(PackedScene.GEN_EDIT_STATE_MAIN)
    if fresh == null:
        return {}
    var followed := _followed(stored, fresh, suspects)
    var names := []
    var files := {}
    for index in suspects:
        var source := _source(state, index)
        if index in followed or _removed_here(root, state, source):
            continue
        var missing := _missing(fresh, state, index)
        if not missing.is_empty():
            names.append_array(missing)
            files[source.file] = true
    fresh.free()
    if names.is_empty():
        return {}
    var lost := {"scene": root.scene_file_path, "names": names}
    if files.size() == 1 and not str(files.keys()[0]).is_empty():
        lost["file"] = files.keys()[0]
    return lost

# An entry that only changes a node defined elsewhere.
static func _is_override(state: SceneState, index: int) -> bool:
    return str(state.get_node_type(index)).is_empty() and state.get_node_instance(index) == null and not state.is_node_instance_placeholder(index) and state.get_node_property_count(index) > 0

# The node when it is gone, or its properties that no longer exist on it.
static func _missing(root: Node, state: SceneState, index: int) -> Array:
    var path := _path(state, index)
    var node := root.get_node_or_null(NodePath(path))
    if node == null:
        return [path]
    var gone := []
    for property in range(state.get_node_property_count(index)):
        var name := str(state.get_node_property_name(index, property))
        # A property that no engine node has comes from a script. Its author removed it.
        if not name in node and _is_engine_property(name):
            gone.append("%s:%s" % [path, name])
    return gone

static func _is_engine_property(name: String) -> bool:
    if name.begins_with("surface_material_override/") or name.begins_with("blend_shapes/"):
        return true
    if _engine_properties.is_empty():
        for type in ClassDB.get_inheriters_from_class("Node"):
            for property in ClassDB.class_get_property_list(type, true):
                _engine_properties[str(property.name)] = true
    return _engine_properties.has(name)

# Nodes that Godot recognizes under a new name or place, by the id it gives every node since 4.6.
static func _followed(stored: PackedScene, fresh: Node, suspects: Array[int]) -> Array[int]:
    var followed: Array[int] = []
    var again := PackedScene.new()
    if again.pack(fresh) != OK:
        return followed
    var before := stored.get_state()
    var known := {}
    for index in range(before.get_node_count()):
        known[_path(before, index)] = true
    var ids := _ids(stored)
    var new_ids := _ids(again)
    var moved := {}
    for index in range(again.get_state().get_node_count()):
        if index < new_ids.size() and new_ids[index] != 0 and not known.has(_path(again.get_state(), index)):
            moved[new_ids[index]] = int(moved.get(new_ids[index], 0)) + 1
    for index in suspects:
        var id: int = ids[index] if index < ids.size() else 0
        if id != 0 and int(moved.get(id, 0)) > 0 and fresh.get_node_or_null(NodePath(_path(before, index))) == null:
            moved[id] -= 1
            followed.append(index)
    return followed

static func _ids(packed: PackedScene) -> Array:
    return Array(packed.get("_bundled").get("node_ids", []))

# The instance this entry changes, or the scene's own base: {path, file}.
static func _source(state: SceneState, index: int) -> Dictionary:
    var path := _path(state, index)
    var best := {"path": ".", "file": ""}
    for other in range(state.get_node_count()):
        var instance := state.get_node_instance(other)
        var at := _path(state, other)
        if instance != null and (other == 0 or path.begins_with(at + "/")) and (at == "." or at.length() > str(best.path).length()):
            best = {"path": at, "file": instance.resource_path}
    return best

# Whether somebody deleted, in the open scene, the instance that these settings belong to. A
# renamed or moved instance keeps them, so another copy of it that the file does not know counts.
static func _removed_here(root: Node, state: SceneState, source: Dictionary) -> bool:
    if source.path == "." or root.get_node_or_null(NodePath(source.path)) != null:
        return false
    var known := {}
    for index in range(state.get_node_count()):
        known[_path(state, index)] = true
    var pending: Array[Node] = [root]
    while not pending.is_empty():
        var node: Node = pending.pop_back()
        if node != root and node.owner == root and node.scene_file_path == source.file and not known.has(str(root.get_path_to(node))):
            return false
        pending.append_array(node.get_children())
    return true

static func _path(state: SceneState, index: int) -> String:
    var path := str(state.get_node_path(index))
    return path if path == "." else path.trim_prefix("./")
