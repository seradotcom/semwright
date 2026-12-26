#!/usr/bin/env python3
"""Say whether the full set of checks passed on the exact head of a pull request.

The workflows that must have run come from the files the pull request changes and
the path filters of the workflows themselves, not from the results that exist.

Exit status: 0 ready to merge, 1 not ready, 2 checks still running.
Needs an authenticated GitHub CLI and PyYAML.
"""

from __future__ import annotations

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import re
import subprocess
import sys

import yaml

# Workflows add this to the name of a run started by a draft, which skips the heavy jobs.
DRAFT_RUN = "[draft] "
PASSED = {"success", "neutral", "skipped"}
BASE_CHANGES = {"base_ref_changed", "automatic_base_change_succeeded"}


def fetch(path: str):
    result = subprocess.run(["gh", "api", path], check=True, capture_output=True, encoding="utf-8")
    return json.loads(result.stdout)


def pages(get, path: str, key: str) -> list[dict]:
    items: list[dict] = []
    page = 1
    while True:
        data = get(f"{path}{'&' if '?' in path else '?'}per_page=100&page={page}")
        items += data[key]
        if not data[key] or len(items) >= data["total_count"]:
            return items
        page += 1


def listed(get, path: str) -> list[dict]:
    items: list[dict] = []
    page = 1
    while batch := get(f"{path}?per_page=100&page={page}"):
        items += batch
        page += 1
    return items


def base_changed_at(get, repo: str, number: int) -> str:
    """When the base branch last changed, or an empty string. The times sort as text."""
    events = listed(get, f"repos/{repo}/issues/{number}/events")
    return max((e["created_at"] for e in events if e["event"] in BASE_CHANGES), default="")


def path_matches(pattern: str, path: str) -> bool:
    if re.search(r"[?+\[\]!]|\*\*/", pattern):
        raise ValueError(f"unsupported path filter: {pattern}")
    parts = re.split(r"(\*\*|\*)", pattern)
    regex = "".join({"**": ".*", "*": "[^/]*"}.get(part, re.escape(part)) for part in parts)
    return re.fullmatch(regex, path) is not None


def applies(source: str, files: list[str]) -> bool:
    """Whether a workflow must run for a pull request that changes these files."""
    triggers = yaml.safe_load(source)[True]  # YAML 1.1 reads the key "on" as a boolean.
    if "pull_request" not in triggers:
        return False
    trigger = triggers["pull_request"] or {}
    if unknown := set(trigger) - {"types", "paths"}:
        raise ValueError(f"unsupported pull_request filter: {', '.join(sorted(unknown))}")
    paths = trigger.get("paths")
    return paths is None or any(path_matches(p, f) for p in paths for f in files)


def required_workflows(get, repo: str, ref: str, files: list[str]) -> set[str]:
    names = [item["name"] for item in get(f"repos/{repo}/contents/.github/workflows?ref={ref}")]

    def needed(name: str) -> bool:
        item = get(f"repos/{repo}/contents/.github/workflows/{name}?ref={ref}")
        return applies(base64.b64decode(item["content"]).decode("utf-8"), files)

    with ThreadPoolExecutor(8) as pool:
        return {name for name, run in zip(names, pool.map(needed, names)) if run}


def evaluate(get, repo: str, number: int) -> tuple[str, list[str], list[str]]:
    """Return the head SHA, the problems and the checks still running."""
    pull = get(f"repos/{repo}/pulls/{number}")
    sha = pull["head"]["sha"]
    problems: list[str] = []
    running: list[str] = []
    if pull["state"] != "open":
        problems.append(f"the pull request is {pull['state']}")
    if pull["draft"]:
        problems.append("it is a draft")
    if pull.get("mergeable") is False:
        problems.append("it conflicts with its base branch")

    main = pull["base"]["repo"]["default_branch"]
    if pull["base"]["ref"] != main:
        problems.append(f"its base is {pull['base']['ref']}, not {main}")

    def is_draft(run: dict) -> bool:
        return (run["display_title"] or "").startswith(DRAFT_RUN)

    # A push and the "ready" event can arrive in either order, so on one commit a full run
    # counts before a draft run, whichever started last.
    latest: dict[str, dict] = {}
    path = f"repos/{repo}/actions/runs?head_sha={sha}&event=pull_request"
    for run in pages(get, path, "workflow_runs"):
        if run["head_branch"] != pull["head"]["ref"]:
            continue
        workflow = run["path"].split("@")[0].rsplit("/", 1)[-1]
        rank = (not is_draft(run), run["id"])
        if workflow not in latest or rank > (not is_draft(latest[workflow]), latest[workflow]["id"]):
            latest[workflow] = run
    # GitHub runs the workflows of the merge with the base branch, not of the head.
    ref = pull.get("merge_commit_sha") or sha
    files = [item["filename"] for item in listed(get, f"repos/{repo}/pulls/{number}/files")]
    required = required_workflows(get, repo, ref, files)
    for workflow in sorted(required - set(latest)):
        problems.append(f"{workflow} applies to the changed files but has no run on this commit")
    # Changing the base starts no run, and the earlier results are for another merge.
    base_changed = base_changed_at(get, repo, number)
    drafts = 0
    for workflow, run in sorted(latest.items()):
        if is_draft(run):
            drafts += 1
        elif run["created_at"] <= base_changed:
            problems.append(f"{workflow}: its latest run is from before the base branch changed")
        elif run["status"] != "completed":
            running.append(workflow)
        elif run["conclusion"] != "success":
            problems.append(f"{workflow}: {run['conclusion']} {run['html_url']}")
    if drafts:
        problems.append(f"{drafts} workflows last ran from the draft")

    # Checks reported by anything other than GitHub Actions.
    for check in pages(get, f"repos/{repo}/commits/{sha}/check-runs", "check_runs"):
        if check["app"]["slug"] == "github-actions":
            continue
        if check["status"] != "completed":
            running.append(check["name"])
        elif check["conclusion"] not in PASSED:
            problems.append(f"{check['name']}: {check['conclusion']}")
    for status in pages(get, f"repos/{repo}/commits/{sha}/status", "statuses"):
        if status["state"] == "pending":
            running.append(status["context"])
        elif status["state"] != "success":
            problems.append(f"{status['context']}: {status['state']}")
    return sha, problems, running


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("number", type=int, help="pull request number")
    parser.add_argument("--repo", default="seradotcom/semwright")
    args = parser.parse_args()
    sha, problems, running = evaluate(fetch, args.repo, args.number)
    if problems:
        print(f"NOT READY #{args.number} {sha}")
    elif running:
        print(f"RUNNING #{args.number} {sha}")
    else:
        print(f"READY #{args.number} {sha}")
        print(f"gh pr merge {args.number} --merge --match-head-commit {sha}")
    for problem in problems:
        print(f"  {problem}")
    for name in sorted(running):
        print(f"  still running: {name}")
    return 1 if problems else 2 if running else 0


if __name__ == "__main__":
    sys.exit(main())
