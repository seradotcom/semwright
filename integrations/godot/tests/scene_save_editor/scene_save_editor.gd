@tool
extends EditorPlugin
# A scene-only save in the open editor: Godot must take the write for its own. Otherwise it offers to
# reload the scene, and a reload drops the work that is not saved yet.
const SaveOps = preload("res://addons/semwright/ops/scene_save_ops.gd")
const FOLDER := "res://scene_save_editor_fixture"
class Context extends RefCounted:
    func _safe_res(path: String) -> bool:
        return path.begins_with(FOLDER + "/")
    func _error(code: String, message: String) -> Dictionary:
        return {"_error": message, "_code": code}
var failures: Array[String] = []
func check(condition: bool, label: String) -> void:
    if not condition: failures.append(label)
func write(file: String, text: String) -> void:
    var stream := FileAccess.open(FOLDER.path_join(file), FileAccess.WRITE)
    stream.store_string(text)
    stream.close()
func _enter_tree() -> void:
    run.call_deferred()
func wait(seconds: float) -> void:
    await get_tree().create_timer(seconds).timeout
# Godot looks for files changed by others when its window gets the focus back.
func offers_to_reload() -> bool:
    get_tree().root.propagate_notification(NOTIFICATION_APPLICATION_FOCUS_IN)
    await wait(0.5)
    var pending: Array[Node] = [get_tree().root]
    while not pending.is_empty():
        var node: Node = pending.pop_back()
        if node is ConfirmationDialog and node.visible: return true
        pending.append_array(node.get_children(true))
    return false
# A person who types in Godot's own script or shader editor and has not saved yet.
func check_half_typed(root: Node, file: String) -> void:
    var code := load(FOLDER.path_join(file))
    if code is Script: EditorInterface.edit_script(code)
    else: EditorInterface.edit_resource(code)
    await wait(0.5)
    var typed: CodeEdit
    for editor in EditorInterface.get_base_control().find_children("*", "CodeEdit", true, false):
        if editor.text.contains("MARK"): typed = editor
    check(typed != null, "%s is open" % file)
    if typed == null: return
    typed.insert_text_at_caret("\n")
    await wait(0.5)
    var hashes := [FOLDER.path_join(file), str(root.scene_file_path)].map(FileAccess.get_sha256)
    var refused := SaveOps.save_scene_only(Context.new(), root, false)
    check(refused.get("_refusal", {}).get("names") == [FOLDER.path_join(file)], "half typed %s refuses the save: %s" % [file, refused])
    check(hashes == [FOLDER.path_join(file), str(root.scene_file_path)].map(FileAccess.get_sha256), "neither %s nor the scene is written" % file)
    typed.undo()
    await wait(0.5)
    EditorInterface.set_object_edited(code, false)
# Godot reports success for these saves. Neither may count as one.
func check_not_written() -> void:
    # Godot writes a longer name next to the file first, and no system takes one of over 255 characters.
    var path := FOLDER.path_join("n".repeat(245) + ".tscn")
    write("n.tscn", "[gd_scene format=3]\n\n[node name=\"Root\" type=\"Node3D\"]\n")
    DirAccess.rename_absolute(FOLDER + "/n.tscn", path)
    EditorInterface.open_scene_from_path(path)
    await wait(1.2)
    var root := EditorInterface.get_edited_scene_root()
    check(root != null and root.scene_file_path == path, "the editor opened the scene that cannot be written")
    if root == null or root.scene_file_path != path: return
    var hash := FileAccess.get_sha256(path)
    var clean := SaveOps.save_scene_only(Context.new(), root, false)
    check(clean.get("_code") == "backend_failed", "a scene without changes that is not written fails: %s" % [clean])
    root.position.x = 5
    var failed := SaveOps.save_scene_only(Context.new(), root, false)
    check(failed.get("_code") == "backend_failed", "a scene that is not written fails: %s" % [failed])
    check(not SaveOps.write_open_scene(path), "a normal save that is not written fails")
    check(FileAccess.get_sha256(path) == hash and path in EditorInterface.get_unsaved_scenes(), "the file is as it was and the scene is unsaved")
    # Godot writes the new scene next to its file and then cannot put it in place. It even counts the
    # scene as saved. On Windows, because the file is in use. On Linux, because it is a link to
    # another file system.
    path = FOLDER + "/held.tscn"
    write("held.tscn", "[gd_scene format=3]\n\n[node name=\"Root\" type=\"Node3D\"]\n")
    var elsewhere := "/dev/shm/semwright-held-%d.tscn" % OS.get_process_id()
    if OS.get_name() == "Linux":
        DirAccess.copy_absolute(path, elsewhere)
        DirAccess.remove_absolute(path)
        DirAccess.open(FOLDER).create_link(elsewhere, path)
    elif OS.get_name() != "Windows": return
    EditorInterface.open_scene_from_path(path)
    await wait(1.2)
    root = EditorInterface.get_edited_scene_root()
    check(root != null and root.scene_file_path == path, "the editor opened the scene that is held")
    if root == null or root.scene_file_path != path: return
    root.position.x = 5
    var holder := FileAccess.open(path, FileAccess.READ)
    failed = SaveOps.save_scene_only(Context.new(), root, false)
    holder.close()
    check(failed.get("_code") == "backend_failed", "a scene that cannot replace its file fails: %s" % [failed])
    check(not FileAccess.get_file_as_string(path).contains("5, 0, 0)") and path in EditorInterface.get_unsaved_scenes(), "the held file is as it was and the scene is unsaved")
    if OS.get_name() == "Linux": DirAccess.remove_absolute(elsewhere)
func run() -> void:
    DirAccess.make_dir_recursive_absolute(ProjectSettings.globalize_path(FOLDER))
    write("paint.tres", "[gd_resource type=\"StandardMaterial3D\" load_steps=2 format=3]\n\n[sub_resource type=\"GradientTexture1D\" id=\"T\"]\nwidth = 32\n\n[resource]\nroughness = 0.7\nalbedo_texture = SubResource(\"T\")\n")
    write("sky.tres", "[gd_resource type=\"Environment\" format=3]\n\n[resource]\n")
    write("half.gd", "extends Node3D\n# MARK\n")
    write("half.gdshader", "shader_type spatial;\n// MARK\n")
    write("lamp.tscn", "[gd_scene format=3]\n\n[node name=\"Lamp\" type=\"Node3D\"]\n\n[node name=\"Bulb\" type=\"Node3D\" parent=\".\"]\n")
    write("scene.tscn", "[gd_scene load_steps=3 format=3]\n\n[ext_resource type=\"Material\" path=\"" + FOLDER + "/paint.tres\" id=\"1\"]\n[ext_resource type=\"PackedScene\" path=\"" + FOLDER + "/lamp.tscn\" id=\"2\"]\n\n[node name=\"Root\" type=\"Node3D\"]\n\n[node name=\"Box\" type=\"MeshInstance3D\" parent=\".\"]\nmaterial_override = ExtResource(\"1\")\n\n[node name=\"Lamp\" parent=\".\" instance=ExtResource(\"2\")]\n")
    var path := FOLDER + "/scene.tscn"
    var paint_file := FOLDER + "/paint.tres"
    while EditorInterface.get_resource_filesystem().is_scanning(): await get_tree().process_frame
    EditorInterface.open_scene_from_path(path)
    # File times count in seconds, so the save has to come at least one after the file was made.
    await wait(2.0)
    var root := EditorInterface.get_edited_scene_root()
    check(root != null and root.scene_file_path == path, "the editor opened the scene")
    if root != null and root.scene_file_path == path:
        check(not await offers_to_reload(), "nothing to reload before the save")
        for file in ["half.gd", "half.gdshader"]:
            await check_half_typed(root, file)
        var paint: StandardMaterial3D = root.get_node("Box").material_override
        var paint_hash := FileAccess.get_sha256(paint_file)
        var lamp_hash := FileAccess.get_sha256(FOLDER + "/lamp.tscn")
        # The project's default environment, which Godot writes with every scene.
        var sky: Environment = load(FOLDER + "/sky.tres")
        var sky_hash := FileAccess.get_sha256(FOLDER + "/sky.tres")
        get_tree().root.world_3d.fallback_environment = sky
        sky.ambient_light_energy = 0.5
        EditorInterface.set_object_edited(sky, true)
        root.position.x = 5
        root.get_node("Lamp").position.y = 3
        EditorInterface.mark_scene_as_unsaved()
        paint.roughness = 0.2
        EditorInterface.set_object_edited(paint, true)
        paint.albedo_texture.width = 64
        EditorInterface.set_object_edited(paint.albedo_texture, true)
        # More resources than the search goes through. Godot would write an edited one it did not reach.
        var written := FileAccess.get_sha256(path)
        paint.set_meta("many", range(SaveOps.MAX_VALUES).map(func(_index): return Resource.new()))
        var too_many := SaveOps.save_scene_only(Context.new(), root, false)
        paint.remove_meta("many")
        check(too_many.get("_code") == "resource_exhausted", "too many resources refuse the save: %s" % [too_many])
        check(not SaveOps._edited_in_other_files(path, 0).complete, "the search ends at its time limit")
        check(FileAccess.get_sha256(path) == written and FileAccess.get_sha256(paint_file) == paint_hash, "nothing is written after a search that did not finish")
        var saved := SaveOps.save_scene_only(Context.new(), root, false)
        check(saved.get("applied", false), "scene-only save succeeds: %s" % [saved])
        check(FileAccess.get_file_as_string(path).contains("5, 0, 0)"), "the change is in the scene file")
        check(FileAccess.get_file_as_string(path).contains("3, 0)"), "the change to the instance is in the scene file")
        check(FileAccess.get_sha256(FOLDER + "/lamp.tscn") == lamp_hash, "the instanced scene's file is not written")
        check(not path in EditorInterface.get_unsaved_scenes(), "the editor knows that the scene is saved")
        check(FileAccess.get_sha256(paint_file) == paint_hash, "the material's file is not written")
        check(EditorInterface.is_object_edited(paint) and EditorInterface.is_object_edited(paint.albedo_texture), "the material still counts as edited")
        check(is_equal_approx(paint.roughness, 0.2), "the material's edit is still open")
        check(FileAccess.get_sha256(FOLDER + "/sky.tres") == sky_hash, "the default environment's file is not written")
        check(EditorInterface.is_object_edited(sky) and get_tree().root.world_3d.fallback_environment == sky, "the default environment is in place and still counts as edited")
        await wait(1.2)
        check(not await offers_to_reload(), "Godot does not offer to reload its own save")
        # The person's normal save writes what was set aside.
        root.position.x = 6
        EditorInterface.mark_scene_as_unsaved()
        check(EditorInterface.save_scene() == OK, "a normal save succeeds")
        check(FileAccess.get_file_as_string(paint_file).contains("roughness = 0.2"), "a normal save writes the material")
        check(FileAccess.get_sha256(FOLDER + "/sky.tres") != sky_hash, "a normal save writes the default environment")
        get_tree().root.world_3d.fallback_environment = null
        await check_not_written()
    if failures.is_empty():
        print("SCENE_SAVE_EDITOR_FIXTURE_TESTS PASS: known to the editor, nothing to reload, external edits kept and not written, failed writes reported")
    else:
        for failure in failures: push_error(failure)
    get_tree().quit(0 if failures.is_empty() else 1)
