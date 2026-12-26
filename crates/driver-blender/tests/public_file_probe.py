"""Read real public .blend files the way an effect plan does, and report what the snapshot saw.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/public_file_probe.py -- \
    --semantic <semantic.py> --label <name> [--record-only] <file.blend>...

Each file is opened, read three times, read again with the details of every mesh (eight at a
time, as a plan asks for them), saved to a copy next to it and read once more after reopening the
copy. A second pass reads every file again from a copy this Blender saved, one after another in
the same session, the way a series of plans does. One `PUBLIC_FILE_PROBE` JSON line per file and
pass records completeness, the gaps the snapshot named, whether repeated readings agree, what a
save and reopen changed, and any exception. With `--record-only` the probe never fails, so it can
describe a driver revision that predates the gap report; otherwise an exception or two readings of
one unchanged file that disagree fail the run.

The files are third-party data: autoexec stays disabled and nothing in them is run.
"""
import argparse
import importlib.util
import json
import sys
import tempfile
import traceback
from pathlib import Path

import bpy

arguments = argparse.ArgumentParser()
arguments.add_argument("--semantic", required=True)
arguments.add_argument("--label", required=True)
arguments.add_argument("--record-only", action="store_true")
arguments.add_argument("files", nargs="+")
options = arguments.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else [])

spec = importlib.util.spec_from_file_location("semwright_blender_semantic_probe", options.semantic)
semantic = importlib.util.module_from_spec(spec)
spec.loader.exec_module(semantic)

workspace = Path(tempfile.mkdtemp(prefix="semwright-probe-")).resolve(strict=True)


def read(detail=None):
    return semantic.SemanticStore(bpy, workspace).state(detail)


def summary(state):
    return {
        "complete": state["complete"],
        "ids": len(state["ids"]),
        "incomplete_ids": [f"{entry['root']}/{entry['name']}" for entry in state["ids"] if not entry["complete"]][:16],
        "gaps": state.get("gaps"),
    }


def dump(value, path, depth, out):
    """Plain RNA values under `value`, by path, to name what a digest difference is made of."""
    rna = getattr(value, "bl_rna", None)
    if rna is None or depth > 3 or len(out) > 4096:
        return
    for prop in rna.properties:
        identifier = prop.identifier
        if identifier == "rna_type":
            continue
        try:
            item = getattr(value, identifier)
        except Exception as error:
            out[f"{path}.{identifier}"] = f"<{type(error).__name__}>"
            continue
        if prop.type == "POINTER":
            if item is not None and not isinstance(item, bpy.types.ID):
                dump(item, f"{path}.{identifier}", depth + 1, out)
            else:
                out[f"{path}.{identifier}"] = repr(getattr(item, "name", item))
        elif prop.type == "COLLECTION":
            out[f"{path}.{identifier}"] = f"<{len(item)} items>"
        elif isinstance(item, (set, frozenset)):
            out[f"{path}.{identifier}"] = repr(sorted(item))
        elif hasattr(item, "__len__") and not isinstance(item, str):
            out[f"{path}.{identifier}"] = repr(list(item))[:256]
        else:
            out[f"{path}.{identifier}"] = repr(item)


def raw(entry):
    """Values and custom properties of one datablock, read without the driver."""
    item = getattr(bpy.data, entry["root"]).get(entry["name"])
    out = {}
    if item is None:
        return out
    dump(item, "", 0, out)
    for key in item.keys():
        value = item[key]
        out[f"[{key}]"] = f"{type(value).__name__} {value.to_dict() if hasattr(value, 'to_dict') else value.to_list() if hasattr(value, 'to_list') else value!r}"[:256]
    return out


def changed_ids(before, after):
    before = {(entry["root"], entry["name"]): entry for entry in before["ids"]}
    after = {(entry["root"], entry["name"]): entry for entry in after["ids"]}
    moved = []
    for key in sorted(set(before) | set(after)):
        old, new = before.get(key), after.get(key)
        if old == new:
            continue
        if old is None or new is None:
            moved.append(f"{key[0]}/{key[1]}: {'added' if old is None else 'removed'}")
        else:
            aspects = [aspect for aspect in ("values", "relations", "content", "complete") if old.get(aspect) != new.get(aspect)]
            moved.append(f"{key[0]}/{key[1]}: {','.join(aspects)}")
    shared = [{"root": key[0], "name": key[1]} for key in sorted(set(before) & set(after)) if before[key] != after[key]]
    return moved, shared[:8]


def probe(path, label):
    record = {"label": label, "file": path.name, "readings": [], "errors": []}
    try:
        bpy.ops.wm.open_mainfile(filepath=str(path), load_ui=True, use_scripts=False)
        readings = [read() for _ in range(3)]
        record["readings"] = [summary(state) for state in readings]
        record["stable"] = all(state["ids"] == readings[0]["ids"] for state in readings[1:])
        meshes = [{"root": "meshes", "name": entry["name"]} for entry in readings[0]["ids"] if entry["root"] == "meshes"]
        for start in range(0, len(meshes), 8):
            try:
                detailed = read(meshes[start:start + 8])
                record["stable"] = record["stable"] and detailed["ids"] == readings[0]["ids"]
            except Exception as error:
                record["errors"].append({"step": f"mesh details {start}", "type": type(error).__name__, "message": str(error)[:512]})
        # Next to the original, so relative paths stay as they are, as when apply saves in place.
        copy = path.with_name(f"reopened-{path.name}")
        bpy.ops.wm.save_as_mainfile(filepath=str(copy), check_existing=False, copy=True)
        original_raw = {f"{entry['root']}/{entry['name']}": raw(entry) for entry in readings[0]["ids"]}
        bpy.ops.wm.open_mainfile(filepath=str(copy), load_ui=True, use_scripts=False)
        reopened = read()
        record["reopened"] = summary(reopened)
        record["reopened_equal"] = reopened["ids"] == readings[0]["ids"]
        moved, shared = changed_ids(readings[0], reopened)
        record["reopened_changes"] = moved[:16]
        fields = []
        for entry in shared:
            key = f"{entry['root']}/{entry['name']}"
            old, new = original_raw.get(key, {}), raw(entry)
            fields.extend(f"{key}{name}: {old.get(name)} -> {new.get(name)}"[:300] for name in sorted(set(old) | set(new)) if old.get(name) != new.get(name))
        # A datablock that a save dropped: what kept it in memory before.
        for line in moved:
            key, _, change = line.partition(": ")
            if change == "removed":
                old = original_raw.get(key, {})
                fields.append(f"{key}: users={old.get('.users')} use_fake_user={old.get('.use_fake_user')} is_missing={old.get('.is_missing')}")
        record["reopened_fields"] = fields[:32]
    except Exception as error:
        record["errors"].append({"step": "read", "type": type(error).__name__, "message": str(error)[:512], "trace": traceback.format_exc()[-2048:]})
    print("PUBLIC_FILE_PROBE " + json.dumps(record, sort_keys=True), flush=True)
    return not record["errors"] and record.get("stable", False)


failed = False
paths = [Path(name).resolve(strict=True) for name in options.files]
for path in paths:
    failed = not probe(path, options.label) or failed
# Field reports came from files saved again by the Blender that read them; read those too.
for path in paths:
    resaved = path.with_name(f"resaved-{path.name}")
    try:
        bpy.ops.wm.open_mainfile(filepath=str(path), load_ui=True, use_scripts=False)
        bpy.ops.wm.save_as_mainfile(filepath=str(resaved), check_existing=False)
    except Exception as error:
        print(f"could not save {path.name} again: {type(error).__name__}", flush=True)
        failed = True
        continue
    failed = not probe(resaved, f"{options.label}-resaved") or failed

if failed and not options.record_only:
    raise AssertionError("public file probe found an error or an unstable reading")
print(f"public file probe finished: {options.label}")
