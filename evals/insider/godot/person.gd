@tool
extends EditorPlugin
## The person who has the game open: moves their node when the test says so, and saves. Like anybody
## at the editor, they reload the scene when Godot says that something else changed the file.

const ORDERS := "@ORDERS@"
const READY := "@READY@"
const SCENE := "res://main.tscn"
var last := ""
var known := ""
var wait := 0.0


func _enter_tree() -> void:
	scene_saved.connect(_on_saved)
	known = FileAccess.get_md5(SCENE)


func _on_saved(_path: String) -> void:
	known = FileAccess.get_md5(SCENE)


func _process(delta: float) -> void:
	wait += delta
	if wait < 0.1:
		return
	wait = 0.0
	if EditorInterface.get_edited_scene_root() and not FileAccess.file_exists(READY):
		FileAccess.open(READY, FileAccess.WRITE).close()
	if not FileAccess.file_exists(ORDERS):
		return
	var text := FileAccess.get_file_as_string(ORDERS)
	var order = JSON.parse_string(text)
	if text == last or order == null:
		return
	if FileAccess.get_md5(SCENE) != known:
		EditorInterface.reload_scene_from_path(SCENE)
		known = FileAccess.get_md5(SCENE)
	var root := EditorInterface.get_edited_scene_root()
	var node := root.get_node_or_null(NodePath(order.node)) as Node3D if root else null
	if node == null:
		return
	last = text
	var undo := get_undo_redo()
	undo.create_action("Move by hand")
	undo.add_do_property(node, "position", Vector3(order.x, order.y, order.z))
	undo.add_undo_property(node, "position", node.position)
	undo.commit_action()
	EditorInterface.save_scene()
