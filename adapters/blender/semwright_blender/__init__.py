"""Semwright Blender add-on. Serves the workspace from SEMWRIGHT_BLENDER_WORKSPACE or addon.json."""
bl_info = {
    "name": "Semwright semantic bridge", "author": "Semwright contributors",
    "version": (0, 9, 0), "blender": (4, 2, 0),
    "location": "Preferences > Add-ons", "category": "System",
    "description": "Local typed API; no arbitrary Python command",
}

_server = None


MAX_ADDON_JSON = 4096


def _recorded_workspace(directory):
    """Workspace from ``addon.json`` written by ``semwright blender setup``, if any."""
    import json
    path = directory / "addon.json"
    try:
        if path.is_symlink() or not path.is_file() or path.stat().st_size > MAX_ADDON_JSON:
            return None
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(document, dict) or document.get("version") != 1:
        return None
    workspace = document.get("workspace")
    return workspace if isinstance(workspace, str) and workspace else None


def register():
    import os
    import sys
    from pathlib import Path
    import bpy
    from .commands import Commands
    from .host import ENDPOINT_FILE_NAME, Server, endpoint_directory, endpoint_directory_warning, private_directory
    global _server
    if _server is not None:
        return
    directory = endpoint_directory()
    warning = endpoint_directory_warning(directory)
    if warning:
        print(f"Warning: {warning}", file=sys.stderr)
    workspace = os.environ.get("SEMWRIGHT_BLENDER_WORKSPACE") or _recorded_workspace(directory)
    if not workspace:
        raise RuntimeError("Run `semwright blender setup --workspace <dir>` or set SEMWRIGHT_BLENDER_WORKSPACE before enabling the add-on")
    commands = Commands(bpy, workspace)
    socket_path = None
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if sys.platform.startswith("linux") and runtime:
        # Linux keeps the peer-credentialed socket; the broker prefers it when it exists.
        private_directory(runtime)
        socket_path = private_directory(Path(runtime) / "semwright-blender") / "bridge.sock"
    server = Server(socket_path, commands, directory / ENDPOINT_FILE_NAME)
    try:
        server.start()
        bpy.app.timers.register(server.drain, first_interval=0.02, persistent=True)
    except BaseException:
        server.stop()
        commands.seen.close()
        raise
    _server = server


def unregister():
    import bpy
    global _server
    if _server is not None:
        if bpy.app.timers.is_registered(_server.drain):
            bpy.app.timers.unregister(_server.drain)
        _server.stop()
        _server.dispatch.seen.close()
        _server = None
