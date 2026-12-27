"""Real-Blender oracle for driver.blender.image.pack.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/image_pack_oracle.py
(or with any Python that can `import bpy`).
"""
import hashlib
import importlib.util
import os
import struct
import sys
import tempfile
import types
import zlib
from pathlib import Path

import bpy

SOURCE = Path(__file__).resolve().parents[1] / "src"
package = types.ModuleType("semwright_blender_runtime")
package.__path__ = [str(SOURCE)]
sys.modules["semwright_blender_runtime"] = package
spec = importlib.util.spec_from_file_location("semwright_blender_runtime.semantic", SOURCE / "semantic.py")
semantic = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = semantic
spec.loader.exec_module(semantic)

base = Path(tempfile.mkdtemp(prefix="semwright-pack-")).resolve(strict=True)
workspace = base / "workspace"
(workspace / "textures").mkdir(parents=True)
store = semantic.SemanticStore(bpy, workspace)


def png(path, color):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    rows = b"".join(b"\0" + bytes(color) * 4 for _ in range(4))
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 4, 4, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))
    return path


def refused(code, image):
    try:
        store.image_pack(store._ref("images", image.name))
    except semantic.SemanticError as error:
        assert error.code == code, (error.code, code, str(error))
        return
    raise AssertionError(f"expected {code}")


def swap(path, target):
    path.unlink()
    path.symlink_to(target)


def color(image):
    return [round(value) for value in image.pixels[0:3]]


source = png(workspace / "textures" / "wood.png", (255, 0, 0))
loaded = store.asset_load("images", "textures/wood.png", "Wood")
image = bpy.data.images["Wood"]
material = bpy.data.materials.new("Wood")
material.use_nodes = True
material.node_tree.nodes.new("ShaderNodeTexImage").image = image
material.use_fake_user = True

# The file changed after it was loaded: what is packed is what is shown.
png(source, (0, 255, 0))
generation = store.generation
result = store.image_pack(loaded["ref"])
assert result["sha256"] == hashlib.sha256(source.read_bytes()).hexdigest() and result["bytes"] == source.stat().st_size
assert result["users"] == 1 and store.generation == generation + 1 and color(image) == [0, 1, 0], result
refused("Conflict", image)

bpy.ops.wm.save_as_mainfile(filepath=str(workspace / "scene.blend"))
source.unlink()
bpy.ops.wm.open_mainfile(filepath=str(workspace / "scene.blend"))
store.changed()
assert color(bpy.data.images["Wood"]) == [0, 1, 0] and bpy.data.images["Wood"].packed_file is not None

# Only files of the workspace, whatever the document says about where its images are.
outside = png(base / "secret.png", (0, 0, 255))
refused("PolicyDenied", bpy.data.images.load(str(outside)))
crossing = bpy.data.images.load(str(outside))
crossing.filepath = "//../secret.png"
refused("PolicyDenied", crossing)
if hasattr(os, "symlink") and sys.platform != "win32":
    (workspace / "link.png").symlink_to(outside)
    refused("PolicyDenied", bpy.data.images.load(str(workspace / "link.png")))
    (workspace / "folder").symlink_to(base)
    refused("PolicyDenied", bpy.data.images.load(str(workspace / "folder" / "secret.png")))

    # The file becomes a link after it was checked and before it is read.
    late = png(workspace / "late.png", (0, 0, 9))
    raced, checked = bpy.data.images.load(str(late)), store._asset_path
    store._asset_path = lambda *args: (checked(*args), swap(late, outside))[0]
    refused("BackendFailed", raced)
    store._asset_path = checked
    assert raced.packed_file is None
    os.link(outside, workspace / "second-name.png")
    refused("PolicyDenied", bpy.data.images.load(str(workspace / "second-name.png")))
    outside.unlink()

# An image that several Objects show changes for all of them, so that has to be meant.
shared = bpy.data.images.load(str(png(workspace / "shared.png", (255, 255, 255))))
paint = bpy.data.materials.new("Shared")
paint.use_nodes = True
paint.node_tree.nodes.new("ShaderNodeTexImage").image = shared
for number in range(2):
    data = bpy.data.meshes.new(f"Wall{number}")
    data.materials.append(paint)
    bpy.context.scene.collection.objects.link(bpy.data.objects.new(f"Wall{number}", data))
refused("Conflict", shared)
assert shared.packed_file is None
assert store.image_pack(store._ref("images", shared.name), allow_shared=True)["changed"] and color(shared) == [1, 1, 1]

generated = bpy.data.images.new("Generated", 4, 4)
refused("Unsupported", generated)
painted = bpy.data.images.load(str(png(workspace / "painted.png", (9, 9, 9))))
painted.pixels[0] = 1.0
refused("Conflict", painted)
gone = bpy.data.images.load(str(png(workspace / "gone.png", (9, 9, 9))))
(workspace / "gone.png").unlink()
refused("NotFound", gone)
(workspace / "text.png").write_text("this is not a picture")
text = bpy.data.images.load(str(workspace / "text.png"))
refused("Unsupported", text)
assert text.packed_file is None

print(f"image pack oracle passed on Blender {bpy.app.version_string}")
