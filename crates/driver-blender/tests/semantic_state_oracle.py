"""Real-Blender oracle for the effect-oriented semantic state snapshot.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/semantic_state_oracle.py

Scene construction below uses bpy directly because it is oracle setup, not driver behaviour. The
assertions only read `SemanticStore.state`, the surface the driver exposes.
"""
import importlib.util
import json
import tempfile
import time
from pathlib import Path

import bpy

SEMANTIC = Path(__file__).resolve().parents[1] / "src" / "semantic.py"
spec = importlib.util.spec_from_file_location("semwright_blender_semantic", SEMANTIC)
semantic = importlib.util.module_from_spec(spec)
spec.loader.exec_module(semantic)

workspace = Path(tempfile.mkdtemp(prefix="semwright-state-")).resolve(strict=True)
store = semantic.SemanticStore(bpy, workspace)


def snapshot(detail=None):
    started = time.monotonic()
    state = store.state(detail)
    elapsed = time.monotonic() - started
    encoded = json.dumps(state, separators=(",", ":"))
    assert len(encoded.encode("utf-8")) < 1_048_576, "snapshot exceeds the driver frame budget"
    print(f"snapshot ids={len(state['ids'])} bytes={len(encoded)} seconds={elapsed:.3f} complete={state['complete']} gaps={state['gaps']}")
    # A snapshot is incomplete exactly when it names what it could not read.
    assert state["complete"] == (not state["gaps"] and all(entry["complete"] for entry in state["ids"])), state["gaps"]
    return state


def index(state):
    return {(entry["root"], entry["name"]): entry for entry in state["ids"]}


def changed(before, after):
    """Return {(root, name): {aspect,...}} plus added/removed identities."""
    a, b = index(before), index(after)
    out = {}
    for key in a.keys() | b.keys():
        if key not in a:
            out[key] = {"added"}
        elif key not in b:
            out[key] = {"removed"}
        else:
            aspects = {aspect for aspect in ("values", "relations", "content") if a[key][aspect] != b[key][aspect]}
            if aspects:
                out[key] = aspects
    return out


# Deterministic baseline scene.
for collection in (bpy.data.objects, bpy.data.meshes, bpy.data.materials, bpy.data.cameras, bpy.data.lights):
    for item in list(collection):
        collection.remove(item, do_unlink=True)
mesh = bpy.data.meshes.new("Body")
mesh.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0)], [], [(0, 1, 2, 3)])
mesh.update()
body = bpy.data.objects.new("Body", mesh)
anchor = bpy.data.objects.new("Anchor", None)
scene = bpy.context.scene
scene.collection.objects.link(body)
scene.collection.objects.link(anchor)
props = bpy.data.collections.new("Props")
scene.collection.children.link(props)
material = bpy.data.materials.new("Paint")
if material.node_tree is None:  # Blender 4.x; Blender 5 materials always have nodes
    material.use_nodes = True
body.data.materials.append(material)

base = snapshot()
assert base["schema"] == "blender-semantic-state/v2"
assert base["complete"], f"baseline scene must be fully covered: {base['gaps']}"
assert all("ref" not in entry for entry in base["ids"]), "snapshot entries must not carry refs"
assert changed(base, snapshot()) == {}, "two reads of the same state must be identical"

# 1. Managed scalar edit is a values change on exactly one ID.
body.location = (2.0, 0.0, 0.0)
step = snapshot()
assert changed(base, step) == {("objects", "Body"): {"values"}}, changed(base, step)
detail = snapshot([{"root": "objects", "name": "Body"}])["details"][0]
assert detail["properties"]["location"] == [2.0, 0.0, 0.0], detail["properties"]["location"]
assert "matrix_world" not in detail["properties"], "derived matrices are not settable values"
assert "name" not in detail["properties"]

# 2. Writable pointer to a persistent ID is a relation change.
base = step
body.parent = anchor
step = snapshot()
delta = changed(base, step)
assert delta.get(("objects", "Body"), set()) >= {"relations"}, delta
detail = snapshot([{"root": "objects", "name": "Body"}])["details"][0]
assert detail["pointers"]["parent"] == {"target": {"root": "objects", "name": "Anchor"}, "writable": True}, detail["pointers"]["parent"]
assert detail["pointers"]["data"]["writable"] is False, "Object.data needs domain-specific semantics"

# 3. Linking into a collection is a linkable relation change on the collection.
base = snapshot()
props.objects.link(anchor)
step = snapshot()
delta = changed(base, step)
assert "relations" in delta.get(("collections", "Props"), set()), delta
detail = snapshot([{"root": "collections", "name": "Props"}])["details"][0]
assert detail["collections"]["objects"] == {"members": [{"root": "objects", "name": "Anchor"}], "linkable": True}, detail["collections"]

# 4. Geometry edits are content changes on the mesh, never values.
base = step
body_before = snapshot([{"root": "objects", "name": "Body"}])["details"][0]
mesh.vertices[2].co = (1.0, 1.0, 0.5)
step = snapshot()
body_after = snapshot([{"root": "objects", "name": "Body"}])["details"][0]
moved = sorted(key for key in body_after["properties"] if body_before["properties"].get(key) != body_after["properties"][key])
assert changed(base, step) == {("meshes", "Body"): {"content"}}, (changed(base, step), moved)
detail = snapshot([{"root": "meshes", "name": "Body"}])["details"][0]
assert "geometry" in detail["content"]

# 5. Embedded node-tree edits are content changes on the material.
base = step
principled = next(node for node in material.node_tree.nodes if node.type == "BSDF_PRINCIPLED")
principled.inputs["Roughness"].default_value = 0.125
step = snapshot()
assert changed(base, step) == {("materials", "Paint"): {"content"}}, changed(base, step)

# 6. Additions and removals are identities, not digests.
base = step
bpy.data.materials.new("Extra")
step = snapshot()
assert changed(base, step) == {("materials", "Extra"): {"added"}}, changed(base, step)
bpy.data.materials.remove(bpy.data.materials["Extra"])
assert changed(base, snapshot()) == {}


# 6b. Custom (ID) properties are not RNA properties, but a change to one is a content change.
base = snapshot()
body["delivery_status"] = "staging"
step = snapshot()
assert changed(base, step) == {("objects", "Body"): {"content"}}, changed(base, step)
detail = snapshot([{"root": "objects", "name": "Body"}])["details"][0]
assert "custom_properties" in detail["content"], sorted(detail["content"])
base = step
body["delivery_status"] = "final"
assert changed(base, snapshot()) == {("objects", "Body"): {"content"}}
base = snapshot()
scene["pipeline"] = {"stage": 1, "weights": [0.5, 0.25]}
step = snapshot()
assert changed(base, step) == {("scenes", scene.name): {"content"}}, changed(base, step)
base = step
scene["pipeline"]["weights"] = [0.5, 0.75]
assert changed(base, snapshot()) == {("scenes", scene.name): {"content"}}, "nested custom values are read"

# 6c. Text datablocks are read by content only: an added text and an edited body are both seen.
base = snapshot()
notes = bpy.data.texts.new("DeliveryNotes")
notes.write("Draft 2")
notes.use_fake_user = True
step = snapshot()
assert changed(base, step) == {("texts", "DeliveryNotes"): {"added"}}, changed(base, step)
base = step
notes.write(" and 3")
assert changed(base, snapshot()) == {("texts", "DeliveryNotes"): {"content"}}, "a text body edit is a content change"
detail = snapshot([{"root": "texts", "name": "DeliveryNotes"}])["details"][0]
assert detail["properties"] == {} and detail["pointers"] == {}, "texts never yield typed values or relations"
assert "body" in detail["content"]

# 6d. A matrix value has no typed form, but changing it is still seen.
base = snapshot()
body.matrix_parent_inverse = ((1, 0, 0, 0.5), (0, 1, 0, 0), (0, 0, 1, 0), (0, 0, 0, 1))
step = snapshot()
assert ("objects", "Body") in changed(base, step), "matrix_parent_inverse changes must be visible"

# 6e. A budget that runs out makes the snapshot incomplete and names the limit and the place.
long_curve = bpy.data.curves.new("LongPath", "CURVE")
long_curve.splines.new("POLY").points.add(semantic.STATE_MAX_COLLECTION_ITEMS)
over = snapshot()
assert not over["complete"], "an oversized collection cannot be fully read"
expected = f"collection_items at curves/LongPath.splines[0].points ({semantic.STATE_MAX_COLLECTION_ITEMS + 1})"
assert expected in over["gaps"], over["gaps"]
bpy.data.curves.remove(long_curve)
assert snapshot()["complete"]

# 6f. A custom property named like one of Blender's own is a separate value, and is read.
base = snapshot()
body["location"] = "warehouse"
step = snapshot()
assert changed(base, step) == {("objects", "Body"): {"content"}}, changed(base, step)
base = step
body["location"] = "dock"
assert changed(base, snapshot()) == {("objects", "Body"): {"content"}}, "obj['location'] is not obj.location"
del body["location"]

# 6f2. Since Blender 5.0, properties registered from Python (Cycles' scene.cycles) are stored apart
# from custom ones, so a custom key of the same name is a separate value and must be read.
assert hasattr(scene, "cycles"), "the bundled Cycles add-on registers scene.cycles"
if bpy.app.version >= (5, 0, 0):
    samples = scene.cycles.samples
    base = snapshot()
    scene["cycles"] = "render farm A"
    print(f"scene['cycles']={scene['cycles']!r} scene.cycles.samples={scene.cycles.samples} (was {samples})")
    assert scene.cycles.samples == samples, "the custom key is not the add-on's settings"
    step = snapshot()
    assert changed(base, step) == {("scenes", scene.name): {"content"}}, changed(base, step)
    base = step
    scene["cycles"] = "render farm B"
    assert changed(base, snapshot()) == {("scenes", scene.name): {"content"}}, "scene['cycles'] is read"
    del scene["cycles"]
else:
    print(f"scene.keys() include cycles: {'cycles' in scene.keys()}")

# 6g. Vertex group weights are neither attributes nor RNA values; repainting them is still seen.
weighted = bpy.data.meshes.new("Weighted")
weighted.from_pydata([(0, 0, 0), (1, 0, 0), (1, 1, 0)], [], [(0, 1, 2)])
holder = bpy.data.objects.new("WeightHolder", weighted)
scene.collection.objects.link(holder)
spine = holder.vertex_groups.new(name="Spine")
spine.add([0, 1, 2], 0.5, "REPLACE")
base = snapshot()
spine.add([1], 0.9, "REPLACE")
step = snapshot()
assert changed(base, step) == {("meshes", "Weighted"): {"content"}}, changed(base, step)
base = step
spine.remove([2])
assert changed(base, snapshot()) == {("meshes", "Weighted"): {"content"}}, "removing a vertex from a group is seen"
bpy.data.objects.remove(holder)
bpy.data.meshes.remove(weighted)

# 6h. The bytes of a file packed into the .blend are read: replacing them is a content change.
def write_wav(path, sample):
    import struct

    frames = struct.pack("<8h", *([sample] * 8))
    header = b"RIFF" + struct.pack("<I", 36 + len(frames)) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 1, 8000, 16000, 2, 16)
    path.write_bytes(header + b"data" + struct.pack("<I", len(frames)) + frames)


write_wav(workspace / "cue-a.wav", 100)
write_wav(workspace / "cue-b.wav", -100)
cue = bpy.data.sounds.load(str(workspace / "cue-a.wav"))
cue.use_fake_user = True
cue.pack()
base = snapshot()
cue.unpack(method="REMOVE")
cue.filepath = str(workspace / "cue-b.wav")
cue.pack()
cue.filepath = str(workspace / "cue-a.wav")
step = snapshot()
assert changed(base, step) == {("sounds", cue.name): {"content"}}, changed(base, step)
assert step["complete"], step["gaps"]
bpy.data.sounds.remove(cue)

# 7. A saved file reloads to the same snapshot: digests are portable across files and sessions.
before_save = snapshot()
every = [{"root": entry["root"], "name": entry["name"]} for entry in before_save["ids"]]
details_before = []
for i in range(0, len(every), 8):
    try:
        details_before.append(store.state(every[i:i + 8])["details"])
    except semantic.SemanticError as error:
        raise AssertionError(f"listed datablocks must be expandable: {every[i:i + 8]} {error}") from error
saved = workspace / "state.blend"
bpy.ops.wm.save_as_mainfile(filepath=str(saved), check_existing=False)
bpy.ops.wm.open_mainfile(filepath=str(saved), load_ui=False)
reloaded_store = semantic.SemanticStore(bpy, workspace)
reloaded = reloaded_store.state()
delta = changed(before_save, reloaded)
if delta:
    flat_before = {(d["root"], d["name"]): d for batch in details_before for d in batch}
    report = {}
    for key, aspects in delta.items():
        if key not in flat_before or aspects & {"added", "removed"}:
            report[key] = sorted(aspects)
            continue
        after = reloaded_store.state([{"root": key[0], "name": key[1]}])["details"][0]
        before = flat_before[key]
        report[key] = {
            field: sorted(k for k in set(before[field]) | set(after[field]) if before[field].get(k) != after[field].get(k))
            for field in ("properties", "pointers", "collections", "content")
        }
    raise AssertionError(f"reload changed the snapshot: {delta} {report}")

# 8. Detail requests are validated.
for invalid in ([{"root": "screens", "name": "x"}], [{"root": "objects"}], [{"root": "objects", "name": "Body"}] * 2, [{"root": "objects", "name": f"o{i}"} for i in range(9)]):
    try:
        store.state(invalid)
    except semantic.SemanticError as error:
        assert error.code == "InvalidArgument", error.code
    else:
        raise AssertionError(f"invalid detail request accepted: {invalid}")
try:
    semantic.SemanticStore(bpy, workspace).state([{"root": "objects", "name": "Missing"}])
except semantic.SemanticError as error:
    assert error.code == "NotFound", error.code
else:
    raise AssertionError("missing datablock detail accepted")

# Sequence effect spans behave the same on Blender 4.x (``frame_end``) and 5.x (``length``): an end of 0
# derives the span from the inputs, an explicit end sets it, and an end at or before the start is refused.
span_scene = bpy.data.scenes.new("EffectSpan")
span_store = semantic.SemanticStore(bpy, workspace)


def current(reference):
    return reference.rsplit("@", 1)[0] + f"@{span_store.generation}"


def span_scene_ref():
    return span_store._ref("scenes", span_scene.name)


first = span_store.sequence_effect_add(span_scene_ref(), "SpanA", "COLOR", 1, 10, 40)
second = span_store.sequence_effect_add(span_scene_ref(), "SpanB", "COLOR", 2, 20, 60)
span_store.sequence_effect_add(span_scene_ref(), "SpanCross", "CROSS", 3, 20, 0, current(first["ref"]), current(second["ref"]))
strips = span_scene.sequence_editor.strips
assert (strips["SpanA"].frame_final_start, strips["SpanA"].frame_final_end) == (10, 40)
assert (strips["SpanCross"].frame_final_start, strips["SpanCross"].frame_final_end) == (20, 40)
for end in (20, 5):
    try:
        span_store.sequence_effect_add(span_scene_ref(), f"SpanBad{end}", "CROSS", 4, 20, end, current(first["ref"]), current(second["ref"]))
    except semantic.SemanticError as error:
        assert error.code == "InvalidArgument", error.code
    else:
        raise AssertionError(f"effect end {end} at or before its start accepted")
assert "SpanBad20" not in strips and "SpanBad5" not in strips

# What a save keeps, through the save path effect.apply uses: a copy written next to the file,
# then reopened. Blender drops a datablock with no users, whether it was created that way or lost
# its last user; apply then names it in changed_on_save.
created_unused = bpy.data.materials.new("CreatedUnused")
last_user_taken = bpy.data.materials.new("LastUserTaken")
holder = bpy.data.meshes.new("Holder")
holder.use_fake_user = True
holder.materials.append(last_user_taken)
holder.materials.pop()
before_save = {
    name: (int(bpy.data.materials[name].users), bool(bpy.data.materials[name].use_fake_user))
    for name in ("CreatedUnused", "LastUserTaken")
}
kept_path = workspace / "kept.blend"
bpy.ops.wm.save_as_mainfile(filepath=str(kept_path), check_existing=False, copy=True)
bpy.ops.wm.open_mainfile(filepath=str(kept_path), load_ui=False, use_scripts=False)
for name, (users, fake) in before_save.items():
    print(f"SAVE_KEEPS {name}: users={users} use_fake_user={fake} kept={name in bpy.data.materials}")
    assert (users, fake) == (0, False) and name not in bpy.data.materials, name

print("semantic state oracle passed")
