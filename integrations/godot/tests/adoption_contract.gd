extends SceneTree
# Adoption protection contract. Run in a project that loads the AdoptionProbe GDExtension
# (integrations/godot/tests/adoption_probe) so the native-extension check meets a real extension.
const AdoptionOps = preload("res://addons/semwright/ops/adoption_ops.gd")
var failures: Array[String] = []
func check(condition: bool, label: String) -> void:
    if not condition: failures.append(label)
func _initialize() -> void:
    call_deferred("run")
func run() -> void:
    # Path rules mirror the driver's protected_res_path, including alternative spellings.
    for path in [
        "res://addons/dialogue/theme.tres", "res://./addons/dialogue/theme.tres",
        "res:///addons/dialogue/theme.tres", "res://ADDONS/Dialogue/theme.tres",
        "RES://addons/dialogue/theme.tres", "res://addons./dialogue/theme.tres",
        "res://addons /dialogue/theme.tres", "res://addons\\dialogue\\theme.tres",
        "res://levels/../addons/dialogue/theme.tres", "res://levels/../../outside.tres",
        "res://bin/libgame.SO", "res://bin/libgame.so.", "res://./.godot/editor/state.cfg",
        "res://./project.godot", "res://icon.svg.import", "res://terrain.gdextension",
    ]:
        check(not AdoptionOps.protected_reason(path).is_empty(), "protected: " + path)
    for path in [
        "res://levels/one.tscn", "res://materials/water.tres", "res://player.gd",
        "res://./levels/one.tscn", "res://addons_backup/notes.tres", "res://my_addons/theme.tres", "",
    ]:
        check(AdoptionOps.protected_reason(path).is_empty(), "writable: " + path)

    # A class registered by a real GDExtension is opaque; engine and script classes are not.
    check(ClassDB.class_exists("AdoptionProbe"), "AdoptionProbe extension loaded")
    check(ClassDB.class_get_api_type("AdoptionProbe") == ClassDB.API_EXTENSION, "AdoptionProbe is an extension class")
    var scene := Node3D.new()
    root.add_child(scene)
    var holder := Node3D.new()
    scene.add_child(holder)
    var probe = ClassDB.instantiate("AdoptionProbe")
    check(probe is Node3D, "AdoptionProbe instantiates as a Node3D")
    holder.add_child(probe)
    var scripted := Node2D.new()
    scripted.set_script(GDScript.new())
    scene.add_child(scripted)
    check(AdoptionOps.opaque_class(probe) == "AdoptionProbe", "extension node is opaque")
    check(AdoptionOps.opaque_class(holder).is_empty(), "engine node is not opaque")
    check(AdoptionOps.opaque_class(scripted).is_empty(), "scripted engine node is not opaque")
    check(AdoptionOps.first_opaque_in_subtree(scene) == probe, "subtree containing the extension node is protected")
    check(AdoptionOps.first_opaque_in_subtree(scripted) == null, "subtree without extension nodes is free")
    scene.queue_free()
    if failures.is_empty():
        print("ADOPTION_FIXTURE_TESTS PASS: protected paths, extension classes and subtrees")
        quit(0)
    else:
        for failure in failures: printerr("ADOPTION_FIXTURE_TESTS FAIL: " + failure)
        quit(1)
