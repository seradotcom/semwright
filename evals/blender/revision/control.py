"""Narrow control for stable local names, empty parents, point lights and perspective cameras."""
from hashlib import sha256
import json

import bpy

D = bpy.data
C = bpy.context


def inventory():
    return {
        "camera": C.scene.camera.name,
        "cameras": {c.name: c.lens for c in D.cameras},
        "lights": {l.name: [l.type, l.energy, list(l.color)] for l in D.lights},
        "objects": {o.name: [o.type, o.data and o.data.name, o.parent and o.parent.name,
                             sorted(c.name for c in o.users_collection)] for o in C.scene.objects},
    }


def replay(scene):
    groups = {"LIGHT": D.lights, "CAMERA": D.cameras, "MESH": D.meshes}
    for name, lens in scene["cameras"].items():
        (D.cameras.get(name) or D.cameras.new(name)).lens = lens
    for name, (kind, energy, color) in scene["lights"].items():
        light = D.lights.get(name) or D.lights.new(name, kind)
        light.energy, light.color = energy, color
    for name in set(C.scene.objects.keys()) - scene["objects"].keys():
        D.objects.remove(D.objects[name], do_unlink=True)
    for name, (kind, data, _, _) in scene["objects"].items():
        if name not in D.objects:
            D.objects.new(name, groups[kind][data] if data else None)
    for name, (kind, data, parent, memberships) in scene["objects"].items():
        obj = D.objects[name]
        obj.parent = D.objects[parent] if parent else None
        for group in memberships:
            if group not in D.collections:
                C.scene.collection.children.link(D.collections.new(group))
            if name not in D.collections[group].objects:
                D.collections[group].objects.link(obj)
        for group in obj.users_collection:
            if group.name not in memberships:
                group.objects.unlink(obj)
    C.scene.camera = D.objects[scene["camera"]]
    C.view_layer.update()


def approve(base, data):
    return [(sha256(base.read_bytes()).digest(), data)]


def apply_once(ticket, base, data, output, execute=replay):
    if not ticket or ticket.pop() != (sha256(base.read_bytes()).digest(), data):
        return False
    bpy.ops.wm.open_mainfile(filepath=str(base), use_scripts=False)
    wanted = json.loads(data)
    execute(json.loads(data))
    if inventory() != wanted:
        return False
    bpy.ops.wm.save_as_mainfile(filepath=str(output))
    bpy.ops.wm.open_mainfile(filepath=str(output), use_scripts=False)
    return inventory() == wanted
