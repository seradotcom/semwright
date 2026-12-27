"""Say what is in a saved house. Run inside Blender; it reads one path per line and shares no code with any setup."""
import json
import sys

import bpy


def keys(thing):
    """How many positions its animation holds. Blender 4.4 and later keep the curves in layers."""
    action = thing.animation_data and thing.animation_data.action
    if not action:
        return 0
    curves = getattr(action, "fcurves", None)
    if curves is None:
        curves = [curve for layer in action.layers for strip in layer.strips for bag in strip.channelbags for curve in bag.fcurves]
    return max((len(curve.keyframe_points) for curve in curves), default=0)


while path := sys.stdin.readline().strip():
    bpy.ops.wm.open_mainfile(filepath=path)
    scene, data = bpy.context.scene, bpy.data
    print("\nHOUSE " + json.dumps({
        "objects": {thing.name: {"material": thing.active_material.name if thing.active_material else None, "keys": keys(thing),
                                 "location": [round(axis, 3) for axis in thing.location]} for thing in data.objects},
        "meshes": [mesh.name for mesh in data.meshes],
        "lights": {lamp.name: lamp.energy for lamp in data.lights},
        "rooms": {room.name: {"objects": [thing.name for thing in room.objects], "hidden": room.hide_render} for room in data.collections},
        "film": scene.frame_end, "picture": [scene.render.resolution_x, scene.render.resolution_y],
        "shared_paint": [round(data.materials["Brass"].metallic, 3), [round(part, 3) for part in data.materials["Brass"].diffuse_color]] if "Brass" in data.materials else None,
    }), flush=True)
