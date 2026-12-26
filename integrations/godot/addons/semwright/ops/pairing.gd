@tool
extends RefCounted

# Where the editor finds the credential that pairs this project with Semwright. The credential
# never lives in the project folder, so it cannot be committed or shared with the project.

const MAX_BYTES := 65536

static func from_environment() -> Dictionary:
    return _valid(
        int(OS.get_environment("SEMWRIGHT_GODOT_PORT")),
        OS.get_environment("SEMWRIGHT_GODOT_PROJECT"),
        OS.get_environment("SEMWRIGHT_GODOT_SECRET"))

# `project_path` is the absolute folder of the open project. Headless runs (exports, tests, CI)
# do not pair unless `semwright godot open --headless` asks for it.
static func from_owner_file(project_path: String) -> Dictionary:
    if DisplayServer.get_name() == "headless" and OS.get_environment("SEMWRIGHT_GODOT_HEADLESS") != "1":
        return {}
    var wanted := normalized(project_path)
    for path in owner_files():
        var file := FileAccess.open(path, FileAccess.READ)
        if file == null or file.get_length() > MAX_BYTES:
            continue
        var document = JSON.parse_string(file.get_as_text())
        if typeof(document) != TYPE_DICTIONARY or typeof(document.get("projects")) != TYPE_ARRAY:
            continue
        for entry in document["projects"]:
            if typeof(entry) == TYPE_DICTIONARY and normalized(str(entry.get("path", ""))) == wanted:
                return _valid(int(entry.get("port", 0)), str(entry.get("project", "")), str(entry.get("secret", "")))
    return {}

# Keep in step with `private_folder` in crates/cli/src/godot/registration.rs.
static func owner_files() -> Array[String]:
    var bases: Array[String] = []
    match OS.get_name():
        "Windows":
            bases.append(OS.get_environment("LOCALAPPDATA").path_join("Semwright/godot"))
        "macOS":
            bases.append(OS.get_environment("HOME").path_join("Library/Application Support/Semwright/godot"))
        _:
            bases.append(OS.get_environment("XDG_DATA_HOME").path_join("semwright-godot"))
            bases.append(OS.get_environment("HOME").path_join(".local/share/semwright-godot"))
    var files: Array[String] = []
    for base in bases:
        if base.is_absolute_path():
            files.append(base.path_join("editor/pairing.json"))
    return files

static func normalized(path: String) -> String:
    var clean := path.replace("\\", "/").simplify_path().trim_suffix("/")
    return clean.to_lower() if OS.get_name() == "Windows" else clean

static func _valid(port: int, project: String, secret: String) -> Dictionary:
    if port <= 0 or port > 65535 or project.length() != 64 or secret.length() != 64:
        return {}
    return {"port": port, "project": project, "secret": secret}
