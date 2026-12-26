@tool
extends RefCounted
# Keeps edits to a project's own scenes honest: an edit is refused when Godot would not write it to
# the open scene's file, or when it would leave paths in animations, properties or scripts pointing
# at a node that is no longer there. Projects started without Semwright rely on instanced and
# inherited scenes, where both happen silently.
#
# A refusal is {reason, subject, file, names}. The driver words the message from it, so it holds
# names and paths only (crates/types/src/scene_refusal.rs).

const AdoptionOps = preload("res://addons/semwright/ops/adoption_ops.gd")
const MAX_NAMED := 8
const MAX_NAME_CHARS := 256
const MAX_FILES := 20000
const MAX_REPORTED := 255
const STRUCTURE_OPS := ["node.remove", "node.rename", "node.reparent"]
const PARENT_OPS := ["node.create", "scene.instantiate", "node.reparent"]
# Operations that change a resource held by the node, and the property that holds it. Saving the
# scene leaves such a resource out when another file stores it, so that file is written instead.
const HELD_RESOURCES := {
    "path.configure": ["curve"], "path.point.add": ["curve"], "path.point.configure": ["curve"],
    "path.point.remove": ["curve"], "path.clear": ["curve"],
    "navigation.region.bake": ["navigation_mesh", "navigation_polygon"],
    "multiplayer.replication.property.add": ["replication_config"],
    "multiplayer.replication.property.configure": ["replication_config"],
    "multiplayer.replication.property.remove": ["replication_config"],
}

# An error for a mutating request whose result would not survive saving the open scene, or {}.
static func guard(ctx, op: String, args: Dictionary) -> Dictionary:
    var root := EditorInterface.get_edited_scene_root()
    if root == null:
        return {}
    var refused := refusal(root, op, args, ctx._resolve_node)
    return {} if refused.is_empty() else as_error(refused)

# The error response for a refusal. The code and the message are for a driver that cannot read it.
static func as_error(refused: Dictionary) -> Dictionary:
    var names: Array = refused.get("names", [])
    var detail := {
        "reason": refused.reason,
        "subject": str(refused.subject).left(MAX_NAME_CHARS),
        "names": names.slice(0, MAX_NAMED).map(func(name): return str(name).left(MAX_NAME_CHARS)),
        "count": names.size(),
    }
    if refused.has("file"):
        detail["file"] = str(refused.file).left(MAX_NAME_CHARS)
    return {"_error": "the change was refused: %s" % refused.reason, "_code": "permission_denied", "_refusal": detail}

static func refusal(root: Node, op: String, args: Dictionary, resolve: Callable) -> Dictionary:
    if op in PARENT_OPS:
        var parent: Node = resolve.call(str(args.get("parent", ".")))
        var refused := {} if parent == null else unsaved(root, parent)
        if not refused.is_empty():
            return refused
    # A connection is stored with its source; its target may live anywhere below the root.
    var keys: Array = ["source"] if op.begins_with("signal.") else ["target", "tree", "player"]
    if op == "node.create" or op == "scene.instantiate":
        keys = []
    for key in keys:
        if not args.has(key):
            continue
        var node: Node = resolve.call(str(args[key]))
        if node == null or node == root and op in STRUCTURE_OPS:
            continue
        var refused := unsaved(root, node)
        if refused.is_empty() and op in STRUCTURE_OPS:
            refused = fixed_structure(root, node)
        if not refused.is_empty():
            return refused
        for resource in _held_resources(op, node, args):
            var home := foreign_home(resource, root.scene_file_path)
            if not home.is_empty() and not _writable_home(home):
                return {"reason": "stored_elsewhere", "subject": root.get_path_to(node), "file": home}
    return {}

# Files outside the open scene that store what this request changes. They are written right after
# the change, as Semwright does for every other resource kept in a file of its own.
static func stored_files(root: Node, op: String, args: Dictionary, resolve: Callable) -> Array[String]:
    var files: Array[String] = []
    if root == null:
        return files
    for key in ["target", "tree", "player"]:
        var node: Node = resolve.call(str(args[key])) if args.has(key) else null
        if node == null:
            continue
        for resource in _held_resources(op, node, args):
            var home := foreign_home(resource, root.scene_file_path)
            if not home.is_empty() and home not in files:
                files.append(home)
    return files

static func save_files(files: Array[String]) -> bool:
    for file in files:
        var resource := ResourceLoader.load(file)
        if resource == null or ResourceSaver.save(resource, file) != OK:
            return false
    return true

static func _writable_home(home: String) -> bool:
    return home.get_extension().to_lower() in ["tres", "res"] and AdoptionOps.protected_reason(home).is_empty()

# Why Godot leaves changes to this node out of the open scene's file, or {} when it writes them.
static func unsaved(root: Node, node: Node) -> Dictionary:
    var current := node
    while current != null and current != root:
        var owner := current.owner
        if owner == null:
            return {"reason": "generated_node", "subject": root.get_path_to(current)}
        if owner != root and not root.is_editable_instance(owner):
            return {"reason": "instanced_scene", "subject": root.get_path_to(current), "file": owner.scene_file_path, "names": [root.get_path_to(owner)]}
        current = current.get_parent()
    return {}

# Why a node cannot be removed, renamed or moved from the open scene, or {} when it can.
static func fixed_structure(root: Node, node: Node) -> Dictionary:
    if node.owner != root:
        return {"reason": "instanced_structure", "subject": root.get_path_to(node), "file": node.owner.scene_file_path}
    var base := inherited_from(root, node)
    if not base.is_empty():
        return {"reason": "inherited_node", "subject": root.get_path_to(node), "file": base}
    return {}

# The base scene that defines this node when the open scene inherits it, else "".
static func inherited_from(root: Node, node: Node) -> String:
    if root.scene_file_path.is_empty() or not ResourceLoader.exists(root.scene_file_path):
        return ""
    var packed = ResourceLoader.load(root.scene_file_path, "PackedScene")
    if not (packed is PackedScene):
        return ""
    var wanted := str(root.get_path_to(node))
    var base := base_scene(packed.get_state())
    while base != null:
        var state := base.get_state()
        for index in range(state.get_node_count()):
            if str(state.get_node_path(index)).trim_prefix("./") == wanted:
                return base.resource_path
        base = base_scene(state)
    return ""

# The scene this one inherits from, or null. The root of an inheriting scene carries it as an
# instance in every Godot version; SceneState.get_base_scene_state() and get_path() are new in 4.5.
static func base_scene(state: SceneState) -> PackedScene:
    return state.get_node_instance(0) if state.get_node_count() > 0 else null

static func base_state(state: SceneState) -> SceneState:
    var base := base_scene(state)
    return null if base == null else base.get_state()

static func _held_resources(op: String, node: Node, args: Dictionary) -> Array[Resource]:
    var held: Array[Resource] = []
    if op.begins_with("animation.") and node is AnimationPlayer:
        var library_name := str(args.get("library", ""))
        if node.has_animation_library(library_name):
            var library: AnimationLibrary = node.get_animation_library(library_name)
            var animation_name := str(args.get("animation", ""))
            if op in ["animation.create", "animation.remove"] or not library.has_animation(animation_name):
                held.append(library)
            else:
                held.append(library.get_animation(animation_name))
    elif op.begins_with("animation_tree.") and node is AnimationTree and op not in ["animation_tree.configure", "animation_tree.parameter.set"]:
        if node.tree_root != null:
            held.append(node.tree_root)
    for property in HELD_RESOURCES.get(op, []):
        var value = node.get(property)
        if value is Resource:
            held.append(value)
    return held

# The other file that stores this resource, or "" when it is stored in the open scene.
static func foreign_home(resource: Resource, scene: String) -> String:
    var home := resource.resource_path.get_slice("::", 0)
    return "" if home.is_empty() or home == scene else home

# Paths that stop resolving when `node` is removed, renamed or moved.
#   fixable: references stored in this scene, rewritten by apply_references() after the change.
#   blocking: text for references that Semwright cannot rewrite.
static func references(root: Node, node: Node, op: String) -> Dictionary:
    var result := {"fixable": [], "blocking": PackedStringArray()}
    if node == root:
        return result
    var read := {}
    var pending: Array[Node] = [root]
    while not pending.is_empty():
        var holder: Node = pending.pop_back()
        for child in holder.get_children():
            pending.append(child)
        if not unsaved(root, holder).is_empty():
            continue
        var label := "the scene root" if holder == root else str(root.get_path_to(holder))
        _property_references(result, node, op, holder, label)
        if holder is AnimationPlayer:
            _animation_references(result, root, node, op, holder, label)
        if holder is MultiplayerSynchronizer and holder.replication_config != null:
            for path in holder.replication_config.get_properties():
                if _breaks(node, op, holder.get_node_or_null(holder.root_path), path):
                    result.blocking.append("%s replicated by %s" % [path, label])
        _script_references(result, node, op, holder, label, read)
    return result

static func _property_references(result: Dictionary, node: Node, op: String, holder: Node, label: String) -> void:
    for property in holder.get_property_list():
        if int(property.usage) & PROPERTY_USAGE_STORAGE == 0 or property.name == "root_motion_track":
            continue
        if property.type == TYPE_OBJECT:
            # An exported Node follows a rename or a move by itself, and is emptied by a removal.
            var value = holder.get(property.name) if op == "node.remove" else null
            if value is Node and (value == node or node.is_ancestor_of(value)) and holder != node and not node.is_ancestor_of(holder):
                result.blocking.append("%s of %s" % [property.name, label])
        elif property.type == TYPE_NODE_PATH:
            _add(result, op, node, holder, holder.get(property.name), {"kind": "property", "holder": holder, "property": property.name}, "%s of %s" % [property.name, label])
        elif property.type == TYPE_ARRAY:
            var values: Array = holder.get(property.name) if holder.get(property.name) is Array else []
            for index in range(values.size()):
                if values[index] is NodePath:
                    _add(result, op, node, holder, values[index], {"kind": "element", "holder": holder, "property": property.name, "index": index}, "%s[%d] of %s" % [property.name, index, label])

static func _animation_references(result: Dictionary, root: Node, node: Node, op: String, player: AnimationPlayer, label: String) -> void:
    var base := player.get_node_or_null(player.root_node)
    for library_name in player.get_animation_library_list():
        var library := player.get_animation_library(library_name)
        for animation_name in library.get_animation_list():
            var animation := library.get_animation(animation_name)
            var home := foreign_home(animation, root.scene_file_path)
            for track in range(animation.get_track_count()):
                var where := "animation %s of %s" % [animation_name, label]
                if home.is_empty():
                    _add(result, op, node, base, animation.track_get_path(track), {"kind": "track", "holder": player, "animation": animation, "track": track}, where)
                elif _breaks(node, op, base, animation.track_get_path(track)):
                    result.blocking.append("%s in %s" % [where, home])

static func _script_references(result: Dictionary, node: Node, op: String, holder: Node, label: String, read: Dictionary) -> void:
    var script = holder.get_script()
    if not script is Script:
        return
    if not read.has(script):
        read[script] = _read_scripts(script)
    for entry in read[script]:
        var found := {}
        for reference in entry.references:
            var base := holder if reference.through.is_empty() else holder.get_node_or_null(NodePath(reference.through))
            if not found.has(reference.path) and _breaks(node, op, base, NodePath(reference.path)):
                found[reference.path] = true
                result.blocking.append("\"%s\" in the script %s of %s" % [reference.path, entry.file, label])

# The node paths in a script and in the ones it extends: [{file, references}].
static func _read_scripts(script: Script) -> Array:
    var chain := []
    # A variable set in one script of the chain is used in the others too.
    var variables := {}
    while script != null:
        chain.append({"file": script.resource_path, "source": script_source(script)})
        _node_variables(chain[-1].source, variables)
        script = script.get_base_script()
    for entry in chain:
        entry["references"] = script_node_references(entry.source, variables)
    return chain

# The script as the game will run it. The editor keeps the text it loaded first, also after the file
# changed.
static func script_source(script: Script) -> String:
    var path := script.resource_path
    if path.is_empty() or path.contains("::") or not path.get_extension() in ["gd", "cs"] or not FileAccess.file_exists(path):
        return script.source_code
    return FileAccess.get_file_as_string(path)

const _NAME := "[A-Za-z_\\x{80}-\\x{10FFFF}][A-Za-z0-9_\\x{80}-\\x{10FFFF}]*"
const _CALL := "(?:get_node|get_node_or_null|GetNode|GetNodeOrNull)(?:<[^>\\n]*>)?\\(\\s*[\\^&]?\"[^\"\\n]+\"\\s*\\)|(?:get_parent|GetParent)(?:<[^>\\n]*>)?\\(\\s*\\)"

static func _path_literal() -> String:
    var step := "(?:%?" + _NAME + "|\\.\\.)"
    return "(?:\\$|(?<=[=(,:\\[\\s])(?=%[A-Za-z_\"\\x{80}-\\x{10FFFF}]))(?:%?\"[^\"\\n]+\"|" + step + "(?:/" + step + ")*)"

# Code that gives a node: a literal path, a call or a variable, and calls on it.
static func _node_expression() -> String:
    return "(?:" + _path_literal() + "|" + _CALL + "|(?:(?:self|this)\\.)?" + _NAME + ")(?:\\.(?:" + _CALL + "))*"

# Literal node paths in GDScript ($A/B, %Name, get_node("A/B")) and C# (GetNode<T>("A/B")).
static func script_node_paths(source: String) -> PackedStringArray:
    var paths := PackedStringArray()
    for reference in script_node_references(source, _node_variables(source, {})):
        paths.append(reference.path)
    return paths

# The same paths with the one they start from: {through, path}. `through` is empty for the node that
# holds the script, and leads to another one in box.get_node("A") when `box` is a node of the scene.
static func script_node_references(source: String, variables: Dictionary) -> Array:
    var references := []
    var pattern := RegEx.create_from_string("(" + _path_literal() + ")|(?:get_node|get_node_or_null|has_node|GetNode|GetNodeOrNull|HasNode)(?:<[^>\\n]*>)?\\(\\s*[\\^&]?\"([^\"\\n]+)\"")
    var receiver := RegEx.create_from_string("(?<![A-Za-z0-9_.$/%\")\\]\\x{80}-\\x{10FFFF}])(" + _node_expression() + ")\\.$")
    for line in _code_lines(source):
        for found in pattern.search_all(line):
            if not found.get_string(1).is_empty():
                references.append({"through": "", "path": _literal_path(found.get_string(1))})
                continue
            var starts := []
            var before: String = line.left(found.get_start())
            if before.ends_with("."):
                var from := receiver.search(before)
                if from != null:
                    starts = _node_paths_of(from.get_string(1), variables, 0)
            for start in starts if not starts.is_empty() else [""]:
                references.append({"through": start, "path": found.get_string(2)})
    return references

static func _code_lines(source: String) -> Array:
    return Array(source.split("\n")).filter(func(line): return not (line.strip_edges().begins_with("#") or line.strip_edges().begins_with("//")))

# $A/B and $"A/B" to A/B, %Name and %"Name" to %Name.
static func _literal_path(literal: String) -> String:
    return literal.trim_prefix("$").replace("\"", "")

# Every variable that the code sets to a node: {name: [expression]}.
static func _node_variables(source: String, variables: Dictionary) -> Dictionary:
    var pattern := RegEx.create_from_string("(?:^|[\\s.])(" + _NAME + ")\\s*(?::\\s*[A-Za-z0-9_.]*\\s*)?=\\s*(" + _node_expression() + ")\\s*(?:as\\s+[A-Za-z0-9_.]+\\s*)?(?:;.*|#.*|//.*)?$")
    for line in _code_lines(source):
        var found := pattern.search(line)
        if found != null:
            variables.get_or_add(found.get_string(1), []).append(found.get_string(2))
    return variables

# The paths, from the node that holds the script, that an expression can lead to.
static func _node_paths_of(expression: String, variables: Dictionary, depth: int) -> Array:
    var paths := [""]
    for found in RegEx.create_from_string(_path_literal() + "|" + _CALL + "|" + _NAME).search_all(expression):
        var step: String = found.get_string()
        if step in ["self", "this"]:
            continue
        if step.contains("("):
            var name := step.get_slice("\"", 1) if step.contains("\"") else ".."
            paths = paths.map(func(path): return name if path.is_empty() else path + "/" + name)
        elif step.begins_with("$") or step.begins_with("%"):
            paths = [_literal_path(step)]
        elif variables.has(step) and depth < 8:
            paths = []
            for value in variables[step]:
                for path in _node_paths_of(value, variables, depth + 1):
                    if not path in paths and paths.size() < 16: paths.append(path)
        else:
            return []
    return paths

static func _add(result: Dictionary, op: String, node: Node, base: Node, path: NodePath, entry: Dictionary, label: String) -> void:
    if not _breaks(node, op, base, path):
        return
    if op == "node.remove":
        result.blocking.append(label)
        return
    entry["base"] = base
    entry["path"] = path
    entry["old_name"] = str(node.name)
    entry["node"] = node
    entry["target"] = base.get_node_or_null(_names_only(path))
    result.fixable.append(entry)

# Whether `path`, read from `base`, stops leading to the same node after the operation on `node`.
static func _breaks(node: Node, op: String, base: Node, path: NodePath) -> bool:
    if base == null or path.is_empty() or path.is_absolute() or path.get_name_count() == 0:
        return false
    var target := base.get_node_or_null(_names_only(path))
    if target == null:
        return false
    var target_inside := target == node or node.is_ancestor_of(target)
    var base_inside := base == node or node.is_ancestor_of(base)
    match op:
        "node.remove":
            return target_inside and not base_inside
        "node.rename":
            return target_inside and (str(node.name) in _segments(path) or "%" + str(node.name) in _segments(path))
        "node.reparent":
            return target_inside != base_inside and not str(path).begins_with("%")
    return false

static func _segments(path: NodePath) -> PackedStringArray:
    var names := PackedStringArray()
    for index in range(path.get_name_count()):
        names.append(str(path.get_name(index)))
    return names

static func _names_only(path: NodePath) -> NodePath:
    return NodePath("/".join(_segments(path)))

# Rewrite the fixable references after the change; returns the scene paths of the nodes updated,
# as many as a result can list next to the changed node.
static func apply_references(root: Node, fixable: Array) -> Array:
    var updated := {}
    for entry in fixable:
        var names := str(entry.base.get_path_to(entry.target))
        if str(entry.path).contains("%"):
            var segments := _segments(entry.path)
            for index in range(segments.size()):
                if segments[index].trim_prefix("%") == entry.old_name:
                    segments[index] = segments[index].replace(entry.old_name, str(entry.node.name))
            names = "/".join(segments)
        var suffix := str(entry.path.get_concatenated_subnames())
        var path := NodePath(names if suffix.is_empty() else names + ":" + suffix)
        match entry.kind:
            "property":
                entry.holder.set(entry.property, path)
            "element":
                var values: Array = entry.holder.get(entry.property).duplicate()
                values[entry.index] = path
                entry.holder.set(entry.property, values)
            "track":
                entry.animation.track_set_path(entry.track, path)
        updated[str(root.get_path_to(entry.holder))] = true
    return updated.keys().filter(func(path): return path.length() <= 240).slice(0, MAX_REPORTED)

static func broken_references(root: Node, node: Node, blocking: PackedStringArray) -> Dictionary:
    return as_error({"reason": "broken_references", "subject": root.get_path_to(node), "names": Array(blocking)})

# What stopped Godot from opening a scene, as an error response a person can act on.
static func open_failure(path: String) -> Dictionary:
    var file := FileAccess.open(path, FileAccess.READ)
    if file != null and path.get_extension() == "tscn" and " format=2]" in file.get_line():
        return as_error({"reason": "needs_conversion", "subject": path})
    var missing := []
    var seen := {}
    var pending: Array[String] = [path]
    while not pending.is_empty() and seen.size() < 512:
        var current: String = pending.pop_back()
        if seen.has(current):
            continue
        seen[current] = true
        for dependency in ResourceLoader.get_dependencies(current):
            var needed := dependency_path(dependency)
            if needed.ends_with(".cs") and not ClassDB.class_exists("CSharpScript"):
                return as_error({"reason": "needs_dotnet", "subject": path})
            if not FileAccess.file_exists(needed):
                if needed not in missing: missing.append(needed)
            elif needed.get_extension() in ["tscn", "tres"]:
                pending.append(needed)
    if missing.is_empty():
        return {"_error": "Godot did not open %s; its Output panel says why" % path, "_code": "backend_failed"}
    return as_error({"reason": "missing_files", "subject": path, "names": missing})

# get_dependencies() returns "path" or "uid::type::fallback path".
static func dependency_path(dependency: String) -> String:
    var parts := dependency.split("::")
    var uid := ResourceUID.text_to_id(parts[0]) if parts[0].begins_with("uid://") else ResourceUID.INVALID_ID
    if uid != ResourceUID.INVALID_ID and ResourceUID.has_id(uid):
        return ResourceUID.get_id_path(uid)
    return parts[parts.size() - 1]

# Modification times of the project's own files, to report what a save really wrote.
static func file_times() -> Dictionary:
    var times := {}
    var pending: Array[String] = ["res://"]
    while not pending.is_empty() and times.size() < MAX_FILES:
        var folder: String = pending.pop_back()
        for file in DirAccess.get_files_at(folder):
            var path := folder.path_join(file)
            times[path] = FileAccess.get_modified_time(path)
        for child in DirAccess.get_directories_at(folder):
            if not child.begins_with("."):
                pending.append(folder.path_join(child))
    return times

# Files other than the scene that changed since `before`.
static func rewritten_files(before: Dictionary, scene: String) -> Array[String]:
    var changed: Array[String] = []
    var after := file_times()
    for path in after:
        if path != scene and path.length() <= 240 and after[path] != before.get(path, -1):
            changed.append(path)
    changed.sort()
    return changed.slice(0, MAX_REPORTED)
