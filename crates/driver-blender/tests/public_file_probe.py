"""Read real public .blend files the way an effect plan does, and report what the snapshot saw.

Run with: blender --background --factory-startup --disable-autoexec --python-exit-code 1 \
    --python crates/driver-blender/tests/public_file_probe.py -- \
    --semantic <semantic.py> --label <name> [--record-only] <file.blend>...

Each file is opened, read three times, read again with the details of every mesh (eight at a
time, as a plan asks for them), saved to a copy and read once more after reopening the copy. One
`PUBLIC_FILE_PROBE` JSON line per file records completeness, the gaps the snapshot named, whether
repeated readings agree, and any exception. With `--record-only` the probe never fails, so it can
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


failed = False
for name in options.files:
    path = Path(name).resolve(strict=True)
    record = {"label": options.label, "file": path.name, "readings": [], "errors": []}
    try:
        bpy.ops.wm.open_mainfile(filepath=str(path), load_ui=False)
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
        copy = workspace / f"copy-{path.name}"
        bpy.ops.wm.save_as_mainfile(filepath=str(copy), check_existing=False, copy=True)
        bpy.ops.wm.open_mainfile(filepath=str(copy), load_ui=False)
        reopened = read()
        record["reopened"] = summary(reopened)
        record["reopened_equal"] = reopened["ids"] == readings[0]["ids"]
        # Which datablocks and which digests a save and reopen changed, to tell them apart.
        before = {(entry["root"], entry["name"]): entry for entry in readings[0]["ids"]}
        after = {(entry["root"], entry["name"]): entry for entry in reopened["ids"]}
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
        record["reopened_changes"] = moved[:16]
        changed = [{"root": key[0], "name": key[1]} for key in sorted(set(before) & set(after)) if before[key] != after[key]][:8]
        if changed:
            reopened_details = read(changed)["details"]
            bpy.ops.wm.open_mainfile(filepath=str(path), load_ui=False)
            original_details = read(changed)["details"]
            fields = []
            for old, new in zip(original_details, reopened_details):
                for part in ("properties", "pointers", "collections", "content"):
                    keys = sorted(key for key in set(old[part]) | set(new[part]) if old[part].get(key) != new[part].get(key))
                    fields.extend(f"{old['root']}/{old['name']}.{part}.{key}" for key in keys)
            record["reopened_fields"] = fields[:32]
    except Exception as error:
        record["errors"].append({"step": "read", "type": type(error).__name__, "message": str(error)[:512], "trace": traceback.format_exc()[-2048:]})
    print("PUBLIC_FILE_PROBE " + json.dumps(record, sort_keys=True), flush=True)
    if record["errors"] or not record.get("stable", False):
        failed = True

if failed and not options.record_only:
    raise AssertionError("public file probe found an error or an unstable reading")
print(f"public file probe finished: {options.label}")
