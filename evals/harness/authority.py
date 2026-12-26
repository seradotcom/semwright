"""Human interventions and unneeded authority for one task, read from the broker audit journal.

The broker writes one `start` record when a request begins and one `finish` (or `abandoned`)
record when it ends, to `audit.jsonl` and its rotations `audit.jsonl.1` .. `audit.jsonl.N`. The
finishing record carries what the person saw and answered:

    "approval": {"shown": ["window"], "answer": "approved_for_session"}
    "decision": "allow_under_grant", "grant": "<grant id>"

Two numbers come out of that, per task:

* human_interventions: requests where an approval question reached a person, that is, a
  finishing record whose `approval.shown` is not empty. Requests that needed approval but could
  show nothing (`answer == "not_shown"`) are counted apart, because nobody was interrupted.
* unneeded_authority: session grants issued during the task (`approved_for_session` with a
  grant id) that no later request in the task used (`decision == "allow_under_grant"` with the
  same id). Authority the person handed over but the work never needed.

Project rules with a last-use time will join the second number when the broker records them; until
then `rules` is reported as not measured rather than as zero.

A task is selected by broker session tag (the 16-hex-digit SHA-256 prefix the journal stores), by a
unix_ms window, by a range of journal sequence numbers, by the request ids the task sent, or any mix
of these. Only metadata is read;
the journal never holds arguments or results.
"""
from __future__ import annotations

import hashlib
import json
import re
from collections import Counter
from pathlib import Path

FINISHING_PHASES = {"finish", "abandoned"}
ANSWERS = (
    "approved_once", "approved_for_session", "approved_for_task", "approved_and_remembered",
    "approved_for_application", "approved_look_only",
    "declined", "expired", "cancelled", "failed", "not_shown",
)
SESSION_ANSWER = "approved_for_session"
UNDER_GRANT = "allow_under_grant"
MEASURES_VERSION = 1


class AuditFormatError(ValueError):
    pass


def session_tag(session: str) -> str:
    """The tag the broker stores for a session (see `tag` in crates/core/src/audit.rs)."""
    return hashlib.sha256(session.encode()).hexdigest()[:16]


def journal_files(directory: Path) -> list[Path]:
    """Oldest first: audit.jsonl.N .. audit.jsonl.1, then audit.jsonl."""
    directory = Path(directory)
    rotated = []
    for path in directory.glob("audit.jsonl.*"):
        suffix = path.name.rsplit(".", 1)[1]
        if suffix.isdigit():
            rotated.append((int(suffix), path))
    files = [path for _, path in sorted(rotated, reverse=True)]
    current = directory / "audit.jsonl"
    if current.exists():
        files.append(current)
    return files


def load_journal(directory: Path) -> list[dict]:
    """Every record in the journal and its rotations, ordered and de-duplicated by sequence."""
    by_sequence: dict[int, dict] = {}
    for path in journal_files(directory):
        for number, line in enumerate(path.read_text().splitlines(), 1):
            if not line.strip():
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError as error:
                raise AuditFormatError(f"{path.name}:{number}: not JSON ({error.msg})") from None
            if not isinstance(record, dict) or not isinstance(record.get("sequence"), int):
                raise AuditFormatError(f"{path.name}:{number}: not an audit record")
            by_sequence[record["sequence"]] = record
    return [by_sequence[key] for key in sorted(by_sequence)]


def select(records: list[dict], session_tags=None, since_ms=None, until_ms=None, since_sequence=None, until_sequence=None, request_ids=None) -> list[dict]:
    tags = None if session_tags is None else set(session_tags)
    for tag in tags or ():
        if not re.fullmatch(r"[0-9a-f]{16}", tag):
            raise ValueError(f"not a session tag: {tag!r} (use session_tag() on the session id)")
    chosen = []
    for record in records:
        if tags is not None and record.get("session_tag") not in tags:
            continue
        if request_ids is not None and record.get("request_id") not in request_ids:
            continue
        if since_sequence is not None and record["sequence"] < since_sequence:
            continue
        if until_sequence is not None and record["sequence"] > until_sequence:
            continue
        stamp = record.get("unix_ms")
        if since_ms is not None and (not isinstance(stamp, int) or stamp < since_ms):
            continue
        if until_ms is not None and (not isinstance(stamp, int) or stamp > until_ms):
            continue
        chosen.append(record)
    return chosen


def measure(records: list[dict]) -> dict:
    """Both measures for the records of one task (already selected)."""
    finishing = [record for record in records if record.get("phase") in FINISHING_PHASES]
    answers: Counter = Counter()
    surfaces: Counter = Counter()
    interventions = 0
    not_shown = 0
    issued: dict[str, dict] = {}
    uses: Counter = Counter()
    used_commands: dict[str, set] = {}
    for record in finishing:
        approval = record.get("approval") or None
        if approval is not None:
            answer = approval.get("answer")
            shown = approval.get("shown") or []
            if answer not in ANSWERS:
                raise AuditFormatError(f"record {record['sequence']}: unknown approval answer {answer!r}")
            if shown:
                interventions += 1
                answers[answer] += 1
                surfaces.update(shown)
            elif answer == "not_shown":
                not_shown += 1
            if answer == SESSION_ANSWER and record.get("grant"):
                issued.setdefault(record["grant"], {
                    "grant": record["grant"], "issued_for": record.get("command"),
                    "issued_sequence": record["sequence"], "issued_unix_ms": record.get("unix_ms"),
                })
        if record.get("decision") == UNDER_GRANT and record.get("grant"):
            uses[record["grant"]] += 1
            used_commands.setdefault(record["grant"], set()).add(record.get("command"))
    grants = []
    for grant_id, grant in issued.items():
        grants.append({**grant, "uses": uses[grant_id], "used_by": sorted(command for command in used_commands.get(grant_id, ()) if command)})
    unused = [grant["grant"] for grant in grants if grant["uses"] == 0]
    inherited = sorted(grant_id for grant_id in uses if grant_id not in issued)
    return {
        "measures_version": MEASURES_VERSION,
        "measured": True,
        "requests": len(finishing),
        "human_interventions": {
            "count": interventions,
            "by_answer": dict(sorted(answers.items())),
            "by_surface": dict(sorted(surfaces.items())),
            "needed_but_not_shown": not_shown,
        },
        "unneeded_authority": {
            "count": len(unused),
            "session_grants_issued": len(grants),
            "session_grants_unused": sorted(unused),
            "grants": sorted(grants, key=lambda grant: grant["issued_sequence"]),
            "requests_under_inherited_grants": sum(uses[grant_id] for grant_id in inherited),
            "rules": None,
            "rules_note": "project rules with last use are not recorded by the broker yet",
        },
    }


def not_measured(reason: str) -> dict:
    """What a run reports when its arm never went through the broker."""
    return {"measures_version": MEASURES_VERSION, "measured": False, "reason": reason,
            "human_interventions": None, "unneeded_authority": None}


def measure_directory(directory: Path, session_tags=None, since_ms=None, until_ms=None) -> dict:
    return measure(select(load_journal(directory), session_tags, since_ms, until_ms))


def headline(measures: dict | None) -> str:
    """One line for run output; says plainly when nothing was measured."""
    if not measures or not measures.get("measured"):
        reason = (measures or {}).get("reason", "no broker audit")
        return f"interventions=n/a unneeded_authority=n/a ({reason})"
    interventions = measures["human_interventions"]
    authority = measures["unneeded_authority"]
    return (f"interventions={interventions['count']} (not shown {interventions['needed_but_not_shown']}) "
            f"unneeded_authority={authority['count']} of {authority['session_grants_issued']} session grants")


def validate(measures) -> None:
    """Shape check used by run records."""
    if measures is None:
        return
    if not isinstance(measures, dict) or measures.get("measures_version") != MEASURES_VERSION or not isinstance(measures.get("measured"), bool):
        raise ValueError("authority measures must carry measures_version and measured")
    if measures["measured"]:
        count = (measures.get("human_interventions") or {}).get("count")
        unneeded = (measures.get("unneeded_authority") or {}).get("count")
        for value in (count, unneeded):
            if not isinstance(value, int) or isinstance(value, bool) or value < 0:
                raise ValueError("measured authority counts must be nonnegative integers")
    elif not measures.get("reason"):
        raise ValueError("unmeasured authority must say why")
