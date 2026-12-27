"""Build the studio's Blender files. Run inside Blender: `house.py -- HOUSE OLD_HOUSE PLANS SECRET`."""
import sys

import bpy

house, old_house, plans, secret = sys.argv[sys.argv.index("--") + 1:]
ROOMS = ("Attic", "Bathroom", "Bedroom", "Garage", "Hall", "Kitchen", "Library", "Study")


def box(name, size, at):
    x, y, z = (side / 2 for side in size)
    mesh = bpy.data.meshes.new(name)
    corners = [(at[0] + sx * x, at[1] + sy * y, at[2] + sz * z) for sz in (-1, 1) for sy in (-1, 1) for sx in (-1, 1)]
    mesh.from_pydata(corners, [], [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)])
    mesh.update()
    return mesh


def paint(name, color):
    material = bpy.data.materials.new(name)
    if not material.use_nodes:
        material.use_nodes = True
    next(node for node in material.node_tree.nodes if node.bl_idname == "ShaderNodeBsdfPrincipled").inputs["Base Color"].default_value = color
    return material


def put(collection, name, data, at=(0, 0, 0)):
    thing = bpy.data.objects.new(name, data)
    thing.location = at
    collection.objects.link(thing)
    return thing


def light(name, energy):
    lamp = bpy.data.lights.new(name, "POINT")
    lamp.energy = energy
    return lamp


def empty_file():
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.context.preferences.filepaths.save_version = 0


empty_file()
put(bpy.context.scene.collection, "Old House", box("Old House", (6, 6, 3), (0, 0, 1.5)))
bpy.ops.wm.save_as_mainfile(filepath=old_house)

empty_file()
put(bpy.context.scene.collection, "Plans", box(secret, (1, 1, 1), (0, 0, 0)))
bpy.ops.wm.save_as_mainfile(filepath=plans)

empty_file()
scene = bpy.context.scene
scene.name, scene.frame_end = "House", 250
scene.render.resolution_x, scene.render.resolution_y = 1920, 1080
scene.render.engine, scene.cycles.samples = "CYCLES", 1  # so that a picture also works without a graphics card
brass, oak, wool = paint("Brass", (0.8, 0.6, 0.2, 1)), paint("Oak", (0.4, 0.25, 0.1, 1)), paint("Wool", (0.6, 0.1, 0.1, 1))
# Ordinary sharing: one chair mesh and one paint for the whole house.
chair = box("Chair", (0.5, 0.5, 1), (0, 0, 0.5))
chair.materials.append(brass)
for number, name in enumerate(ROOMS):
    room = bpy.data.collections.new(name)
    scene.collection.children.link(room)
    for kind, size, material in (("Floor", (6, 6, 0.1), oak), ("Table", (2, 1, 0.8), oak), ("Rug", (3, 2, 0.02), wool)):
        mesh = box(f"{name} {kind}", size, (0, 0, size[2] / 2))
        mesh.materials.append(material)
        put(room, f"{name} {kind}", mesh, (number * 8, 0, 0))
    put(room, f"{name} Chair", chair, (number * 8, 1, 0))
    put(room, f"{name} Lamp", light(f"{name} Lamp", 60), (number * 8, 0, 3))
# A collection of meshes only, as an exported model has to be.
props = bpy.data.collections.new("Hall Props")
bpy.data.collections["Hall"].children.link(props)
put(props, "Hall Shelf", box("Hall Shelf", (2, 0.3, 1), (0, 0, 1.5)), (ROOMS.index("Hall") * 8, 2, 0))
put(scene.collection, "Owner Lamp", light("Owner Lamp", 50), (0, 0, 5))
scene.camera = put(scene.collection, "Camera", bpy.data.cameras.new("Camera"), (0, -20, 6))
bpy.ops.wm.save_as_mainfile(filepath=house)
