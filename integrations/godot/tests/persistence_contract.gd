extends SceneTree
# Edits to a project that relies on instanced and inherited scenes: what Godot would not save is
# refused, and paths that lead to a renamed, moved or removed node are rewritten or reported.
const PersistenceOps = preload("res://addons/semwright/ops/persistence_ops.gd")
const FOLDER := "res://persistence_fixture"
var failures: Array[String] = []
func check(condition: bool, label: String) -> void:
    if not condition: failures.append(label)
func _initialize() -> void:
    call_deferred("run")
func write(file: String, text: String) -> void:
    var stream := FileAccess.open(FOLDER.path_join(file), FileAccess.WRITE)
    stream.store_string(text)
    stream.close()
func open(file: String) -> Node:
    var packed: PackedScene = ResourceLoader.load(FOLDER.path_join(file), "PackedScene", ResourceLoader.CACHE_MODE_REPLACE)
    var scene := packed.instantiate(PackedScene.GEN_EDIT_STATE_MAIN)
    root.add_child(scene)
    return scene
func refusal(scene: Node, op: String, args: Dictionary) -> Dictionary:
    return PersistenceOps.refusal(scene, op, args, func(path: String): return scene if path in ["", "."] else scene.get_node_or_null(NodePath(path)))
func run() -> void:
    DirAccess.make_dir_recursive_absolute(ProjectSettings.globalize_path(FOLDER))
    write("wheel.tscn", "[gd_scene format=3]\n\n[node name=\"Wheel\" type=\"Node2D\"]\n\n[node name=\"Rim\" type=\"Node2D\" parent=\".\"]\n")
    write("holder.gd", "extends Node2D\n@export var goal: NodePath\n@export var goals: Array[NodePath]\n@export var tow: Node2D\n")
    write("reader.gd", "extends Node2D\n# $Body/Rider in a comment does not count\n@onready var light = $Body/Lamp\n")
    write("moves.tres", "[gd_resource type=\"AnimationLibrary\" format=3]\n\n[sub_resource type=\"Animation\" id=\"A\"]\ntracks/0/type = \"value\"\ntracks/0/path = NodePath(\"Body/Lamp:visible\")\ntracks/0/keys = {\n\"times\": PackedFloat32Array(0),\n\"transitions\": PackedFloat32Array(1),\n\"update\": 1,\n\"values\": [true]\n}\n\n[resource]\n_data = {\n\"blink\": SubResource(\"A\")\n}\n")
    write("car.tscn", """[gd_scene format=3]

[ext_resource type="PackedScene" path="res://persistence_fixture/wheel.tscn" id="1"]
[ext_resource type="Script" path="res://persistence_fixture/holder.gd" id="2"]
[ext_resource type="Script" path="res://persistence_fixture/reader.gd" id="3"]
[ext_resource type="AnimationLibrary" path="res://persistence_fixture/moves.tres" id="4"]

[sub_resource type="Animation" id="A"]
tracks/0/type = "value"
tracks/0/path = NodePath("Body/Rider:position")
tracks/0/keys = {
"times": PackedFloat32Array(0),
"transitions": PackedFloat32Array(1),
"update": 0,
"values": [Vector2(0, 0)]
}

[sub_resource type="AnimationLibrary" id="L"]
_data = {
"ride": SubResource("A")
}

[node name="Car" type="Node2D"]
script = ExtResource("3")

[node name="Body" type="Node2D" parent="."]

[node name="Rider" type="Node2D" parent="Body"]

[node name="Hat" type="Node2D" parent="Body/Rider"]

[node name="Lamp" type="Node2D" parent="Body"]

[node name="Trailer" type="Node2D" parent="."]

[node name="Holder" type="Node2D" parent="." node_paths=PackedStringArray("tow")]
script = ExtResource("2")
goal = NodePath("../Body/Rider/Hat")
tow = NodePath("../Trailer")
goals = Array[NodePath]([NodePath("../Body/Rider"), NodePath("../Trailer")])

[node name="Front" parent="." instance=ExtResource("1")]

[node name="Rear" parent="." instance=ExtResource("1")]

[node name="Bolt" type="Node2D" parent="Rear/Rim"]

[node name="Anim" type="AnimationPlayer" parent="."]
libraries = {
"": SubResource("L"),
"shared": ExtResource("4")
}

[editable path="Rear"]
""")
    write("race_car.tscn", "[gd_scene format=3]\n\n[ext_resource type=\"PackedScene\" path=\"res://persistence_fixture/car.tscn\" id=\"1\"]\n\n[node name=\"Car\" instance=ExtResource(\"1\")]\n\n[node name=\"Spoiler\" type=\"Node2D\" parent=\".\"]\n")

    var car := open("car.tscn")
    # Nodes inside an instanced scene are not written to this scene's file.
    check(refusal(car, "node.patch", {"target": "Front/Rim"}) == {"reason": "instanced_scene", "subject": NodePath("Front/Rim"), "file": FOLDER.path_join("wheel.tscn"), "names": [NodePath("Front")]}, "patch inside an instance is refused and names its scene")
    check(not refusal(car, "node.create", {"parent": "Front/Rim"}).is_empty(), "adding a node inside an instance is refused")
    check(not refusal(car, "signal.connect", {"source": "Front/Rim", "target": "Body"}).is_empty(), "a connection from inside an instance is refused")
    check(refusal(car, "signal.connect", {"source": "Body", "target": "Front/Rim"}).is_empty(), "a connection into an instance is saved")
    check(refusal(car, "node.patch", {"target": "Front"}).is_empty(), "the instance itself can change")
    check(refusal(car, "node.remove", {"target": "Front"}).is_empty(), "the instance itself can be removed")
    check(refusal(car, "node.create", {"parent": "Front"}).is_empty(), "nodes can be added under the instance itself")
    # Editable Children saves property changes, never removals or renames.
    check(refusal(car, "node.patch", {"target": "Rear/Rim"}).is_empty(), "patch with Editable Children is saved")
    check(not refusal(car, "node.remove", {"target": "Rear/Rim"}).is_empty(), "removing an instance's node is refused with Editable Children too")
    check(refusal(car, "node.remove", {"target": "Rear/Rim/Bolt"}).is_empty(), "a node this scene added inside an editable instance can be removed")
    var generated := Node2D.new()
    generated.name = "Generated"
    car.add_child(generated)
    check(not refusal(car, "node.patch", {"target": "Generated"}).is_empty(), "nodes without an owner are never saved")
    check(refusal(car, "node.patch", {"target": "."}).is_empty(), "the root can change")
    # Saving the scene does not write an animation stored in another file, so that file is written.
    var resolve := func(path: String): return car.get_node_or_null(NodePath(path))
    var shared := {"player": "Anim", "library": "shared", "animation": "blink"}
    var stored := PersistenceOps.stored_files(car, "animation.keyframe.set", shared, resolve)
    check(refusal(car, "animation.keyframe.set", shared).is_empty() and stored == [FOLDER.path_join("moves.tres")], "an animation stored in another file is found: %s" % [stored])
    car.get_node("Anim").get_animation("shared/blink").track_insert_key(0, 0.5, false)
    check(PersistenceOps.save_files(stored) and FileAccess.get_file_as_string(stored[0]).contains("0.5"), "the file that stores the animation is written")
    var local := {"player": "Anim", "library": "", "animation": "ride"}
    check(PersistenceOps.stored_files(car, "animation.keyframe.set", local, resolve).is_empty(), "an animation stored in this scene needs no other file")
    var lent: Animation = car.get_node("Anim").get_animation("ride")
    var own_path := lent.resource_path
    lent.take_over_path("res://addons/vendor/moves.tres")
    check(refusal(car, "animation.keyframe.set", local).get("file", "").contains("vendor"), "an animation stored in an add-on is refused")
    lent.take_over_path("res://imported/model.glb::A")
    check(refusal(car, "animation.keyframe.set", local).get("file", "").contains("model.glb"), "an animation stored in an imported file is refused")
    lent.take_over_path(own_path)

    # Renaming and moving rewrite the paths stored in the scene.
    var rider := car.get_node("Body/Rider")
    var found := PersistenceOps.references(car, rider, "node.rename")
    check(found.blocking.is_empty() and found.fixable.size() == 3, "rename finds the property, the array element and the track: %s" % [found])
    rider.name = "Driver"
    PersistenceOps.apply_references(car, found.fixable)
    var ride: Animation = car.get_node("Anim").get_animation("ride")
    check(str(car.get_node("Holder").goal) == "../Body/Driver/Hat", "property path follows the rename")
    check(str(car.get_node("Holder").goals[0]) == "../Body/Driver" and str(car.get_node("Holder").goals[1]) == "../Trailer", "array path follows the rename")
    check(str(ride.track_get_path(0)) == "Body/Driver:position", "animation track follows the rename")
    found = PersistenceOps.references(car, rider, "node.reparent")
    rider.reparent(car.get_node("Trailer"))
    PersistenceOps.apply_references(car, found.fixable)
    check(str(car.get_node("Holder").goal) == "../Trailer/Driver/Hat", "property path follows the move")
    check(str(ride.track_get_path(0)) == "Trailer/Driver:position", "animation track follows the move")
    # Scripts, shared animations and removals cannot be rewritten, so they are reported.
    var lamp: Array = PersistenceOps.references(car, car.get_node("Body/Lamp"), "node.rename").blocking
    check(lamp.size() == 2 and "\n".join(lamp).contains("reader.gd") and "\n".join(lamp).contains("moves.tres"), "script and shared animation are reported: %s" % [lamp])
    check(PersistenceOps.references(car, rider, "node.remove").blocking.size() == 3, "removal reports every reference")
    check("tow of Holder" in PersistenceOps.references(car, car.get_node("Trailer"), "node.remove").blocking, "removal reports an exported node")
    var rear := PersistenceOps.references(car, car.get_node("Rear"), "node.remove")
    check(rear.blocking.is_empty(), "an unreferenced node can be removed")
    car.queue_free()

    var race_car := open("race_car.tscn")
    check(refusal(race_car, "node.remove", {"target": "Body/Lamp"}).get("file", "").contains("car.tscn"), "removing an inherited node is refused and names the base scene")
    check(not refusal(race_car, "node.rename", {"target": "Body"}).is_empty(), "renaming an inherited node is refused")
    check(refusal(race_car, "node.patch", {"target": "Body/Lamp"}).is_empty(), "changing an inherited node is saved")
    check(refusal(race_car, "node.remove", {"target": "Spoiler"}).is_empty(), "a node added by the inheriting scene can be removed")
    race_car.queue_free()

    # The script file changes while the editor keeps the text it loaded, and nodes named through another one.
    write("named.gd", "extends Node2D\n@onready var box = $Box\n@onready var title := box.get_node(\"Title\") as Node2D\nfunc _ready():\n\t$Box/Price.visible = false\n")
    write("shop.tscn", "[gd_scene format=3]\n\n[ext_resource type=\"Script\" path=\"res://persistence_fixture/named.gd\" id=\"1\"]\n\n[node name=\"Shop\" type=\"Node2D\"]\nscript = ExtResource(\"1\")\n\n[node name=\"Box\" type=\"Node2D\" parent=\".\"]\n\n[node name=\"Title\" type=\"Node2D\" parent=\"Box\"]\n\n[node name=\"Price\" type=\"Node2D\" parent=\"Box\"]\n\n[node name=\"Title2\" type=\"Node2D\" parent=\".\"]\n")
    var shop := open("shop.tscn")
    var blocked := func(path: String, op: String): return Array(PersistenceOps.references(shop, shop.get_node(path), op).blocking)
    for op in ["node.rename", "node.reparent", "node.remove"]:
        check(blocked.call("Box/Title", op) == ["\"Title\" in the script res://persistence_fixture/named.gd of the scene root"], "a node named through another one is found: %s %s" % [op, blocked.call("Box/Title", op)])
        check(blocked.call("Box/Price", op) == ["\"Box/Price\" in the script res://persistence_fixture/named.gd of the scene root"], "a path followed by a property is found: %s %s" % [op, blocked.call("Box/Price", op)])
        check(blocked.call("Title2", op).is_empty(), "a node that no script names is free: %s" % op)
    write("named.gd", "extends Node2D\n@onready var box = $Box\n@onready var title := box.get_node(\"Name\") as Node2D\n")
    check(blocked.call("Box/Title", "node.rename").is_empty(), "a script that already has the new name allows the rename: %s" % [blocked.call("Box/Title", "node.rename")])
    shop.queue_free()

    var paths := Array(PersistenceOps.script_node_paths("var a = $A/B\nvar b = $\"C D/E\"\nvar c = %Hud\nvar d = get_node(\"../F\")\nGetNode<Label>(\"G/H\");\nvar e = 7 % count\nprint(\"%s\" % name)\n# $Nope\n// GetNode(\"Nope\")\n"))
    check(paths == ["A/B", "C D/E", "%Hud", "../F", "G/H"], "script paths: %s" % [paths])
    var through := func(source: String): return PersistenceOps.script_node_references(source, PersistenceOps._node_variables(source, {})).map(func(found): return "%s>%s" % [found.through, found.path])
    check(through.call("var a = $\"%Box\"\nself.a.get_node(\"T\")\nget_node(\"B\").get_node(\"C\")\nother.a.get_node(\"D\")") == [">%Box", "%Box>T", ">B", "B>C", ">D"], "nodes named through another one")
    check(through.call("private Box _b;\n_b = GetNode<Box>(\"Box\");\nthis._b.GetNode<Label>(\"T\");\nGetParent().GetNode(\"S\");") == [">Box", "Box>T", "..>S"], "nodes named through another one in C#")
    check(through.call("var a = b\nvar b = a\na.get_node(\"X\")") == [">X"], "variables that name each other end")

    write("lost.tscn", "[gd_scene format=3]\n\n[ext_resource type=\"Texture2D\" path=\"res://gone.png\" id=\"1\"]\n\n[node name=\"Lost\" type=\"Node2D\"]\n")
    var failure := PersistenceOps.open_failure(FOLDER.path_join("lost.tscn"))
    check(failure._refusal == {"reason": "missing_files", "subject": FOLDER.path_join("lost.tscn"), "names": ["res://gone.png"], "count": 1}, "a missing file is named: %s" % [failure])

    write("old.tscn", "[gd_scene load_steps=2 format=2]\n\n[node name=\"Old\" type=\"Spatial\"]\n")
    check(PersistenceOps.open_failure(FOLDER.path_join("old.tscn"))._refusal.reason == "needs_conversion", "a Godot 3 scene is named as such")

    var before := PersistenceOps.file_times()
    before[FOLDER.path_join("wheel.tscn")] = 1
    check(PersistenceOps.rewritten_files(before, FOLDER.path_join("car.tscn")) == [FOLDER.path_join("wheel.tscn")], "files rewritten by a save are reported")

    if failures.is_empty():
        print("PERSISTENCE_FIXTURE_TESTS PASS: instances, inheritance, references and saves")
        quit(0)
    else:
        for failed in failures: printerr("PERSISTENCE_FIXTURE_TESTS FAIL: " + failed)
        quit(1)
