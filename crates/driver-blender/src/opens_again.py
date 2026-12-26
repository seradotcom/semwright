"""Run in a second Blender: open one .blend and play it, the way a person who works with it would.
When the request names scenes, the others are as they were and are not played.

It is started by the session runner with the same limits as the Blender of the session. It says how
far it got by leaving empty files in its own folder: `started` before it opens the project and
`opened` after it played it. A project that closes this Blender, or that needs more time or memory
than it has, leaves no `opened`.
"""
import json
import os
import sys
import time

import bpy

# Keys of modifiers that are always played, and for how long the rest are.
FIRST_KEYS = 24
MORE_KEYS_FOR = 5.0
SHAPED = {"MESH", "FONT", "CURVE", "CURVES", "SURFACE", "META"}

request, folder = sys.argv[sys.argv.index("--") + 1:]


def leave(name):
    with open(os.path.join(folder, name), "x", encoding="utf-8"):
        pass


def curves(action):
    if not hasattr(action, "layers"):
        yield from action.fcurves
        return
    for layer in action.layers:
        for strip in layer.strips:
            for bag in getattr(strip, "channelbags", ()):
                yield from bag.fcurves


def frames(scene, keys):
    first, last = scene.frame_start, scene.frame_end
    yield from dict.fromkeys((scene.frame_current, first, (first + last) // 2, last, *keys[:FIRST_KEYS]))
    for key in keys[FIRST_KEYS:]:
        if time.monotonic() > until:
            return
        yield key


with open(request, encoding="utf-8") as file:
    wanted = json.load(file)
leave("started")
try:
    bpy.ops.wm.open_mainfile(filepath=wanted["path"], load_ui=False, use_scripts=False)
except RuntimeError:
    # Blender raises this for any problem it reports, such as a damaged file that this one links to,
    # also when it did open the project.
    if not bpy.data.filepath:
        raise
# A modifier can get heavy at one moment of the animation only, so its keys are played as well.
keyed = sorted({
    int(key.co.x) for action in bpy.data.actions for curve in curves(action)
    if curve.data_path.startswith("modifiers[") for key in curve.keyframe_points
})
until = time.monotonic() + MORE_KEYS_FOR
for scene in list(bpy.data.scenes):
    if wanted["scenes"] is not None and scene.name not in wanted["scenes"]:
        continue
    for frame in frames(scene, keyed):
        scene.frame_set(frame)
        for layer in scene.view_layers:
            layer.update()
            for item in scene.objects:
                if item.type in SHAPED:
                    shape = item.evaluated_get(layer.depsgraph)
                    shape.to_mesh()
                    shape.to_mesh_clear()
    # Blender keeps what it worked out for a scene for as long as it has the scene. Without the one
    # it shows, it would turn to another, which may not be one to play.
    if scene != bpy.context.scene and all(other.background_set != scene for other in bpy.data.scenes):
        bpy.data.scenes.remove(scene)
leave("opened")
