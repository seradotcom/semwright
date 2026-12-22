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


def changed_files(get, repo: str, number: int) -> list[str]:
    files: list[str] = []
    page = 1
    while batch := get(f"repos/{repo}/pulls/{number}/files?per_page=100&page={page}"):
        files += [item["filename"] for item in batch]
        page += 1
    return files


def path_matches(pattern: str, path: str) -> bool:
    if re.search(r"[?+\[\]!]", pattern):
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

    latest: dict[str, dict] = {}
    path = f"repos/{repo}/actions/runs?head_sha={sha}&event=pull_request"
    for run in pages(get, path, "workflow_runs"):
        if run["head_branch"] != pull["head"]["ref"]:
            continue
        workflow = run["path"].split("@")[0].rsplit("/", 1)[-1]
        if workflow not in latest or run["id"] > latest[workflow]["id"]:
            latest[workflow] = run
    # GitHub runs the workflows of the merge with the base branch, not of the head.
    ref = pull.get("merge_commit_sha") or sha
    required = required_workflows(get, repo, ref, changed_files(get, repo, number))
    for workflow in sorted(required - set(latest)):
        problems.append(f"{workflow} applies to the changed files but has no run on this commit")
    drafts = 0
    for workflow, run in sorted(latest.items()):
        if (run["display_title"] or "").startswith(DRAFT_RUN):
            drafts += 1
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
