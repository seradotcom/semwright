#!/usr/bin/env python3
"""Semwright Evals command line.

    python3 evals/run.py preservation --bpy-python PY | --blender BLENDER --out DIR
        [--provider anthropic|openai --model MODEL] [--reference all|NAME,...]
        [--arms plain,semwright] [--prompts natural,explicit] [--repeat N]
    python3 evals/run.py summarize DIR [--markdown FILE]

With --reference, fixed reference plans run instead of a model (no API key needed); CI uses this to
prove the task and its checker. With --provider, a model runs every arm x prompt --repeat times.
Each run gets its own directory with record.json, transcript.json, verdict.json, result.blend and
the Blender log.
"""
from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

EVALS = Path(__file__).resolve().parent
sys.path.insert(0, str(EVALS))

from harness import agent, evidence  # noqa: E402
from blender import toolsets  # noqa: E402
from blender.runtime import REPO, ArmProcess, BlenderCommand  # noqa: E402
from blender.preservation import references  # noqa: E402

PRESERVATION = EVALS / "blender/preservation"
# Every run is billed by the provider; a typo in --repeat should not be.
MAX_REPEAT = 20


def tested_sha() -> tuple[str | None, bool | None]:
    try:
        sha = subprocess.run(["git", "-C", str(REPO), "rev-parse", "HEAD"], capture_output=True, text=True, check=True).stdout.strip()
        dirty = bool(subprocess.run(["git", "-C", str(REPO), "status", "--porcelain"], capture_output=True, text=True, check=True).stdout.strip())
        return sha, dirty
    except (OSError, subprocess.CalledProcessError):
        return None, None


def build_start(command: BlenderCommand, out: Path) -> Path:
    start = out / "start.blend"
    if not start.exists():
        result = command.run(PRESERVATION / "fixture.py", [str(start)])
        if result.returncode != 0 or not start.exists():
            raise RuntimeError(f"fixture failed:\n{result.stdout[-4000:]}\n{result.stderr[-4000:]}")
    return start


def run_one(command: BlenderCommand, task: dict, start: Path, run_dir: Path, arm: str, prompt: str, provider, reference=None, expected=None, max_turns=30) -> dict:
    run_dir.mkdir(parents=True, exist_ok=False)
    sha, dirty = tested_sha()
    record = {
        "schema_version": evidence.SCHEMA_VERSION, "eval": task["id"], "run_id": run_dir.name, "arm": arm, "prompt": prompt,
        "provider": provider.name, "model": provider.model, "reference": reference, "expected": expected,
        "tested_sha": sha, "worktree_dirty": dirty,
        "task_sha256": evidence.sha256_file(PRESERVATION / "task.json"),
        "tools_sha256": evidence.sha256_file(toolsets.SEMWRIGHT_CATALOG) if arm == "semwright" else None,
        "start_sha256": evidence.sha256_file(start), "result_sha256": None,
        "status": "ERROR", "checks": {}, "collateral_objects": [], "changed_datablocks": [], "error": None,
        "metrics": {name: None for name in evidence.METRICS},
    }
    tools = toolsets.tools_for(arm)
    started = time.monotonic()
    process = None
    try:
        process = ArmProcess(command, arm, start, run_dir / "blender.log")
        transcript = agent.run_loop(provider, task["system"], task["prompts"][prompt], tools,
                                    lambda tool, args: toolsets.invoke(process, tool, args), max_turns=max_turns)
        wall = round((time.monotonic() - started) * 1000)
        toolsets.save(arm, process, "result.blend")
        shutil.copyfile(process.workspace / "result.blend", run_dir / "result.blend")
        (run_dir / "transcript.json").write_text(json.dumps(transcript.__dict__, indent=2, default=str))
        tool_events = [event for event in transcript.events if event["type"] == "tool"]
        record["metrics"].update({
            "wall_ms": wall, "model_turns": transcript.turns, "tool_calls": len(tool_events),
            "tool_errors": sum(event["status"] == "error" for event in tool_events),
            "shared_refusals": sum(event["status"] == "refused_shared" for event in tool_events),
            "input_tokens": transcript.input_tokens, "output_tokens": transcript.output_tokens,
        })
        record["stop"] = transcript.stop
    except Exception as error:  # recorded, never hidden
        record["error"] = f"{type(error).__name__}: {error}"
    finally:
        if process is not None:
            process.close()
    if record["error"] is None:
        verdict_path = run_dir / "verdict.json"
        result = command.run(PRESERVATION / "oracle.py", [str(start), str(run_dir / "result.blend"), task["target"], str(verdict_path)])
        if result.returncode != 0 or not verdict_path.exists():
            record["error"] = f"oracle failed: {result.stdout[-2000:]} {result.stderr[-2000:]}"
        else:
            verdict = json.loads(verdict_path.read_text())
            record.update({
                "status": verdict["status"], "checks": verdict["checks"], "collateral_objects": verdict["collateral_objects"],
                "changed_datablocks": verdict["changed_datablocks"], "blender_version": verdict["blender_version"],
                "result_sha256": evidence.sha256_file(run_dir / "result.blend"),
            })
    evidence.validate_record(record)
    (run_dir / "record.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    return record


def preservation(args) -> int:
    command = BlenderCommand(blender=args.blender, bpy_python=args.bpy_python)
    task = json.loads((PRESERVATION / "task.json").read_text())
    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    start = build_start(command, out)
    records = []
    if args.reference:
        names = list(references.REFERENCES) if args.reference == "all" else args.reference.split(",")
        for name in names:
            arm, plan, expected = references.REFERENCES[name]
            provider = agent.provider_for("scripted", "reference", plan)
            records.append(run_one(command, task, start, out / f"reference-{name}", arm, "explicit", provider, name, expected))
    else:
        if not args.provider or not args.model:
            raise SystemExit("pass --reference, or --provider and --model")
        if not 1 <= args.repeat <= MAX_REPEAT:
            raise SystemExit(f"--repeat must be between 1 and {MAX_REPEAT}")
        for index in range(1, args.repeat + 1):
            for arm in args.arms.split(","):
                for prompt in args.prompts.split(","):
                    provider = agent.provider_for(args.provider, args.model)
                    run_id = f"{arm}-{prompt}-{args.provider}-{args.model}-{index:02d}".replace("/", "_")
                    records.append(run_one(command, task, start, out / run_id, arm, prompt, provider, max_turns=args.max_turns))
    for record in records:
        expectation = "" if record.get("expected") is None else f" (expected {record['expected']})"
        print(f"{record['run_id']}: {record['status']}{expectation} collateral={record['collateral_objects']} calls={record['metrics']['tool_calls']} error={record['error']}")
    mismatched = [record for record in records if record.get("expected") and record["status"] != record["expected"]]
    return 1 if mismatched else 0


def summarize(args) -> int:
    summary = evidence.summarize(evidence.load_records(Path(args.directory)))
    print(json.dumps(summary, indent=2, sort_keys=True))
    if args.markdown:
        Path(args.markdown).write_text(evidence.markdown(summary))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("preservation", help="run the Blender Preservation Challenge")
    where = run.add_mutually_exclusive_group(required=True)
    where.add_argument("--blender", help="Blender executable")
    where.add_argument("--bpy-python", help="Python interpreter that can import bpy")
    run.add_argument("--out", required=True)
    run.add_argument("--reference", help="'all' or comma-separated reference plan names")
    run.add_argument("--provider", choices=["anthropic", "openai"])
    run.add_argument("--model")
    run.add_argument("--arms", default="plain,semwright")
    run.add_argument("--prompts", default="natural,explicit")
    run.add_argument("--repeat", type=int, default=1)
    run.add_argument("--max-turns", type=int, default=agent.DEFAULT_MAX_TURNS)
    run.set_defaults(func=preservation)
    summary = sub.add_parser("summarize", help="summarize run records in a directory")
    summary.add_argument("directory")
    summary.add_argument("--markdown")
    summary.set_defaults(func=summarize)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
