"""Record whether three kinds of change reach the effect snapshot, without asserting.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/review_cases.py
"""
import importlib.util
import struct
import tempfile
from pathlib import Path

import bpy

SEMANTIC = Path(__file__).resolve().parents[1] / "src" / "semantic.py"
spec = importlib.util.spec_from_file_location("semwright_blender_semantic_review", SEMANTIC)
semantic = importlib.util.module_from_spec(spec)
spec.loader.exec_module(semantic)
workspace = Path(tempfile.mkdtemp(prefix="semwright-review-")).resolve(strict=True)
store = semantic.SemanticStore(bpy, workspace)


def snapshot():
    return store.state(None)


def report(case, before, after):
    a = {(entry["root"], entry["name"]): entry for entry in before["ids"]}
    b = {(entry["root"], entry["name"]): entry for entry in after["ids"]}
    moved = sorted(f"{key[0]}/{key[1]}" for key in a.keys() | b.keys() if a.get(key) != b.get(key))
    print(f"REVIEW_CASE {case}: seen={bool(moved)} changed={moved} complete={after['complete']} gaps={after['gaps']}", flush=True)


mesh = bpy.data.meshes.new("Rig")
mesh.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0)], [], [(0, 1, 2)])
body = bpy.data.objects.new("Rig", mesh)
bpy.context.scene.collection.objects.link(body)

# 1. A custom property named like a built-in one.
body["location"] = "warehouse"
print(f"REVIEW_NOTE location rna={body.bl_rna.properties['location'].is_runtime} custom={body['location']!r} built_in={tuple(body.location)}")
before = snapshot()
body["location"] = "dock"
report("custom_property_named_like_builtin", before, snapshot())

# 2. Vertex group weights.
group = body.vertex_groups.new(name="Spine")
group.add([0, 1, 2], 0.5, "REPLACE")
before = snapshot()
group.add([1], 0.9, "REPLACE")
report("vertex_group_weight", before, snapshot())

# 3. Packed file bytes: a WAV file packed into the .blend, then replaced by another one.
def wav(path, sample):
    frames = struct.pack("<8h", *([sample] * 8))
    header = b"RIFF" + struct.pack("<I", 36 + len(frames)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, 8000, 16000, 2, 16)
    path.write_bytes(header + b"data" + struct.pack("<I", len(frames)) + frames)


first = workspace / "first.wav"
second = workspace / "second.wav"
wav(first, 100)
wav(second, -100)
sound = bpy.data.sounds.load(str(first))
sound.use_fake_user = True
sound.pack()
before = snapshot()
sound.unpack(method="REMOVE")
sound.filepath = str(second)
sound.pack()
sound.filepath = str(first)
print(f"REVIEW_NOTE sound packed_size={sound.packed_file.size if sound.packed_file else None}")
report("packed_file_bytes", before, snapshot())

print("review cases finished")
