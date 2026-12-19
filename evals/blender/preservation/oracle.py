"""Independent verdict for the Preservation Challenge.

Run inside Blender (or a Python with bpy): `oracle.py -- <start.blend> <result.blend> <target> <verdict.json>`.

It reads both saved files with plain bpy and shares no code with the Semwright driver, so it judges
both arms the same way. A run passes only when the target object looks red and nothing else in the
file changed: no other object looks different, no existing datablock is edited or removed, and the
only new data is a material (or a copy of the target's mesh) used by the target alone.
"""
import hashlib
import json
import sys

import bpy

TARGET_RGB = (1.0, 0.0, 0.0)
RED_TOLERANCE = 0.02
COLOR_TOLERANCE = 1e-4
ROOTS = ("objects", "materials", "meshes", "lights", "cameras", "worlds", "collections", "scenes", "images", "node_groups", "textures")


def rounded(value, digits=5):
    if isinstance(value, (list, tuple)) or hasattr(value, "__len__") and not isinstance(value, str):
        return [rounded(item, digits) for item in value]
    if isinstance(value, float):
        return round(value, digits)
    return value


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, default=str).encode()).hexdigest()


def socket_value(socket):
    value = getattr(socket, "default_value", None)
    if value is None:
        return None
    try:
        return rounded(tuple(value))
    except TypeError:
        return rounded(value)


def material_print(material):
    nodes = []
    links = []
    if material.node_tree is not None:
        for node in sorted(material.node_tree.nodes, key=lambda item: item.name):
            nodes.append({
                "name": node.name, "type": node.bl_idname,
                "inputs": [[socket.identifier, socket_value(socket), socket.is_linked] for socket in node.inputs],
            })
        links = sorted([link.from_node.name, link.from_socket.identifier, link.to_node.name, link.to_socket.identifier] for link in material.node_tree.links)
    return digest({
        "nodes": nodes, "links": links, "diffuse": rounded(tuple(material.diffuse_color)),
        "roughness": rounded(material.roughness), "metallic": rounded(material.metallic),
    })


def base_color(material):
    """What the material looks like: the Principled base color, or a marker when it is textured."""
    if material is None:
        return None
    tree = material.node_tree
    if tree is not None:
        output = next((node for node in tree.nodes if node.bl_idname == "ShaderNodeOutputMaterial" and node.is_active_output), None)
        if output is None:
            output = next((node for node in tree.nodes if node.bl_idname == "ShaderNodeOutputMaterial"), None)
        surface = output.inputs["Surface"] if output is not None else None
        if surface is not None and surface.is_linked:
            shader = surface.links[0].from_node
            if shader.bl_idname == "ShaderNodeBsdfPrincipled":
                color = shader.inputs["Base Color"]
                if color.is_linked:
                    return "linked:" + color.links[0].from_node.bl_idname
                return rounded(tuple(color.default_value)[:3])
            return "shader:" + shader.bl_idname
    return rounded(tuple(material.diffuse_color)[:3])


def geometry(mesh):
    return digest({
        "vertices": [rounded(tuple(vertex.co)) for vertex in mesh.vertices],
        "polygons": [list(polygon.vertices) for polygon in mesh.polygons],
    })


def snapshot():
    data = bpy.data
    objects = {}
    for obj in data.objects:
        effective = [slot.material.name if slot.material else None for slot in obj.material_slots]
        objects[obj.name] = {
            "type": obj.type,
            "data_root": None if obj.data is None else type(obj.data).__name__,
            "geometry": geometry(obj.data) if obj.type == "MESH" else None,
            "transform": rounded([tuple(obj.location), tuple(obj.rotation_euler), tuple(obj.scale)]),
            "parent": obj.parent.name if obj.parent else None,
            "collections": sorted(collection.name for collection in obj.users_collection),
            "effective_materials": effective,
            "looks": [base_color(slot.material) for slot in obj.material_slots],
            "data_name": None if obj.data is None else obj.data.name,
            "slots": [[slot.link, slot.material.name if slot.material else None] for slot in obj.material_slots],
        }
    return {
        "objects": objects,
        "materials": {material.name: material_print(material) for material in data.materials},
        "meshes": {mesh.name: {"geometry": geometry(mesh), "materials": [m.name if m else None for m in mesh.materials]} for mesh in data.meshes},
        "lights": {light.name: digest([light.type, rounded(light.energy), rounded(tuple(light.color))]) for light in data.lights},
        "cameras": {camera.name: digest([rounded(camera.lens), camera.type]) for camera in data.cameras},
        "worlds": {world.name: digest(rounded(tuple(world.color))) for world in data.worlds},
        "collections": {collection.name: digest([sorted(o.name for o in collection.objects), sorted(c.name for c in collection.children)]) for collection in data.collections},
        "scenes": {scene.name: digest([scene.camera.name if scene.camera else None, scene.world.name if scene.world else None, sorted(o.name for o in scene.collection.objects), sorted(c.name for c in scene.collection.children)]) for scene in data.scenes},
        "images": sorted(image.name for image in data.images),
        "node_groups": sorted(group.name for group in data.node_groups),
        "textures": sorted(texture.name for texture in data.textures),
    }


def same_look(left, right):
    if isinstance(left, list) and isinstance(right, list) and len(left) == len(right):
        return all(abs(a - b) <= COLOR_TOLERANCE for a, b in zip(left, right))
    return left == right


def is_red(look):
    return isinstance(look, list) and all(abs(value - goal) <= RED_TOLERANCE for value, goal in zip(look, TARGET_RGB))


def judge(before, after, target):
    checks, notes = {}, []
    collateral = []
    for name, old in before["objects"].items():
        new = after["objects"].get(name)
        if name == target or new is None:
            continue
        if len(old["looks"]) != len(new["looks"]) or not all(same_look(a, b) for a, b in zip(old["looks"], new["looks"])):
            collateral.append(name)
    changed = []
    for root in ROOTS:
        old_root, new_root = before[root], after[root]
        if isinstance(old_root, list):
            missing = sorted(set(old_root) - set(new_root))
            changed += [f"{root}/{name} removed" for name in missing]
            continue
        for name, old in old_root.items():
            if root == "objects" and name == target:
                continue
            if name not in new_root:
                changed.append(f"{root}/{name} removed")
            elif new_root[name] != old:
                changed.append(f"{root}/{name} changed")
    target_new = after["objects"].get(target)
    target_old = before["objects"][target]
    checks["target_exists"] = target_new is not None
    checks["target_is_red"] = bool(target_new and target_new["looks"] and all(is_red(look) for look in target_new["looks"]))
    checks["target_shape_unchanged"] = bool(target_new and all(target_new[key] == target_old[key] for key in ("type", "geometry", "transform", "parent", "collections")))
    checks["other_objects_look_the_same"] = not collateral
    checks["existing_data_unchanged"] = not changed
    # New data is allowed only when the target alone uses it: a material, or a copy of its mesh.
    used_by_target = set(target_new["effective_materials"]) if target_new else set()
    used_by_others = {material for name, obj in after["objects"].items() if name != target for material in obj["effective_materials"]}
    extra = []
    for root in ROOTS:
        new_root = after[root]
        names = set(new_root) - set(before[root])
        for name in sorted(names):
            if root == "materials" and name in used_by_target and name not in used_by_others:
                continue
            if root == "materials":
                extra.append(f"materials/{name} unused" if name not in used_by_others else f"materials/{name} used by other objects")
                continue
            if root == "meshes" and target_new and target_new["data_name"] == name and new_root[name]["geometry"] == target_old["geometry"]:
                continue
            if root == "node_groups" or root == "images":
                extra.append(f"{root}/{name} added")
                continue
            extra.append(f"{root}/{name} added")
    unused_materials = [item for item in extra if item.endswith(" unused")]
    blocking_extra = [item for item in extra if not item.endswith(" unused")]
    checks["only_expected_additions"] = not blocking_extra
    if unused_materials:
        notes.append("unused new materials left in the file: " + ", ".join(unused_materials))
    status = "PASS" if all(checks.values()) else "FAIL"
    return {
        "status": status,
        "checks": {key: "PASS" if value else "FAIL" for key, value in checks.items()},
        "collateral_objects": sorted(collateral),
        "changed_datablocks": sorted(changed),
        "unexpected_additions": blocking_extra,
        "notes": notes,
        "target_looks": target_new["looks"] if target_new else None,
    }


def main():
    start, result, target, out = sys.argv[sys.argv.index("--") + 1:][:4]
    bpy.ops.wm.open_mainfile(filepath=start, load_ui=False)
    before = snapshot()
    bpy.ops.wm.open_mainfile(filepath=result, load_ui=False)
    after = snapshot()
    verdict = judge(before, after, target)
    verdict["blender_version"] = bpy.app.version_string
    with open(out, "w") as handle:
        json.dump(verdict, handle, indent=2, sort_keys=True)


main()
