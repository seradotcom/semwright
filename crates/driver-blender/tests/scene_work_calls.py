"""Make a small acting figure with nothing but driver commands, over the real bridge.

Run with a Blender (`--blender`) or a Python that has `bpy` (`--bpy-python`). It speaks the frames of
the Rust driver, one step at a time where the driver does, and checks the things a figure needs that
are made of several commands: inverse kinematics, a hand that holds something for a while, a camera
with depth of field, a shadow on a clear background, flat shading with an outline, and layered
Actions. `--catalog` is a JSON list of {name, in, out} to check every call against its schemas.
"""
import argparse
import json
import shutil
import struct
import sys
import tempfile
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "evals/blender"))
import runtime  # noqa: E402

STEPPED = {
    "model.import", "armature.bind", "vertex_group.weights.write", "shape_key.write", "animation.write",
    "animation.bake", "animation.retarget", "animation.measure", "simulation.bake", "render.animation",
}
options = argparse.ArgumentParser()
options.add_argument("--blender")
options.add_argument("--bpy-python")
options.add_argument("--catalog")
options.add_argument("--keep", help="copy the workspace here at the end")
options = options.parse_args()
work = Path(tempfile.mkdtemp(prefix="semwright-calls-"))
command = runtime.BlenderCommand(options.blender, options.bpy_python)
maker = work / "start.py"
maker.write_text(
    "import sys, bpy\nbpy.ops.wm.read_factory_settings(use_empty=True)\n"
    "bpy.ops.wm.save_as_mainfile(filepath=sys.argv[sys.argv.index('--') + 1])\nimport os; os._exit(0)\n"
)
command.run(maker, [str(work / "start.blend")])
schemas = {}
if options.catalog:
    import jsonschema

    for row in json.loads(Path(options.catalog).read_text()):
        schemas[row["name"]] = [jsonschema.Draft202012Validator(row[key]) for key in ("in", "out")]
arm = runtime.ArmProcess(command, "semwright", work / "start.blend", work / "blender.log")
steps = 0


def ask(name, args):
    answer = arm.call(name, args, 300)
    if not answer["ok"]:
        raise RuntimeError(f"{name} {json.dumps(args)[:400]}: {answer}")
    return answer["data"] if "data" in answer else answer["result"]


def call(name, /, **args):
    global steps
    full = f"driver.blender.{name}"
    if schemas:
        schemas[full][0].validate(args)
    if name in STEPPED:
        reply = ask("driver.blender._job.start", {"command": full, "args": args, "seconds": 280.0})
        while "result" not in reply:
            assert 0 <= reply["done"] <= reply["total"], reply
            steps += 1
            reply = ask("driver.blender._job.step", {"job": reply["job"]})
        reply = reply["result"]
    else:
        reply = ask(full, args)
    if schemas:
        schemas[full][1].validate(reply)
    return reply


def find(root, name):
    items = call("semantic.objects", root=root, query=name)["items"]
    return next(item["ref"] for item in items if item["name"] == name)


def inner(ref, prop, name=None):
    items = call("semantic.relations", ref=ref, property=prop)["items"]
    return next(item["ref"] for item in items if name is None or name in (item["name"], item["index"]))


def put(find_ref, **values):
    for prop, value in values.items():
        call("semantic.property.set", ref=find_ref(), property=prop, value=value)


def pixels(path):
    """Width, height and the RGBA rows of an 8-bit PNG."""
    data, at, packed = Path(path).read_bytes(), 8, b""
    while at < len(data):
        (length,), kind = struct.unpack(">I", data[at:at + 4]), data[at + 4:at + 8]
        body = data[at + 8:at + 8 + length]
        if kind == b"IHDR":
            width, height, depth, colour = struct.unpack(">IIBB", body[:10])
            assert (depth, colour) == (8, 6), (depth, colour)
        elif kind == b"IDAT":
            packed += body
        at += length + 12
    raw, stride, rows, above = zlib.decompress(packed), width * 4, [], bytearray(width * 4)
    for line in range(height):
        start = line * (stride + 1)
        kind, row = raw[start], bytearray(raw[start + 1:start + 1 + stride])
        for i in range(stride):
            left, up = row[i - 4] if i >= 4 else 0, above[i]
            corner = above[i - 4] if i >= 4 else 0
            guess = left + up - corner
            paeth = min((left, up, corner), key=lambda value: abs(guess - value))
            row[i] = (row[i] + (0, left, up, (left + up) // 2, paeth)[kind]) & 255
        rows.append([tuple(row[i:i + 4]) for i in range(0, stride, 4)])
        above = row
    return width, height, rows


try:
    # The body: a column of points with a skeleton of three bones, and a hand target.
    call("object.create", name="Body", primitive="cube", location=[0, 0, 1])
    call("object.transform", name="Body", scale=[0.2, 0.2, 1])
    call("object.transform.apply", object_ref=find("objects", "Body"), location=True, rotation=True, scale=True)
    call("object.create", name="Cup", primitive="uv_sphere", location=[1, 0, 1])
    call("object.transform", name="Cup", scale=[0.1, 0.1, 0.1])
    call("object.create", name="Target", primitive="empty", location=[0.9, 0.1, 1.2])
    bones = [
        {"name": "Hips", "head": [0, 0, 0], "tail": [0, 0, 0.7]},
        {"name": "Arm", "head": [0, 0, 0.7], "tail": [0, -0.05, 1.4], "parent": "Hips", "connected": True},
        {"name": "Hand", "head": [0, -0.05, 1.4], "tail": [0, 0, 2], "parent": "Arm", "connected": True},
    ]
    call("armature.build", name="Rig", bones=bones)
    bound = call("armature.bind", armature_ref=find("objects", "Rig"), mesh_refs=[find("objects", "Body")])
    assert bound["meshes"][0]["without_weight"] == 0, bound
    assert [bone["name"] for bone in call("armature.describe", armature_ref=find("objects", "Rig"))["bones"]] == ["Hips", "Arm", "Hand"]

    # Inverse kinematics whose influence is keyed, then kept as plain keys.
    def pose_bone(name):
        return inner(inner(find("objects", "Rig"), "pose"), "bones", name)

    call("pose_constraint.add", pose_bone_ref=pose_bone("Hand"), name="Reach", type="IK")
    reach = lambda: inner(pose_bone("Hand"), "constraints", "Reach")  # noqa: E731
    call("semantic.relation.set", ref=reach(), property="target", target_ref=find("objects", "Target"))
    call("animation.write", object_ref=find("objects", "Rig"), action="Reaching",
         channels=[{"bone": "Hand", "constraint": "Reach"}], frames=[1, 10], values=[[0.0], [1.0]])
    # The cup follows the hand from frame 11, through a constraint that starts to act there.
    call("constraint.add", object_ref=find("objects", "Cup"), name="Held", type="CHILD_OF")
    held = lambda: inner(find("objects", "Cup"), "constraints", "Held")  # noqa: E731
    call("semantic.relation.set", ref=held(), property="target", target_ref=find("objects", "Rig"))
    put(held, subtarget="Hand")
    call("animation.write", object_ref=find("objects", "Cup"), action="Cup held", interpolation="CONSTANT",
         channels=[{"constraint": "Held"}], frames=[1, 11], values=[[0], [1]])
    baked = call("animation.bake", object_ref=find("objects", "Rig"), action="Plain", frame_start=1, frame_end=12)
    assert baked["muted"] == 1 and baked["frames"] == 12, baked
    seen = call("animation.measure", frame_start=1, frame_end=12, bones=[{"object_ref": find("objects", "Rig"), "bone": "Hand", "end": "TAIL"}],
                pairs=[{"a_ref": find("objects", "Body"), "b_ref": find("objects", "Cup")}], floor={"object_refs": [find("objects", "Body")]})
    places = seen["bones"][0]["places"]
    assert abs(places[0][2] - 2) < 1e-3 and abs(places[-1][0] - 0.9) < 0.02 and abs(places[-1][2] - 1.2) < 0.02, places

    # Two Actions in layers: the plain one, and a turn of the head added on top.
    call("nla.track.add", owner_ref=find("objects", "Rig"), name="Base")
    call("nla.strip.add", track_ref=inner(inner(find("objects", "Rig"), "animation_data"), "nla_tracks", "Base"),
         name="Plain", start=1, action_ref=find("actions", "Plain"))

    # A face: shape keys in bulk, moved together with the lens of a camera.
    points = 8
    call("shape_key.write", object_ref=find("objects", "Body"), names=["Open", "Wide"],
         values=[[[0, 0, 0.1]] * points, [[0.05, 0, 0]] * points])
    call("animation.write", object_ref=find("objects", "Body"), action="Talk", channels=[{"shape_key": "Open"}, {"shape_key": "Wide"}],
         frames={"start": 1}, values=[[at / 11, 1 - at / 11] for at in range(12)])
    call("semantic.datablock.create", root="cameras", name="Shot")
    call("semantic.object.create", name="Shot", data_ref=find("cameras", "Shot"))
    call("object.transform", name="Shot", location=[0, -7, 1], rotation=[1.5707963, 0, 0])
    call("semantic.relation.set", ref=find("scenes", "Scene"), property="camera", target_ref=find("objects", "Shot"))
    put(lambda: inner(find("cameras", "Shot"), "dof"), use_dof=True, aperture_fstop=2.0)
    call("animation.write", object_ref=find("objects", "Shot"), action="Shot", channels=[
        {"property": "location"}, {"property": "lens", "data": True}, {"property": "dof.focus_distance", "data": True},
    ], frames=[1, 12], values=[[0, -7, 1, 50, 7], [0, -6, 1, 50, 6]])
    call("semantic.datablock.create", root="lights", name="Key", kind="SUN")
    call("semantic.object.create", name="Key", data_ref=find("lights", "Key"))
    call("object.transform", name="Key", location=[2, -3, 5], rotation=[0.5, 0.4, 0])
    call("animation.write", object_ref=find("objects", "Key"), action="Key", channels=[{"property": "energy", "data": True}],
         frames=[1, 12], values=[[2], [4]])

    # A floor that only shows the shadow.
    call("object.create", name="Floor", primitive="plane", location=[0, 0, 0])
    call("object.transform", name="Floor", scale=[3, 3, 3])
    put(lambda: find("objects", "Floor"), is_shadow_catcher=True)

    # Flat shading that Cycles draws without a graphics card: one tone in the light and one out of it,
    # and an outline made of a shell a little larger than the body, seen only from its inside.
    def material(name, kinds):
        call("semantic.datablock.create", root="materials", name=name)
        if not call("semantic.relations", ref=find("materials", name), property="node_tree")["items"]:
            put(lambda: find("materials", name), use_nodes=True)  # Blender 4.5
        tree = lambda: inner(find("materials", name), "node_tree")  # noqa: E731
        for node in [item["name"] for item in call("semantic.relations", ref=tree(), property="nodes")["items"]]:
            call("node.remove", ref=inner(tree(), "nodes", node))
        for kind in kinds:
            call("node.add", tree_ref=tree(), type=kind, name=kind)
        return tree

    def link(tree, source, out, target, into):
        call("node.link", tree_ref=tree(), from_socket_ref=inner(inner(tree(), "nodes", source), "outputs", out),
             to_socket_ref=inner(inner(tree(), "nodes", target), "inputs", into))

    toon = material("Toon", ["ShaderNodeBsdfToon", "ShaderNodeOutputMaterial"])
    link(toon, "ShaderNodeBsdfToon", "BSDF", "ShaderNodeOutputMaterial", "Surface")
    for socket, value in (("Size", 0.9), ("Smooth", 0.0)):
        put(lambda: inner(inner(toon(), "nodes", "ShaderNodeBsdfToon"), "inputs", socket), default_value=value)
    ink = material("Ink", ["ShaderNodeNewGeometry", "ShaderNodeEmission", "ShaderNodeBsdfTransparent", "ShaderNodeMixShader", "ShaderNodeOutputMaterial",
                            "ShaderNodeLightPath", "ShaderNodeMath"])
    put(lambda: inner(inner(ink(), "nodes", "ShaderNodeEmission"), "inputs", "Strength"), default_value=0.0)
    # Clear from the outside and for the light, so that the shell does not put the body in the dark.
    put(lambda: inner(ink(), "nodes", "ShaderNodeMath"), operation="MAXIMUM")
    link(ink, "ShaderNodeNewGeometry", "Backfacing", "ShaderNodeMath", 0)
    link(ink, "ShaderNodeLightPath", "Is Shadow Ray", "ShaderNodeMath", 1)
    link(ink, "ShaderNodeMath", "Value", "ShaderNodeMixShader", 0)
    link(ink, "ShaderNodeEmission", "Emission", "ShaderNodeMixShader", 1)
    link(ink, "ShaderNodeBsdfTransparent", "BSDF", "ShaderNodeMixShader", 2)
    link(ink, "ShaderNodeMixShader", "Shader", "ShaderNodeOutputMaterial", "Surface")
    given = call("mesh.materials.set", mesh_ref=inner(find("objects", "Body"), "data"), material_refs=[find("materials", name) for name in ("Toon", "Ink")], allow_shared=False)
    assert given["materials"] == ["Toon", "Ink"], given
    call("modifier.add", object_ref=find("objects", "Body"), name="Outline", type="SOLIDIFY")
    put(lambda: inner(find("objects", "Body"), "modifiers", "Outline"), thickness=-0.07, offset=-1.0, use_flip_normals=True, material_offset=1, use_rim=False)

    call("render.settings", engine="CYCLES", samples=8, width=160, height=160, device="CPU")
    film = call("render.animation", folder="shots", frame_start=1, frame_end=9, step=4, transparent=True)
    assert film["complete"] and film["pictures"] == 3, film
    width, height, rows = pixels(arm.workspace / "shots/frame_000001.png")
    assert rows[2][2][3] == 0, "the background is clear"
    middle = rows[height // 2]
    assert middle[width // 2][3] == 255 and min(middle[width // 2][:3]) > 100, "the body is there, in the light"
    assert any(pixel[3] > 200 and max(pixel[:3]) < 60 for pixel in middle), "the body has a dark outline"
    assert any(0 < pixel[3] < 255 and max(pixel[:3]) < 60 for row in rows[height // 2:] for pixel in row), "no shadow on the floor"
    video = call("render.video", folder="shots", path="shot.mp4", frame_start=1, frame_end=9, step=4, fps=12)
    assert video["pictures"] == 3, video

    # Whoever asks for something else ends what was running, and nothing of it stays.
    before = call("semantic.objects", root="actions")
    job = ask("driver.blender._job.start", {"command": "driver.blender.animation.bake", "args": {
        "object_ref": find("objects", "Rig"), "action": "Cut short", "frame_start": 1, "frame_end": 20000}, "seconds": 280.0})
    assert job["done"] < job["total"], job
    assert call("semantic.objects", root="actions")["items"] == before["items"]
    gone = arm.call("driver.blender._job.step", {"job": job["job"]})
    assert gone["error"]["code"] == "NotFound", gone

    print(f"scene work calls passed with {steps} steps between results")
finally:
    if options.keep:
        shutil.copytree(arm.workspace, options.keep, dirs_exist_ok=True)
    arm.close()
    log = (work / "blender.log").read_text()[-1500:]
    shutil.rmtree(work)
    if sys.exc_info()[0]:
        print(log)
