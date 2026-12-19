#!/usr/bin/env python3
"""End-to-end check of the Blender first task on a real Blender, on any desktop OS.

Runs the documented user flow with the built CLI and broker:
setup -> blender detect -> install-addon -> setup --workspace -> broker -> Blender with the
add-on -> blender first-task. Blender runs in background mode; a pump script calls the
add-on's main-thread drain, which is the same contract its timer uses in the UI.
Finally a separate Blender process loads the saved file and checks what was persisted.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PUMP = r'''
import sys
import time
from pathlib import Path

import bpy

stop = Path(sys.argv[sys.argv.index("--") + 1])
addon = sys.modules.get("semwright_blender")
server = getattr(addon, "_server", None) if addon else None
if server is None:
    print("SEMWRIGHT_PUMP_NO_SERVER", flush=True)
    sys.exit(3)
print("SEMWRIGHT_PUMP_READY", flush=True)
deadline = time.monotonic() + 600
while not stop.exists() and time.monotonic() < deadline:
    server.drain()
    time.sleep(0.02)
addon.unregister()
'''

READBACK = r'''
import json
import sys

import bpy

obj = bpy.data.objects.get("SemwrightCube")
material = bpy.data.materials.get("SemwrightMaterial")
color = None
if material is not None:
    color = list(material.diffuse_color)
    if material.use_nodes and material.node_tree:
        bsdf = material.node_tree.nodes.get("Principled BSDF")
        if bsdf is not None:
            color = list(bsdf.inputs["Base Color"].default_value)
print("SEMWRIGHT_READBACK " + json.dumps({
    "object": obj is not None,
    "location": list(obj.location) if obj else None,
    "rotation": list(obj.rotation_euler) if obj else None,
    "scale": list(obj.scale) if obj else None,
    "slots": [s.material.name for s in obj.material_slots if s.material] if obj else [],
    "material": material is not None,
    "color": color,
}), flush=True)
'''


def run(args, **kwargs):
    print("+ " + " ".join(str(a) for a in args), flush=True)
    return subprocess.run([str(a) for a in args], check=False, capture_output=True, text=True,
                          timeout=kwargs.pop("timeout", 120), **kwargs)


def json_of(result, label):
    if result.returncode != 0:
        print(result.stdout)
        print(result.stderr, file=sys.stderr)
        raise SystemExit(f"{label} failed with exit code {result.returncode}")
    return json.loads(result.stdout)


def close(actual, expected, tolerance=1e-4):
    return actual is not None and len(actual) == len(expected) and all(
        abs(a - e) <= tolerance for a, e in zip(actual, expected))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", required=True, type=Path)
    parser.add_argument("--blender", required=True, type=Path)
    parser.add_argument("--evidence", required=True, type=Path)
    options = parser.parse_args()
    suffix = ".exe" if os.name == "nt" else ""
    cli = options.bin_dir / f"semwright{suffix}"
    options.evidence.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="semwright-blender-"))
    workspace = work / "workspace"
    stop = work / "stop"
    pump = work / "pump.py"
    pump.write_text(PUMP)
    readback = work / "readback.py"
    readback.write_text(READBACK)
    evidence = {"os": sys.platform}
    broker = blender = None
    try:
        setup = json_of(run([cli, "--json", "setup"]), "setup")
        detect = json_of(run([cli, "--json", "blender", "detect", "--blender", options.blender]),
                         "blender detect")
        evidence["detect"] = detect
        json_of(run([cli, "--json", "blender", "install-addon", "--blender", options.blender]),
                "install-addon")
        evidence["setup"] = json_of(
            run([cli, "--json", "blender", "setup", "--workspace", workspace]), "blender setup")

        broker_log = open(options.evidence / "broker.log", "w")
        broker = subprocess.Popen([str(a) for a in setup["next"]["broker"]],
                                  stdout=broker_log, stderr=subprocess.STDOUT)
        env = dict(os.environ, SEMWRIGHT_BLENDER_WORKSPACE=str(workspace))
        blender_log = open(options.evidence / "blender.log", "w")
        blender = subprocess.Popen(
            [str(options.blender), "--background", "--addons", "semwright_blender",
             "--python", str(pump), "--", str(stop)],
            stdout=blender_log, stderr=subprocess.STDOUT, env=env)

        deadline = time.monotonic() + 120
        status = None
        result = None
        while time.monotonic() < deadline:
            if blender.poll() is not None or broker.poll() is not None:
                break
            result = run([cli, "--json", "execute", "blender.status"], timeout=30)
            if result.returncode == 0 and json.loads(result.stdout).get("ok"):
                status = json.loads(result.stdout)
                break
            time.sleep(1)
        if status is None:
            blender_log.flush()
            broker_log.flush()
            print(f"blender exit: {blender.poll()}, broker exit: {broker.poll()}")
            if result is not None:
                print("last blender.status:", result.returncode, result.stdout, result.stderr)
            for name in ("blender.log", "broker.log"):
                text = (options.evidence / name).read_text(errors="replace")
                print(f"--- {name} (last 60 lines) ---")
                print("\n".join(text.splitlines()[-60:]))
            raise SystemExit("Blender add-on never became reachable through the broker")
        evidence["status"] = status["data"]

        task = run([cli, "--json", "blender", "first-task", "--workspace", workspace], timeout=300)
        print(task.stdout)
        report = json.loads(task.stdout)
        evidence["first_task"] = report
        if task.returncode != 0 or report.get("ok") is not True:
            raise SystemExit("first-task did not verify")

        saved = Path(report["verification"]["saved_file"]["path"])
        check = run([options.blender, "--background", "--factory-startup", saved,
                     "--python", readback], timeout=180)
        line = next((l for l in check.stdout.splitlines() if l.startswith("SEMWRIGHT_READBACK ")), None)
        if line is None:
            print(check.stdout)
            print(check.stderr, file=sys.stderr)
            raise SystemExit("independent readback produced no result")
        persisted = json.loads(line.split(" ", 1)[1])
        evidence["independent_readback"] = persisted
        problems = [name for name, ok in {
            "object": persisted["object"],
            "location": close(persisted["location"], [0.0, 0.0, 1.0]),
            "rotation": close(persisted["rotation"], [0.0, 0.0, 0.5]),
            "scale": close(persisted["scale"], [1.5, 1.5, 1.5]),
            "slot": "SemwrightMaterial" in persisted["slots"],
            "color": close(persisted["color"], [0.9, 0.35, 0.1, 1.0], 1e-3),
        }.items() if not ok]
        if problems:
            raise SystemExit(f"persisted file differs: {problems}")
        evidence["result"] = "PASS"
        print("Blender first task end to end: PASS", flush=True)
    finally:
        stop.write_text("stop")
        for process in (blender, broker):
            if process is None:
                continue
            try:
                process.wait(timeout=20 if process is blender else 0.1)
            except subprocess.TimeoutExpired:
                process.terminate()
                try:
                    process.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    process.kill()
        (options.evidence / "summary.json").write_text(json.dumps(evidence, indent=2, default=str))


if __name__ == "__main__":
    main()
