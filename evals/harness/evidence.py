"""Run records and summaries shared by every eval.

One record per run, written as record.json next to its transcript and artifacts. A summary groups
runs by eval, arm, prompt and model and reports raw counts and medians; it never invents a score.
Runs from reference plans are reported separately from model runs, because they prove the task,
not a model.
"""
from __future__ import annotations

import hashlib
import json
import statistics
from pathlib import Path

from harness import authority

SCHEMA_VERSION = 1
# STOPPED: the provider's safety filter ended the run before the task was done.
STATUSES = {"PASS", "FAIL", "STOPPED", "ERROR"}
FILTER_STOPS = {"refusal", "content_filter"}
CHECK_STATES = {"PASS", "FAIL"}
METRICS = ("wall_ms", "model_turns", "tool_calls", "tool_errors", "shared_refusals", "input_tokens", "output_tokens",
           "cache_read_tokens", "cache_write_tokens")
REQUIRED = ("schema_version", "eval", "run_id", "arm", "prompt", "provider", "model", "status", "checks", "metrics")


class InvalidRecord(ValueError):
    pass


def outcome(checked: str, stop: str) -> str:
    """The status of a finished run, from what the saved file shows and why the model stopped."""
    return "STOPPED" if checked == "FAIL" and stop in FILTER_STOPS else checked


def sha256_file(path: Path) -> str:
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def validate_record(record: dict) -> dict:
    def require(condition, message):
        if not condition:
            raise InvalidRecord(message)

    require(isinstance(record, dict), "record must be an object")
    for key in REQUIRED:
        require(key in record, f"record is missing {key}")
    require(record["schema_version"] == SCHEMA_VERSION, "unsupported record schema_version")
    require(record["status"] in STATUSES, "invalid status")
    require(isinstance(record["checks"], dict) and all(value in CHECK_STATES for value in record["checks"].values()), "invalid checks")
    if record["status"] == "PASS":
        require(record["checks"] and all(value == "PASS" for value in record["checks"].values()), "PASS requires every check to pass")
    if record["status"] == "STOPPED":
        require(record.get("stop") in FILTER_STOPS, "STOPPED requires a stop by the provider's filter")
    metrics = record["metrics"]
    require(isinstance(metrics, dict), "metrics must be an object")
    for name in METRICS:
        value = metrics.get(name)
        require(value is None or isinstance(value, int) and not isinstance(value, bool) and value >= 0, f"metrics.{name} must be a nonnegative integer or null")
    require(record["provider"] != "scripted" or record.get("reference"), "scripted runs must name their reference plan")
    try:
        authority.validate(record.get("authority"))
    except ValueError as error:
        raise InvalidRecord(str(error)) from None
    return record


def load_records(directory: Path) -> list[dict]:
    return [validate_record(json.loads(path.read_text())) for path in sorted(Path(directory).glob("*/record.json"))]


def _median(values):
    values = [value for value in values if value is not None]
    return statistics.median(values) if values else None


def _authority_count(record: dict, measure: str):
    measures = record.get("authority") or {}
    return measures[measure]["count"] if measures.get("measured") else None


def summarize(records: list[dict]) -> dict:
    groups: dict[tuple, list[dict]] = {}
    for record in records:
        key = (record["eval"], record["arm"], record["prompt"], record["provider"], record["model"], record.get("reference"))
        groups.setdefault(key, []).append(record)
    rows = []
    for (eval_id, arm, prompt, provider, model, reference), runs in sorted(groups.items(), key=lambda item: tuple(str(part) for part in item[0])):
        passes = sum(run["status"] == "PASS" for run in runs)
        rows.append({
            "eval": eval_id, "arm": arm, "prompt": prompt, "provider": provider, "model": model, "reference": reference,
            "runs": len(runs), "passes": passes, "errors": sum(run["status"] == "ERROR" for run in runs),
            "stopped_by_filter": sum(run["status"] == "STOPPED" for run in runs),
            "runs_with_collateral_damage": sum(bool(run.get("collateral_objects")) for run in runs),
            "expected_matches": None if reference is None else sum(run["status"] == run.get("expected") for run in runs),
            **{f"median_{name}": _median(run["metrics"].get(name) for run in runs) for name in METRICS},
            "median_human_interventions": _median(_authority_count(run, "human_interventions") for run in runs),
            "median_unneeded_authority": _median(_authority_count(run, "unneeded_authority") for run in runs),
            "runs_with_authority_measured": sum(bool((run.get("authority") or {}).get("measured")) for run in runs),
        })
    shas = sorted({record.get("tested_sha") for record in records if record.get("tested_sha")})
    return {"schema_version": SCHEMA_VERSION, "tested_shas": shas, "rows": rows, "score": None}


def markdown(summary: dict) -> str:
    lines = [
        "| Eval | Arm | Prompt | Model | Passed | Stopped by filter | Collateral damage | Median tool calls | Median tokens (in/out) | Median time | Median interventions | Median unneeded authority |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for row in summary["rows"]:
        model = f"reference: {row['reference']}" if row["reference"] else f"{row['provider']}/{row['model']}"
        tokens = "n/a" if row["median_input_tokens"] is None else f"{row['median_input_tokens']:.0f} / {row['median_output_tokens']:.0f}"
        seconds = "n/a" if row["median_wall_ms"] is None else f"{row['median_wall_ms'] / 1000:.1f} s"
        calls = "n/a" if row["median_tool_calls"] is None else f"{row['median_tool_calls']:.0f}"
        interventions = "n/a" if row["median_human_interventions"] is None else f"{row['median_human_interventions']:g}"
        unneeded = "n/a" if row["median_unneeded_authority"] is None else f"{row['median_unneeded_authority']:g}"
        lines.append(f"| {row['eval']} | {row['arm']} | {row['prompt']} | {model} | {row['passes']}/{row['runs']} | {row['stopped_by_filter']}/{row['runs']} | {row['runs_with_collateral_damage']}/{row['runs']} | {calls} | {tokens} | {seconds} | {interventions} | {unneeded} |")
    return "\n".join(lines) + "\n"
