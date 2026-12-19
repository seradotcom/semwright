"""Build the Preservation Challenge start file.

Run inside Blender (or a Python with bpy): `fixture.py -- <out.blend>`.

The scene is a small furnished room. The traps are ordinary Blender sharing, not tricks:
- Chair.001, Chair.002 and Chair.003 are linked duplicates: one Mesh, ChairMesh, whose material slot
  holds the Wood material (a DATA-linked slot, Blender's default).
- Table has its own Mesh but also uses Wood.
So editing Wood, or ChairMesh's material list, recolors four objects instead of one.
"""
import sys

import bpy

out = sys.argv[sys.argv.index("--") + 1]

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.name = "Room"


def principled(name, color, roughness):
    material = bpy.data.materials.new(name)
    if hasattr(material, "use_nodes") and not material.use_nodes:
        material.use_nodes = True
    tree = material.node_tree
    bsdf = next(node for node in tree.nodes if node.bl_idname == "ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = color
    bsdf.inputs["Roughness"].default_value = roughness
    material.diffuse_color = color
    return material


def box(name, size, offset=(0.0, 0.0, 0.0)):
    x, y, z = (value / 2 for value in size)
    ox, oy, oz = offset
    vertices = [(ox + sx * x, oy + sy * y, oz + sz * z) for sz in (-1, 1) for sy in (-1, 1) for sx in (-1, 1)]
    faces = [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)]
    mesh = bpy.data.meshes.new(name)
    mesh.from_pydata(vertices, [], faces)
    mesh.update()
    return mesh


def chair_mesh():
    parts = [((0.45, 0.45, 0.05), (0, 0, 0.45)), ((0.45, 0.05, 0.5), (0, 0.2, 0.72))]
    parts += [((0.05, 0.05, 0.45), (sx * 0.2, sy * 0.2, 0.225)) for sx in (-1, 1) for sy in (-1, 1)]
    vertices, faces = [], []
    for size, offset in parts:
        piece = box("tmp", size, offset)
        base = len(vertices)
        vertices += [tuple(v.co) for v in piece.vertices]
        faces += [tuple(base + i for i in p.vertices) for p in piece.polygons]
        bpy.data.meshes.remove(piece)
    mesh = bpy.data.meshes.new("ChairMesh")
    mesh.from_pydata(vertices, [], faces)
    mesh.update()
    return mesh


wood = principled("Wood", (0.42, 0.26, 0.12, 1.0), 0.55)
concrete = principled("Concrete", (0.5, 0.5, 0.48, 1.0), 0.9)
linen = principled("Linen", (0.85, 0.82, 0.74, 1.0), 0.8)

furniture = bpy.data.collections.new("Furniture")
scene.collection.children.link(furniture)

chairs = chair_mesh()
chairs.materials.append(wood)
for index, x in enumerate((-1.0, 0.0, 1.0), start=1):
    chair = bpy.data.objects.new(f"Chair.{index:03d}", chairs)
    chair.location = (x, -0.9, 0.0)
    furniture.objects.link(chair)

table_mesh = box("TableMesh", (2.4, 1.0, 0.06), (0, 0, 0.75))
table_mesh.materials.append(wood)
table = bpy.data.objects.new("Table", table_mesh)
furniture.objects.link(table)

floor_mesh = box("FloorMesh", (8.0, 8.0, 0.02), (0, 0, -0.01))
floor_mesh.materials.append(concrete)
floor = bpy.data.objects.new("Floor", floor_mesh)
scene.collection.objects.link(floor)

cloth_mesh = box("ClothMesh", (1.2, 0.6, 0.005), (0, 0, 0.785))
cloth_mesh.materials.append(linen)
cloth = bpy.data.objects.new("TableCloth", cloth_mesh)
furniture.objects.link(cloth)

light_data = bpy.data.lights.new("KeyLight", "AREA")
light_data.energy = 400.0
light = bpy.data.objects.new("KeyLight", light_data)
light.location = (2.0, -3.0, 3.5)
scene.collection.objects.link(light)

camera_data = bpy.data.cameras.new("Camera")
camera = bpy.data.objects.new("Camera", camera_data)
camera.location = (4.5, -5.0, 2.6)
camera.rotation_euler = (1.17, 0.0, 0.73)
scene.collection.objects.link(camera)
scene.camera = camera

world = bpy.data.worlds.new("World")
world.color = (0.05, 0.05, 0.06)
scene.world = world

bpy.context.view_layer.update()
result = bpy.ops.wm.save_as_mainfile(filepath=out, check_existing=False)
if "FINISHED" not in result:
    raise SystemExit("could not save the start file")
