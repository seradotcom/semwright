@tool
extends RefCounted

const PersistenceOps = preload("res://addons/semwright/ops/persistence_ops.gd")
const LostSettingsOps = preload("res://addons/semwright/ops/lost_settings_ops.gd")

# Explicit conservative mode: only the existing scene file is saved.
const MAX_NODES := 4000
const MAX_RESOURCES := 512
const MAX_VALUES := 65536
const MAX_DEPTH := 32
const MAX_HASH_BYTES := 268435456
const MAX_ELAPSED_MS := 5000
const NOT_WRITTEN := "Godot did not finish writing the scene file. The changes are still open and unsaved in the editor, which shows the cause; inspect the file before retry"

static func save_scene_only(ctx, root: Node, dry_run: bool) -> Dictionary:
    if root == null: return ctx._error("not_found", "no edited scene")
    var path := str(root.scene_file_path)
    if not ctx._safe_res(path) or not path.ends_with(".tscn") or path.contains("::"):
        return ctx._error("invalid_argument", "scene-only save requires an existing canonical scene .tscn path")
    if not FileAccess.file_exists(path): return ctx._error("not_found", "scene-only save requires an existing scene file")
    if _is_open(root): return _save_open_scene(ctx, root, path, dry_run)
    var started := Time.get_ticks_msec()
    var nodes: Array[Node] = [root]
    var values: Array = []
    var index := 0
    while index < nodes.size():
        if nodes.size() > MAX_NODES: return ctx._error("resource_exhausted", "scene node budget exceeded")
        var node: Node = nodes[index]
        index += 1
        if node != root and (node.owner != root or not node.scene_file_path.is_empty()):
            return ctx._error("unsupported", "scene-only save requires every descendant owned by root and no nested scene instances")
        for property in node.get_property_list():
            if int(property.get("usage", 0)) & PROPERTY_USAGE_STORAGE != 0:
                values.append({"value":node.get(str(property.name)),"depth":0})
        if values.size() > MAX_VALUES: return ctx._error("resource_exhausted", "scene stored-value budget exceeded")
        for child in node.get_children(): nodes.append(child)
        if Time.get_ticks_msec() - started > MAX_ELAPSED_MS: return ctx._error("resource_exhausted", "scene preflight time budget exceeded")
    var resources := {}
    var hashes := {}
    var count := 0
    var total_bytes := 0
    while not values.is_empty():
        var entry: Dictionary = values.pop_back()
        var value = entry.value
        var depth: int = entry.depth
        count += 1
        if count + values.size() > MAX_VALUES or depth > MAX_DEPTH:
            return ctx._error("resource_exhausted", "scene resource traversal budget exceeded")
        if value is Resource:
            var identity: int = value.get_instance_id()
            if resources.has(identity): continue
            resources[identity] = true
            if resources.size() > MAX_RESOURCES: return ctx._error("resource_exhausted", "scene resource count exceeded")
            var resource_path: String = value.resource_path
            if not resource_path.is_empty() and not resource_path.contains("::") and resource_path != path:
                if not ctx._safe_res(resource_path) or not FileAccess.file_exists(resource_path):
                    return ctx._error("unsupported", "external resource must be a readable canonical project file")
                if not hashes.has(resource_path):
                    var file := FileAccess.open(resource_path, FileAccess.READ)
                    if file == null: return ctx._error("backend_failed", "external resource cannot be opened")
                    total_bytes += file.get_length()
                    file.close()
                    if total_bytes > MAX_HASH_BYTES: return ctx._error("resource_exhausted", "external resource hash budget exceeded")
                    var digest := FileAccess.get_sha256(resource_path)
                    if digest.length() != 64: return ctx._error("backend_failed", "external resource hash failed")
                    hashes[resource_path] = digest
            for property in value.get_property_list():
                if int(property.get("usage", 0)) & PROPERTY_USAGE_STORAGE != 0:
                    values.append({"value":value.get(str(property.name)),"depth":depth+1})
        elif value is Array:
            if count + values.size() + value.size() > MAX_VALUES: return ctx._error("resource_exhausted", "scene array budget exceeded")
            for child in value: values.append({"value":child,"depth":depth+1})
        elif value is Dictionary:
            if count + values.size() + value.size()*2 > MAX_VALUES: return ctx._error("resource_exhausted", "scene dictionary budget exceeded")
            for key in value:
                values.append({"value":key,"depth":depth+1})
                values.append({"value":value[key],"depth":depth+1})
        if Time.get_ticks_msec() - started > MAX_ELAPSED_MS: return ctx._error("resource_exhausted", "scene resource preflight time budget exceeded")
    var packed := PackedScene.new()
    if packed.pack(root) != OK: return ctx._error("backend_failed", "scene-only pack failed; no file save attempted")
    var state := packed.get_state()
    if PersistenceOps.base_state(state) != null or state.get_node_count() != nodes.size():
        return ctx._error("unsupported", "scene-only save does not support inheritance or omitted ownership")
    for i in range(state.get_node_count()):
        if state.get_node_instance(i) != null or state.is_node_instance_placeholder(i):
            return ctx._error("unsupported", "scene-only save does not support scene instances or placeholders")
    if Time.get_ticks_msec() - started > MAX_ELAPSED_MS: return ctx._error("resource_exhausted", "scene pack time budget exceeded; no file save attempted")
    if dry_run: return {"applied":false,"path":path,"external_resources":hashes.size(),"node_count":nodes.size()}
    # Flags0: no bundling, external save, UID rewrite, or resource-path takeover.
    var error := ResourceSaver.save(packed, path, 0)
    if error != OK: return ctx._error("backend_failed", "scene-only save failed; inspect scene bytes before retry")
    for resource_path in hashes:
        if FileAccess.get_sha256(resource_path) != hashes[resource_path]:
            return ctx._error("backend_failed", "external resource changed during scene-only save; result rejected, files preserved")
    if Time.get_ticks_msec() - started > MAX_ELAPSED_MS:
        return ctx._error("resource_exhausted", "scene-only save deadline exceeded after write; inspect scene bytes before retry")
    return {"applied":true,"path":path,"external_resources":hashes.size(),"node_count":nodes.size()}

# Before Godot 4.6 an add-on cannot set edited resources aside, so the scene's file is written here.
static func _is_open(root: Node) -> bool:
    return Engine.is_editor_hint() and EditorInterface.get_edited_scene_root() == root and EditorInterface.has_method("set_object_edited")

# The editor writes the scene it has open. After any other write Godot takes the file for changed
# outside, offers to reload it, and a reload drops all work not saved yet. The editor's save also
# writes every edited resource kept in a file of its own, so those are set aside while it saves.
static func _save_open_scene(ctx, root: Node, path: String, dry_run: bool) -> Dictionary:
    var deadline := Time.get_ticks_msec() + MAX_ELAPSED_MS
    var refused := LostSettingsOps.guard([root])
    if not refused.is_empty(): return refused
    var before := PersistenceOps.file_times()
    if before.size() >= PersistenceOps.MAX_FILES:
        return ctx._error("resource_exhausted", "the project has too many files to keep this save to the scene; nothing was saved")
    var found := _edited_in_other_files(path, deadline)
    var set_aside: Array[Resource] = found.edited
    var code := _unsaved_code(set_aside, path)
    if not code.is_empty(): return PersistenceOps.as_error({"reason": "unsaved_code", "subject": path, "names": code})
    # Godot would write an edited resource that was not reached.
    if not found.complete or Time.get_ticks_msec() > deadline:
        return ctx._error("resource_exhausted", "the project has too many loaded resources to keep this save to the scene; nothing was saved")
    var result := {"applied":not dry_run,"path":path}
    if dry_run: return result
    # Godot writes the project's default environment with every scene, edited or not.
    var world := EditorInterface.get_base_control().get_tree().root.world_3d
    var environment := world.fallback_environment
    world.fallback_environment = null
    for resource in set_aside: EditorInterface.call("set_object_edited", resource, false)
    var written := write_open_scene(path)
    world.fallback_environment = environment
    for resource in set_aside: EditorInterface.call("set_object_edited", resource, true)
    if not written: return ctx._error("backend_failed", NOT_WRITTEN)
    var others := PersistenceOps.rewritten_files(before, path)
    if not others.is_empty():
        return ctx._error("backend_failed", "Godot also wrote other files during the scene-only save: %s" % ", ".join(others))
    return result

# Saves the scene open in the editor and says whether Godot really wrote it. save_scene() returns OK
# whatever happens after it starts, and Godot tells only the person at the editor. A scene that could
# not be packed or written still counts as unsaved. One that was written next to its file, but could
# not replace it because another program holds it, counts as saved, so the file is checked as well.
static func write_open_scene(path: String) -> bool:
    var modified := FileAccess.get_modified_time(path)
    var hash := FileAccess.get_sha256(path)
    # File times count in seconds. A scene without changes gets the same bytes again, so its new time
    # has to be a different one.
    if modified >= int(Time.get_unix_time_from_system()): OS.delay_msec(1100)
    EditorInterface.mark_scene_as_unsaved()
    if EditorInterface.save_scene() != OK: return false
    if FileAccess.get_modified_time(path) == modified and FileAccess.get_sha256(path) == hash:
        EditorInterface.mark_scene_as_unsaved()
        return false
    # New in Godot 4.7.
    return not EditorInterface.has_method("get_unsaved_scenes") or not path in EditorInterface.call("get_unsaved_scenes")

# Files of scripts and shaders with unsaved changes. Godot's own editors write what a person has
# typed there with any scene, edited or not.
static func _unsaved_code(edited: Array[Resource], scene: String) -> Array[String]:
    var files: Array[String] = []
    for resource in edited:
        if resource is Shader or resource is ShaderInclude: files.append(resource.resource_path)
    var scripts := EditorInterface.get_script_editor()
    if not scripts.has_method("get_unsaved_files"):
        # Godot 4.6 does not say which files they are.
        for open in scripts.get_open_script_editors():
            var text := open.get_base_editor() as TextEdit
            if text != null and text.get_version() != text.get_saved_version(): files.append("a file open in the script editor")
        return files
    for file in scripts.call("get_unsaved_files"):
        # A script stored in this scene belongs to the scene's own file.
        if not file in files and not file.begins_with(scene + "::"): files.append(file)
    return files

# Resources with unsaved edits that Godot has loaded from other files of the project, and the
# resources stored inside them. `complete` is false when a limit ended the search.
static func _edited_in_other_files(scene: String, deadline: int) -> Dictionary:
    var edited: Array[Resource] = []
    var seen := {}
    var pending: Array = []
    for file in PersistenceOps.file_times():
        if file != scene and ResourceLoader.has_cached(file): pending.append(ResourceLoader.get_cached_ref(file))
    while not pending.is_empty():
        if seen.size() >= MAX_VALUES or Time.get_ticks_msec() > deadline: return {"edited": edited, "complete": false}
        var value = pending.pop_back()
        if value is Array: pending.append_array(value)
        elif value is Dictionary: pending.append_array(value.keys() + value.values())
        # Godot never writes another scene here.
        elif value is Resource and not value is PackedScene and not seen.has(value.get_instance_id()):
            seen[value.get_instance_id()] = true
            if EditorInterface.call("is_object_edited", value): edited.append(value)
            for property in value.get_property_list():
                if int(property.get("usage", 0)) & PROPERTY_USAGE_STORAGE != 0: pending.append(value.get(str(property.name)))
    return {"edited": edited, "complete": true}
