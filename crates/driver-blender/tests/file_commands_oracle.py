"""Real-Blender oracle for opening and saving somebody's file.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/file_commands_oracle.py
(or with any Python that can `import bpy`).

Opening a file and saving it, twice, must leave everything where its owner had it: the workspaces,
what each editor shows, the scene and view layer they were working in, and the datablocks that
nothing but an editor uses. When Blender reports a problem with a file, the answer must be true: either
the open scene is still there, or the file is open. A save must not work the scene out: one that is too
heavy would close Blender before anything is written.
"""
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path

import bpy

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "adapters" / "blender"))
from semwright_blender.commands import CommandError, Commands  # noqa: E402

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


def problems(folder):
    """Blender raises the same error for a file it cannot open and for one it opened with a problem."""
    bpy.ops.wm.read_factory_settings()
    library, linked, damaged = (folder / f"{name}.blend" for name in ("library", "linked", "damaged"))
    bpy.ops.wm.save_as_mainfile(filepath=str(library), copy=True, compress=False)
    with D.libraries.load(str(library), link=True) as (source, wanted):
        wanted.objects = ["Cube"]
    bpy.context.scene.collection.objects.link(wanted.objects[0])
    bpy.ops.wm.save_as_mainfile(filepath=str(linked), copy=True)
    whole = library.read_bytes()
    for path in (library, damaged):
        path.write_bytes(whole[: len(whole) // 2])

    bpy.ops.wm.read_factory_settings()
    run = Commands(bpy, str(folder))
    D.objects.new("Not saved", None).use_fake_user = True
    try:
        run("blender.file.open", {"path": "damaged.blend"})
        raise AssertionError("a damaged file was opened")
    except CommandError as error:
        assert error.file_refusal == "not_readable", error
    assert "Not saved" in D.objects
    answer = run("blender.file.open", {"path": "linked.blend"})
    assert "warning" in answer, answer
    assert "Not saved" not in D.objects and Path(D.filepath) == linked, D.filepath
    run("blender.file.save_current", {"path": "linked.blend"})
    run.seen.close()


def saved_as_it_is(folder):
    bpy.ops.wm.read_factory_settings()
    run = Commands(bpy, str(folder))
    worked_out = []
    bpy.app.handlers.depsgraph_update_pre.append(lambda scene, *_: worked_out.append(scene.name))
    cube = D.objects["Cube"]
    subdivision = cube.modifiers.new("Heavy", "SUBSURF")
    for number in range(200):
        subdivision.levels = 2 + number % 2
        run("blender.file.save", {"path": "heavy.blend"})
        try:
            run.write_copy(str(folder / "missing" / "copy.blend"))
            raise AssertionError("a file was written into a folder that does not exist")
        except CommandError as error:
            assert error.file_refusal == "not_written", error
    assert bpy.context.scene.name not in worked_out, worked_out
    assert [scene.name for scene in D.scenes] == [bpy.context.scene.name] == ["Scene"]
    run.seen.close()
    bpy.ops.wm.open_mainfile(filepath=str(folder / "heavy.blend"))
    assert D.objects["Cube"].modifiers["Heavy"].levels == 3
    assert [scene.name for scene in D.scenes] == ["Scene"]


def reported(folder):
    """A save says what Blender left out, and which outside picture is no longer the one that was there."""
    bpy.ops.wm.read_factory_settings()
    picture = folder / "menu.png"
    image = D.images.new("Menu", 8, 8)
    image.filepath_raw, image.file_format = str(picture), "PNG"
    image.save()
    image.source = "FILE"
    image.filepath = "//menu.png"
    image.use_fake_user = True
    bpy.ops.wm.save_as_mainfile(filepath=str(folder / "menu.blend"))
    run = Commands(bpy, str(folder))
    first = run("blender.file.open", {"path": "menu.blend"})
    saved = run("blender.file.save_current", {"path": "menu.blend"})
    for answer in (first, saved):
        assert not {"dropped", "dropped_unknown", "external_changed"} & set(answer), answer
    D.materials.new("Night Wood")
    picture.write_bytes(picture.read_bytes() + b"another")
    saved = run("blender.file.save_current", {"path": "menu.blend"})
    assert saved["dropped"] == {"count": 1, "items": [{"type": "materials", "name": "Night Wood"}]}, saved
    changed = saved["external_changed"]
    assert changed["count"] == 1 and changed["items"][0]["change"] == "replaced", saved
    assert changed["items"][0]["name"] == "Menu", saved
    run.seen.close()


def told_after_writing(folder):
    """The answer of a save comes when the file is already there, so nothing in it may be too long to
    send or no text at all: that would tell of a failure that did not happen."""
    bpy.ops.wm.read_factory_settings()
    for number in range(70):
        image = D.images.new(f"{number:02}" + "\x01" * 60, 8, 8)
        image.source, image.use_fake_user = "FILE", True
        image.filepath = "//" + "\x01" * 900 + str(number)
        D.materials.new(f"{number:02}" + "\x01" * 60)
    odd = D.images["00" + "\x01" * 60]
    odd.filepath = os.fsdecode(b"//caf\xe9.png") if sys.platform != "win32" else "//cafe.png"
    run = Commands(bpy, str(folder))
    for state in ("first", "second"):
        run.external.states = {path: ((1, 1), None) for _kind, _item, path in run.external.used()}
        saved = run("blender.file.save", {"path": "told.blend"})
        assert len(json.dumps(saved, ensure_ascii=False).encode()) < 200_000, state
        assert saved["dropped"]["count"] >= 70 and saved["external_changed"]["count"] == 70, state
        assert 0 < len(saved["external_changed"]["items"]) < 64, state
    run.seen.close()


def never_ending(folder):
    """A document can name a device or a pipe. Every command looks at the files it names, so reading
    one of those would hang the session with whatever is unsaved in it."""
    if sys.platform == "win32":
        names = ["NUL"]
    else:
        os.mkfifo(folder / "pipe.png")
        names = ["/dev/zero", str(folder / "pipe.png")]
    bpy.ops.wm.read_factory_settings()
    for number, name in enumerate(names):
        image = D.images.new(f"Endless {number}", 8, 8)
        image.source = "FILE"
        image.filepath = name
        image.use_fake_user = True
    run = Commands(bpy, str(folder))
    run.external.note()
    assert all(run.external.states[name][1] is None for name in names), run.external.states
    saved = run("blender.file.save", {"path": "endless.blend"})
    run.external.changed()
    assert "external_changed" not in saved, saved
    run.seen.close()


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
    problems(folder)
    saved_as_it_is(folder)
    reported(folder)
    told_after_writing(folder)
    never_ending(folder)
finally:
    shutil.rmtree(folder)
print("file commands oracle passed on Blender", bpy.app.version_string)
