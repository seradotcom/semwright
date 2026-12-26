extends SceneTree
# Settings that a scene keeps for nodes of a scene it inherits or instances, after that scene
# changed: what a save would erase is found, and nothing else is.
const LostSettingsOps = preload("res://addons/semwright/ops/lost_settings_ops.gd")
const FOLDER := "res://lost_settings_fixture"
const HEAD := "[gd_scene format=3]\n\n[ext_resource type=\"PackedScene\" path=\"" + FOLDER + "/%s.tscn\" id=\"1\"]\n\n"
var failures: Array[String] = []
func check(condition: bool, label: String) -> void:
    if not condition: failures.append(label)
func _initialize() -> void:
    call_deferred("run")
func write(file: String, text: String) -> void:
    var stream := FileAccess.open(FOLDER.path_join(file), FileAccess.WRITE)
    stream.store_string(text)
    stream.close()
    if ResourceLoader.has_cached(FOLDER.path_join(file)):
        ResourceLoader.load(FOLDER.path_join(file), "PackedScene", ResourceLoader.CACHE_MODE_REPLACE)
func open(file: String) -> Node:
    return (ResourceLoader.load(FOLDER.path_join(file), "PackedScene", ResourceLoader.CACHE_MODE_REPLACE) as PackedScene).instantiate(PackedScene.GEN_EDIT_STATE_MAIN)
func found(scene: Node) -> Array:
    var names: Array = LostSettingsOps.find(scene).get("names", [])
    names.sort()
    return names
func lamp(name: String, type: String, id: int) -> String:
    return "[node name=\"%s\" type=\"%s\" parent=\".\" unique_id=%d]\n\n[node name=\"Bulb\" type=\"Node3D\" parent=\"%s\" unique_id=%d]\n\n" % [name, type, id, name, id + 1]
func model(lamps: String) -> void:
    write("model.tscn", "[gd_scene format=3]\n\n[node name=\"Model\" type=\"Node3D\" unique_id=10]\n\n" + lamps)
# Settings for every lamp of the model at `at`, the way Godot writes them.
func settings(at: String, above: String) -> String:
    var text := ""
    for entry in [["A", 20], ["B", 30], ["C", 40]]:
        var parent: String = at if not at.is_empty() else "."
        var node: String = entry[0] if at.is_empty() else at + "/" + entry[0]
        var path: String = above if not above.is_empty() else "10"
        text += "[node name=\"%s\" parent=\"%s\" parent_id_path=PackedInt32Array(%s) index=\"0\" unique_id=%d]\nlight_energy = 7.0\n\n" % [entry[0], parent, path, entry[1]]
        text += "[node name=\"Bulb\" parent=\"%s\" parent_id_path=PackedInt32Array(%s) index=\"0\" unique_id=%d]\nvisible = false\n\n" % [node, (above + ", " if not above.is_empty() else "") + str(entry[1]), entry[1] + 1]
    return text
func run() -> void:
    DirAccess.make_dir_recursive_absolute(ProjectSettings.globalize_path(FOLDER))
    var all := lamp("A", "OmniLight3D", 20) + lamp("B", "OmniLight3D", 30) + lamp("C", "OmniLight3D", 40)
    model(all)
    write("inherits.tscn", HEAD % "model" + "[node name=\"Model\" instance=ExtResource(\"1\")]\n\n" + settings("", ""))
    write("holds.tscn", HEAD % "model" + "[node name=\"Room\" type=\"Node3D\" unique_id=1]\n\n[node name=\"One\" parent=\".\" unique_id=2 instance=ExtResource(\"1\")]\n\n[node name=\"Two\" parent=\".\" unique_id=3 instance=ExtResource(\"1\")]\n\n" + settings("One", "2") + "[editable path=\"One\"]\n")
    # The settings here belong to a model two scenes further in.
    write("house.tscn", HEAD % "holds" + "[node name=\"House\" type=\"Node3D\" unique_id=4]\n\n[node name=\"Room\" parent=\".\" unique_id=5 instance=ExtResource(\"1\")]\n\n" + settings("Room/Two", "5, 3") + "[editable path=\"Room\"]\n[editable path=\"Room/Two\"]\n")
    # An unchanged heir of the scene that has the settings.
    write("heir.tscn", HEAD % "inherits" + "[node name=\"Model\" instance=ExtResource(\"1\")]\n")
    for file in ["inherits.tscn", "holds.tscn", "house.tscn", "heir.tscn"]:
        var scene := open(file)
        check(found(scene).is_empty(), "nothing is lost while the model is the same: %s %s" % [file, found(scene)])
        scene.free()

    # A stays, B is gone and C is no longer a light.
    model(lamp("A", "OmniLight3D", 20) + lamp("C", "Node3D", 40))
    for entry in [["inherits.tscn", ""], ["holds.tscn", "One/"], ["house.tscn", "Room/Two/"]]:
        var scene := open(entry[0])
        var lost := LostSettingsOps.find(scene)
        var expected := [entry[1] + "B", entry[1] + "B/Bulb", entry[1] + "C:light_energy"]
        check(found(scene) == expected, "what the model no longer has is found: %s %s" % [entry[0], lost])
        var source: String = "holds.tscn" if entry[0] == "house.tscn" else "model.tscn"
        check(lost.get("file", "") == FOLDER.path_join(source), "the file that changed is named: %s" % [lost])
        var error := LostSettingsOps.guard([scene])
        check(error.get("_code", "") == "permission_denied" and error._refusal.reason == "lost_settings" and error._refusal.count == 3, "the save is refused: %s" % [error])
        check(LostSettingsOps.report(scene).get("count", 0) == 3, "opening the scene reports it")
        # What the check predicts is what Godot does.
        var packed := PackedScene.new()
        packed.pack(scene)
        ResourceSaver.save(packed, FOLDER.path_join("saved_" + entry[0]))
        var saved := FileAccess.get_file_as_string(FOLDER.path_join("saved_" + entry[0]))
        check(saved.count("light_energy") == 1 and saved.count("visible = false") == 2, "Godot erases exactly those settings: %s" % saved)
        scene.free()
    var heir := open("heir.tscn")
    check(found(heir).is_empty(), "a scene is not refused for what another file would lose")
    heir.free()

    # The person deletes the instance: its settings go with it on purpose.
    var room := open("holds.tscn")
    room.get_node("One").free()
    check(found(room).is_empty(), "settings of an instance removed in the open scene are not lost work: %s" % [found(room)])
    room.free()
    room = open("holds.tscn")
    room.get_node("One").name = "First"
    check(found(room).size() == 3, "a renamed instance still loses its settings: %s" % [found(room)])
    room.free()

    # Godot follows renamed nodes by their id since 4.6, so nothing is lost. Older versions erase them.
    var follows: bool = Engine.get_version_info().hex >= 0x040600
    model(lamp("Lamp", "OmniLight3D", 20) + lamp("B", "OmniLight3D", 30) + lamp("C", "OmniLight3D", 40))
    for file in ["inherits.tscn", "holds.tscn", "house.tscn"]:
        var scene := open(file)
        check(found(scene).is_empty() == follows, "a renamed node keeps its settings since Godot 4.6: %s %s" % [file, found(scene)])
        var packed := PackedScene.new()
        packed.pack(scene)
        ResourceSaver.save(packed, FOLDER.path_join("renamed_" + file))
        var kept := FileAccess.get_file_as_string(FOLDER.path_join("renamed_" + file)).count("light_energy")
        check(kept == (3 if follows else 2), "Godot does the same with a renamed node: %s %d" % [file, kept])
        scene.free()

    if failures.is_empty():
        print("LOST_SETTINGS_FIXTURE_TESTS PASS: inherited, instanced and nested scenes")
        quit(0)
    else:
        for failed in failures: printerr("LOST_SETTINGS_FIXTURE_TESTS FAIL: " + failed)
        quit(1)
