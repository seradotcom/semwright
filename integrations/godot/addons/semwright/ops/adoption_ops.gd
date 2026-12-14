@tool
extends RefCounted
# Protection for projects adopted by Semwright: never change what Semwright cannot verify.
# The driver's adoption module (crates/driver-godot/src/adoption.rs) applies the same path rules
# before a request reaches the editor; this file covers what only the editor can see.

const NATIVE_EXTENSIONS := ["gdextension", "so", "dll", "dylib", "framework", "xcframework", "wasm", "a", "lib", "pck"]

# Why a res:// path is protected, or "" when Semwright may change it. Mirrors protected_res_path.
static func protected_reason(path: String) -> String:
    if not path.to_lower().begins_with("res://"):
        return ""
    var segments: Array[String] = []
    for raw in path.substr(6).replace("\\", "/").split("/"):
        var segment: String = raw.rstrip(". ")
        if segment.is_empty():
            # "", "." and " " name the current folder; ".." and longer runs of dots leave it.
            if raw.contains(".."):
                return "it does not resolve to a single place inside the project"
            continue
        segments.append(segment.to_lower())
    var lower := "/".join(segments)
    if lower == "addons" or lower.begins_with("addons/"):
        return "it belongs to an add-on"
    if lower == ".godot" or lower.begins_with(".godot/") or lower == "project.godot":
        return "it is managed by the Godot editor"
    var extension := lower.get_file().get_extension()
    if extension in NATIVE_EXTENSIONS:
        return "it is native code or packed content Semwright does not understand"
    if extension in ["import", "uid"]:
        return "it is an editor import sidecar"
    return ""

# The node's class when it comes from a native extension (GDExtension), else "".
static func opaque_class(node: Node) -> String:
    var cls := node.get_class()
    if not ClassDB.class_exists(cls):
        return cls
    var api := ClassDB.class_get_api_type(cls)
    if api == ClassDB.API_EXTENSION or api == ClassDB.API_EDITOR_EXTENSION:
        return cls
    return ""

# The first node in the subtree whose class comes from a native extension, or null.
static func first_opaque_in_subtree(node: Node) -> Node:
    var pending: Array[Node] = [node]
    var visited := 0
    while not pending.is_empty() and visited < 100000:
        var current: Node = pending.pop_back()
        visited += 1
        if not opaque_class(current).is_empty():
            return current
        pending.append_array(current.get_children(true))
    return null
