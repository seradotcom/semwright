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
import time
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
    path.write_bytes(source_png(4, zlib.compress(b"".join(b"\0" + bytes(color) * 4 for _ in range(4)))))
    return path


def source_png(side, rows):
    def chunk(kind, body):
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", rows) + chunk(b"IEND", b""))


def resident():
    """The most memory this process has used, where the system tells."""
    try:
        import resource
    except ImportError:
        return 0
    return resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * (1 if sys.platform == "darwin" else 1024)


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
assert not image.has_data, "the pixels stay in memory"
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

# Every kind that can be packed, as Blender writes it. What the header declares is what Blender shows.
SETTINGS = bpy.context.scene.render.image_settings
for kind, suffix, depth, pixel in (
        ("PNG", "png", "8", 4), ("PNG", "png", "16", 16), ("JPEG", "jpg", "8", 4), ("WEBP", "webp", "8", 4),
        ("BMP", "bmp", "8", 4), ("TIFF", "tif", "8", 16), ("TIFF", "tif", "16", 16), ("OPEN_EXR", "exr", "16", 16),
        ("OPEN_EXR", "exr", "32", 16), ("HDR", "hdr", "32", 16)):
    path = workspace / f"kind-{depth}.{suffix}"
    drawn = bpy.data.images.new("Drawn", 37, 21, float_buffer=depth != "8")
    SETTINGS.file_format, SETTINGS.color_depth = kind, depth
    drawn.save_render(str(path))
    assert semantic._decoded_size(path.read_bytes()) == 37 * 21 * pixel, (kind, depth)
    held = bpy.data.images.load(str(path))
    assert store.image_pack(store._ref("images", held.name))["changed"] and tuple(held.size) == (37, 21), kind


# Small files that declare a picture no Blender can hold, and files that are cut short.
def declares(suffix, body):
    path = workspace / f"huge.{suffix}"
    path.write_bytes(body)
    return bpy.data.images.load(str(path))


def replaced(name, old, new):
    body = (workspace / name).read_bytes()
    assert old in body, name
    return body.replace(old, new, 1)


small, large = struct.pack(">II", 37, 21), struct.pack(">II", 60000, 60000)
refused("ResourceExhausted", declares("png", replaced("kind-8.png", small, large)))
refused("ResourceExhausted", declares("jpg", replaced("kind-8.jpg", struct.pack(">HH", 21, 37), struct.pack(">HH", 60000, 60000))))
refused("ResourceExhausted", declares("bmp", replaced("kind-8.bmp", struct.pack("<ii", 37, 21), struct.pack("<ii", 60000, -60000))))
refused("ResourceExhausted", declares("exr", replaced("kind-32.exr", struct.pack("<iiii", 0, 0, 36, 20), struct.pack("<iiii", 0, 0, 59999, 59999))))
refused("ResourceExhausted", declares("hdr", replaced("kind-32.hdr", b"-Y 21 +X 37", b"-Y 60000 +X 60000")))
refused("ResourceExhausted", declares("webp", b"RIFF\x16\0\0\0WEBPVP8X\n\0\0\0\0\0\0\0" + b"\xff\xff\0" * 2))
refused("ResourceExhausted", declares("tif", b"II*\0\x08\0\0\0\x02\0" + struct.pack("<HHIIHHII", 256, 4, 1, 60000, 257, 4, 1, 60000)))
# Headers that another reader could take for a larger picture than the one checked here.
def tiff(*entries):
    return b"II*\0\x08\0\0\0" + struct.pack("<H", len(entries)) + b"".join(struct.pack("<HHII", *entry) for entry in entries)


refused("Unsupported", declares("tif", tiff((256, 9, 1, 60000), (256, 4, 1, 10), (257, 9, 1, 60000), (257, 4, 1, 10))))
refused("Unsupported", declares("tif", tiff((256, 4, 1, 10), (256, 4, 1, 60000), (257, 4, 1, 10))))
refused("Unsupported", declares("tif", tiff((256, 4, 1, 10), (257, 4, 1, 10), (322, 9, 1, 60000), (323, 9, 1, 60000))))
refused("Unsupported", declares("tif", tiff((256, 4, 2, 10), (257, 4, 1, 10))))
refused("Unsupported", declares("tif", tiff((256, 4, 1, 10))))
refused("Unsupported", declares("hdr", b"#?RADIANCE\n\n-Y 60000 +X" + b" " * 52 + b"60000\n"))
refused("Unsupported", declares("hdr", b"#?RADIANCE\n\n-Y 60000\n+X 60000\n"))
# Headers without an end do not keep Blender busy.
started = time.monotonic()
refused("Unsupported", declares("jpg", b"\xff\xd8" + b"\xff" * (60 * 1024 * 1024)))
refused("Unsupported", declares("exr", b"\x76\x2f\x31\x01\x02\0\0\0" + b"a\0b\0\0\0\0\0" * 7_000_000))
assert time.monotonic() - started < 5, time.monotonic() - started
# The name does not decide what a file is.
refused("ResourceExhausted", declares("jpg", replaced("kind-8.png", small, large)))
for name in ("kind-8.png", "kind-8.jpg", "kind-8.webp", "kind-8.bmp", "kind-8.tif", "kind-32.exr", "kind-32.hdr"):
    body = (workspace / name).read_bytes()
    for length in range(1, 24):
        try:
            semantic._decoded_size(body[:length])
        except (struct.error, ValueError, LookupError):
            continue
        raise AssertionError((name, length))
refused("Unsupported", declares("png", (workspace / "kind-8.png").read_bytes()[:20]))

# Many compressed texts, each of which Blender would unpack.
def with_texts(name, count, kind=b"zTXt", flag=b""):
    body, text = (workspace / "kind-8.png").read_bytes(), zlib.compress(bytes(8_000_000), 9)
    chunk = kind + b"Comment\0" + flag + text
    packed = struct.pack(">I", len(chunk) - 4) + chunk + struct.pack(">I", zlib.crc32(chunk))
    (workspace / name).write_bytes(body[:33] + packed * count + body[33:])
    return name


def not_loaded(root, path):
    before = len(getattr(bpy.data, root))
    try:
        store.asset_load(root, path, "Never")
    except semantic.SemanticError as error:
        assert error.code == "ResourceExhausted" and len(getattr(bpy.data, root)) == before, error
        return
    raise AssertionError(path)


for name in (with_texts("texts.png", 990), with_texts("other.png", 990, b"iTXt", b"\1\0\0\0")):
    not_loaded("images", name)
    not_loaded("movieclips", name)
refused("ResourceExhausted", declares("png", (workspace / "texts.png").read_bytes()))
few = store.asset_load("images", with_texts("few.png", 3), "Few")
assert store.image_pack(few["ref"])["changed"]
plain = store.asset_load("images", with_texts("plain.png", 40, b"tEXt"), "Plain")
assert store.image_pack(plain["ref"])["changed"]

# More large pictures than the memory of a session holds at once.
wide = zlib.compress(b"".join(b"\0" + bytes((9, 9, 9)) * 4000 for _ in range(4000)), 1)
big = workspace / "big.png"
big.write_bytes(source_png(4000, wide))
peak = resident()
for number in range(45):
    made = store.asset_load("images", "big.png", f"Big{number}")
    assert store.image_pack(made["ref"])["changed"] and not bpy.data.images[f"Big{number}"].has_data
assert resident() - peak < 1_000_000_000, resident() - peak
assert color(bpy.data.images["Big44"]) == [0, 0, 0] and tuple(bpy.data.images["Big44"].size) == (4000, 4000)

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
