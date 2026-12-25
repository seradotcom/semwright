#!/usr/bin/env python3
"""Move the entries in changelog.d/ to the Unreleased section of CHANGELOG.md."""

from __future__ import annotations

import sys
from pathlib import Path

HEADING = "## Unreleased\n\n"


def collect(root: Path) -> list[str]:
    changelog = root / "CHANGELOG.md"
    entries = sorted(p for p in (root / "changelog.d").glob("*.md") if p.name != "README.md")
    text = changelog.read_text(encoding="utf-8")
    if text.count(HEADING) != 1:
        raise ValueError("CHANGELOG.md must have exactly one Unreleased section")
    bodies = [entry.read_text(encoding="utf-8").strip() for entry in entries]
    for entry, body in zip(entries, bodies):
        if not body.startswith("- "):
            raise ValueError(f"{entry.name} must start with a list item")
    if entries:
        block = "".join(body + "\n" for body in bodies)
        changelog.write_text(text.replace(HEADING, HEADING + block), encoding="utf-8", newline="\n")
        for entry in entries:
            entry.unlink()
    return [entry.name for entry in entries]


if __name__ == "__main__":
    try:
        moved = collect(Path(__file__).resolve().parents[2])
    except ValueError as error:
        sys.exit(str(error))
    print("\n".join(moved) or "No entries to move.")
