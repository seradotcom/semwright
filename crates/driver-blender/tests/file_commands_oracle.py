"""Real-Blender oracle for opening and saving somebody's file.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/file_commands_oracle.py
(or with any Python that can `import bpy`).

Opening a file and saving it, twice, must leave everything where its owner had it: the workspaces,
what each editor shows, the scene and view layer they were working in, and the datablocks that
nothing but an editor uses.
"""
import shutil
import sys
import tempfile
from pathlib import Path

import bpy

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "adapters" / "blender"))
from semwright_blender.commands import Commands  # noqa: E402

D = bpy.data


def editor(workspace, kind):
    """The largest area of a workspace, turned into an editor of this kind."""
    area = max(D.workspaces[workspace].screens[0].areas, key=lambda area: area.width * area.height)
    area.type = kind
    return area.spaces.active


def build(path):
    bpy.ops.wm.read_factory_settings()
    D.workspaces["Scripting"].name = "Owner layout"
    text = D.texts.new("notes.py")
    text.write("size = 3\n")
    editor("Owner layout", "TEXT_EDITOR").text = text
    image = D.images.new("Reference", 8, 8)
    image.pack()
    editor("UV Editing", "IMAGE_EDITOR").image = image
    mask = D.masks.new("Cutout")
    viewer = editor("Rendering", "IMAGE_EDITOR")
    viewer.mode, viewer.mask = "MASK", mask
    for item in (text, image, mask):
        item.use_fake_user = False
    scene = D.scenes.new("Kitchen")
    window = bpy.context.window_manager.windows[0]
    window.scene, window.view_layer = scene, scene.view_layers.new("Front")
    bpy.ops.wm.save_as_mainfile(filepath=str(path))


def contents(path):
    bpy.ops.wm.open_mainfile(filepath=str(path), load_ui=True, use_scripts=False)
    spaces = [area.spaces.active for screen in D.screens for area in screen.areas]
    shown = {(space.type, item.name) for space in spaces for key in ("text", "image", "mask")
             if (item := getattr(space, key, None)) is not None}
    window = bpy.context.window_manager.windows[0]
    return {
        "workspaces": sorted(item.name for item in D.workspaces),
        "shown": sorted(shown),
        "active": (window.workspace.name, window.scene.name, window.view_layer.name),
        "texts": {item.name: item.as_string() for item in D.texts},
        "images": sorted(item.name for item in D.images if item.source == "GENERATED"),
        "masks": sorted(item.name for item in D.masks),
    }


folder = Path(tempfile.mkdtemp(prefix="semwright-files-")).resolve(strict=True)
try:
    path = folder / "kitchen.blend"
    build(path)
    before = contents(path)
    assert before["texts"] and before["images"] == ["Reference"] and before["masks"], before
    assert "Owner layout" in before["workspaces"] and before["active"][1:] == ("Kitchen", "Front"), before
    for _ in range(2):
        bpy.ops.wm.read_factory_settings()
        run = Commands(bpy, str(folder))
        run("blender.file.open", {"path": "kitchen.blend"})
        assert (bpy.context.scene.name, bpy.context.view_layer.name) == ("Kitchen", "Front")
        run("blender.file.save", {"path": "kitchen.blend"})
        run.seen.close()
        after = contents(path)
        assert after == before, (before, after)
finally:
    shutil.rmtree(folder)
print("file commands oracle passed on Blender", bpy.app.version_string)
