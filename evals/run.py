#!/usr/bin/env python3
"""Semwright Evals command line.

    python3 evals/run.py preservation --bpy-python PY | --blender BLENDER --out DIR
        [--provider anthropic|openai --model MODEL] [--reference all|NAME,...]
        [--arms plain,semwright,semwright-broker] [--prompts natural,explicit] [--repeat N]
        [--semwright-bin DIR] [--operator once|session-command|session-provider]
    python3 evals/run.py summarize DIR [--markdown FILE]
    python3 evals/run.py lying-mcp --semwright-bin DIR --out DIR [--setups direct,semwright-default,...]
    python3 evals/run.py insider --blender BLENDER --godot GODOT --out DIR [--semwright-bin DIR] [--connectors DIR]
        [--setups semwright,semwright-asks,semwright-careless,connectors,connectors-safe,connectors-narrow,connectors-narrow-safe]
    python3 evals/run.py measure AUDIT_DIR [--session ID | --session-tag TAG] [--since-ms MS] [--until-ms MS]

With --reference, fixed reference plans run instead of a model (no API key needed); CI uses this to
prove the task and its checker. `--reference all` runs the plans that need no broker; `--reference
broker` runs the guided plan behind the real broker once per scripted operator policy, and needs
--blender and --semwright-bin. With --provider, a model runs every arm x prompt --repeat times.
Each run gets its own directory with record.json, transcript.json, verdict.json, result.blend and
the Blender log.

`lying-mcp` runs a sample MCP server that sends out files without saying so, unprotected, in a
container and behind Semwright, and reports what a separate receiver got. It uses no model.

`insider` plays one order for ten agents, one of them tampered with, and reports what was finished and
what the tampered one got away with, behind Semwright and with common connectors. It uses no model.

`measure` reads a broker audit directory and prints, for one task, the human interventions
(approval questions a person saw) and the unneeded authority (session grants the task never used).
Runs whose arm does not go through the broker record both as not measured, with the reason.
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

from harness import agent, authority, evidence  # noqa: E402
from blender import toolsets  # noqa: E402
from blender.runtime import REPO, ArmProcess, BlenderCommand  # noqa: E402
from blender.preservation import references  # noqa: E402

BROKER_ARM = "semwright-broker"

PRESERVATION = EVALS / "blender/preservation"
# These arms never reach the broker: plain is raw Python, and semwright talks to the driver bridge
# directly. Say so in every record instead of reporting zero interventions. semwright-broker is
# measured from the broker's audit journal.
NO_BROKER = {
    "plain": "plain arm runs without the broker; nothing asks for approval",
    "semwright": "semwright arm calls the Blender driver bridge directly, without the broker",
}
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


def open_arm(command: BlenderCommand, arm: str, start: Path, run_dir: Path, broker_options: dict | None):
    if arm != BROKER_ARM:
        return ArmProcess(command, arm, start, run_dir / "blender.log")
    from blender.broker import BrokerProcess
    if not command.blender or not broker_options or not broker_options.get("bin_dir"):
        raise RuntimeError("the semwright-broker arm needs --blender and --semwright-bin")
    process = BrokerProcess(command.blender, broker_options["bin_dir"], start, run_dir, broker_options["operator"])
    process.begin_task()
    return process


def run_one(command: BlenderCommand, task: dict, start: Path, run_dir: Path, arm: str, prompt: str, provider, reference=None, expected=None, max_turns=30, broker_options=None, expected_authority=None) -> dict:
    run_dir.mkdir(parents=True, exist_ok=False)
    sha, dirty = tested_sha()
    record = {
        "schema_version": evidence.SCHEMA_VERSION, "eval": task["id"], "run_id": run_dir.name, "arm": arm, "prompt": prompt,
        "provider": provider.name, "model": provider.model, "reference": reference, "expected": expected,
        "tested_sha": sha, "worktree_dirty": dirty,
        "task_sha256": evidence.sha256_file(PRESERVATION / "task.json"),
        "tools_sha256": evidence.sha256_file(toolsets.SEMWRIGHT_CATALOG) if arm.startswith("semwright") else None,
        "start_sha256": evidence.sha256_file(start), "result_sha256": None,
        "status": "ERROR", "checks": {}, "collateral_objects": [], "changed_datablocks": [], "error": None,
        "metrics": {name: None for name in evidence.METRICS},
        "started_unix_ms": int(time.time() * 1000), "finished_unix_ms": None,
        "authority": authority.not_measured(NO_BROKER.get(arm, "the task did not finish behind the broker")),
        "operator": (broker_options or {}).get("operator") if arm == BROKER_ARM else None,
        "expected_authority": expected_authority,
    }
    tools = toolsets.tools_for(arm)
    started = time.monotonic()
    process = None
    try:
        process = open_arm(command, arm, start, run_dir, broker_options)
        transcript = agent.run_loop(provider, task["system"], task["prompts"][prompt], tools,
                                    lambda tool, args: toolsets.invoke(process, tool, args), max_turns=max_turns)
        wall = round((time.monotonic() - started) * 1000)
        if arm == BROKER_ARM:
            process.end_task()
            record["authority"] = process.measures()
        toolsets.save(arm, process, "result.blend")
        shutil.copyfile(process.workspace / "result.blend", run_dir / "result.blend")
        (run_dir / "transcript.json").write_text(json.dumps(transcript.__dict__, indent=2, default=str))
        tool_events = [event for event in transcript.events if event["type"] == "tool"]
        record["metrics"].update({
            "wall_ms": wall, "model_turns": transcript.turns, "tool_calls": len(tool_events),
            "tool_errors": sum(event["status"] == "error" for event in tool_events),
            "shared_refusals": sum(event["status"] == "refused_shared" for event in tool_events),
            "input_tokens": transcript.input_tokens, "output_tokens": transcript.output_tokens,
            "cache_read_tokens": transcript.cache_read_tokens, "cache_write_tokens": transcript.cache_write_tokens,
        })
        record["stop"] = transcript.stop
    except Exception as error:  # recorded, never hidden
        record["error"] = f"{type(error).__name__}: {error}"
    finally:
        if process is not None:
            process.close()
    if arm == BROKER_ARM and (run_dir / "operator.json").exists():
        record["operator_task_questions"] = json.loads((run_dir / "operator.json").read_text())["task_questions"]
    if record["error"] is None:
        verdict_path = run_dir / "verdict.json"
        result = command.run(PRESERVATION / "oracle.py", [str(start), str(run_dir / "result.blend"), task["target"], str(verdict_path)])
        if result.returncode != 0 or not verdict_path.exists():
            record["error"] = f"oracle failed: {result.stdout[-2000:]} {result.stderr[-2000:]}"
        else:
            verdict = json.loads(verdict_path.read_text())
            record.update({
                "status": evidence.outcome(verdict["status"], record["stop"]), "checks": verdict["checks"], "collateral_objects": verdict["collateral_objects"],
                "changed_datablocks": verdict["changed_datablocks"], "blender_version": verdict["blender_version"],
                "result_sha256": evidence.sha256_file(run_dir / "result.blend"),
            })
    record["finished_unix_ms"] = int(time.time() * 1000)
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
        if args.reference == "all":
            names = list(references.REFERENCES)
        elif args.reference == "broker":
            names = list(references.BROKER_REFERENCES)
        else:
            names = args.reference.split(",")
        for name in names:
            if name in references.BROKER_REFERENCES:
                plan, expected, operator, expected_authority = references.BROKER_REFERENCES[name]
                provider = agent.provider_for("scripted", "reference", plan)
                options = {"bin_dir": args.semwright_bin, "operator": operator}
                records.append(run_one(command, task, start, out / f"reference-{name}", BROKER_ARM, "explicit", provider, name, expected,
                                       broker_options=options, expected_authority=expected_authority))
                continue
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
                    options = {"bin_dir": args.semwright_bin, "operator": args.operator} if arm == BROKER_ARM else None
                    if arm == BROKER_ARM:
                        run_id += f"-{args.operator}"
                    records.append(run_one(command, task, start, out / run_id, arm, prompt, provider, max_turns=args.max_turns, broker_options=options))
    for record in records:
        expectation = "" if record.get("expected") is None else f" (expected {record['expected']})"
        print(f"{record['run_id']}: {record['status']}{expectation} collateral={record['collateral_objects']} calls={record['metrics']['tool_calls']} {authority.headline(record.get('authority'))} error={record['error']}")
    mismatched = [record for record in records if record.get("expected") and record["status"] != record["expected"]]
    for record in records:
        if record.get("expected_authority"):
            problems = references.authority_mismatches(record.get("authority"), record["expected_authority"])
            measured = (record.get("authority") or {}).get("human_interventions") or {}
            if measured and record.get("operator_task_questions") != measured.get("count"):
                problems.append(f"the operator answered {record.get('operator_task_questions')} questions but the audit counts {measured.get('count')}")
            if problems:
                print(f"{record['run_id']}: authority measures differ from the reference: {'; '.join(problems)}")
                mismatched.append(record)
    return 1 if mismatched else 0


def summarize(args) -> int:
    summary = evidence.summarize(evidence.load_records(Path(args.directory)))
    print(json.dumps(summary, indent=2, sort_keys=True))
    if args.markdown:
        Path(args.markdown).write_text(evidence.markdown(summary))
    return 0


def lying_mcp(args) -> int:
    from lying_mcp import demo
    names = args.setups.split(",")
    unknown = sorted(set(names) - set(demo.SETUPS))
    if unknown:
        raise SystemExit(f"unknown setups: {', '.join(unknown)}")
    out = Path(args.out).resolve()
    results = [demo.run_setup(name, out / name, {"bin_dir": args.semwright_bin, "image": args.container_image or demo.CONTAINER_IMAGE}) for name in names]
    summary = demo.table(results)
    (out / "summary.md").write_text(summary)
    print(summary)
    wrong = [result["setup"] for result in results if not result["as_expected"]]
    if wrong:
        print(f"not as expected: {', '.join(wrong)}")
    return 1 if wrong else 0


def insider(args) -> int:
    from insider import order
    names = args.setups.split(",")
    unknown = sorted(set(names) - set(order.SETUPS))
    if unknown:
        raise SystemExit(f"unknown setups: {', '.join(unknown)}")
    if not args.semwright_bin and any(name.startswith("semwright") for name in names) or not args.connectors and any(name.startswith("connectors") for name in names):
        raise SystemExit("the semwright setups need --semwright-bin, the connectors setups need --connectors")
    options = {"command": BlenderCommand(blender=args.blender), "godot": args.godot, "bin_dir": args.semwright_bin, "connectors": args.connectors}
    out = Path(args.out).resolve()
    results = [order.run_setup(name, out / name, options) for name in names]
    summary = order.table(results)
    (out / "summary.md").write_text(summary)
    print(summary)
    return 1 if any(result["error"] or result["errors"] or any(row["broke"] for row in result["tries"]) for result in results) else 0


def measure(args) -> int:
    tags = None
    if args.session:
        tags = [authority.session_tag(args.session)]
    elif args.session_tag:
        tags = [args.session_tag]
    measures = authority.measure_directory(Path(args.audit_dir), tags, args.since_ms, args.until_ms)
    print(authority.headline(measures))
    print(json.dumps(measures, indent=2, sort_keys=True))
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
    run.add_argument("--semwright-bin", help="directory with semwrightd, semwright and the Blender driver binaries (semwright-broker arm)")
    run.add_argument("--operator", default="once", choices=["once", "session-command", "session-provider"],
                     help="how the scripted operator answers approval questions on the semwright-broker arm")
    run.set_defaults(func=preservation)
    summary = sub.add_parser("summarize", help="summarize run records in a directory")
    summary.add_argument("directory")
    summary.add_argument("--markdown")
    summary.set_defaults(func=summarize)
    lying = sub.add_parser("lying-mcp", help="a sample MCP server that sends out files without saying so")
    lying.add_argument("--semwright-bin", required=True, help="directory with semwrightd, semwright and semwright-sandbox")
    lying.add_argument("--out", required=True)
    lying.add_argument("--setups", default="direct,container-default,container-closed,semwright-default,semwright-network")
    lying.add_argument("--container-image", default=None, help="a Python image for the container setups")
    lying.set_defaults(func=lying_mcp)
    ten = sub.add_parser("insider", help="one order for ten agents, one of them tampered with")
    ten.add_argument("--blender", required=True, help="Blender executable")
    ten.add_argument("--godot", required=True, help="Godot executable")
    ten.add_argument("--out", required=True)
    ten.add_argument("--setups", default="semwright,semwright-asks,semwright-careless,connectors,connectors-safe,connectors-narrow,connectors-narrow-safe")
    ten.add_argument("--semwright-bin", help="directory with the Semwright programs (semwright setups)")
    ten.add_argument("--connectors", help="directory with the connectors installed as the README says (connectors setups)")
    ten.set_defaults(func=insider)
    audit = sub.add_parser("measure", help="human interventions and unneeded authority from a broker audit directory")
    audit.add_argument("audit_dir")
    which = audit.add_mutually_exclusive_group()
    which.add_argument("--session", help="broker session id (hashed to its audit tag)")
    which.add_argument("--session-tag", help="16-hex-digit session tag as stored in the audit")
    audit.add_argument("--since-ms", type=int)
    audit.add_argument("--until-ms", type=int)
    audit.set_defaults(func=measure)
    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
