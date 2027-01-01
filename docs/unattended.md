# Unattended runs

An unattended run lets an agent keep working while nobody is at the computer, for example
overnight. It changes one thing: an operation that would put a question in front of a person
does not wait for an answer. Semwright answers at once that the operation was deferred, records
it as pending for the owner, and the agent carries on with work that does not depend on it.

A run never adds authority. What ran without a question before the run still runs; what needed
a question still does not run until the owner approves it in Semwright.

## Starting and ending a run

| Command | Who | What it does |
|---|---|---|
| `run.start` | The owner, in Semwright's own approval surface | Starts a run with three required limits. `privilege_sensitive`, so it always asks and a client can only decline it. |
| `run.status` | Anyone | State, limits, counters and remaining time. |
| `run.report` | Anyone | The full report: done, pending, failed, and what stays outside Semwright. |
| `run.stop` | Anyone, no approval | Ends the run. It only removes what the run allowed. |
| `run.close` | The owner, asked like `run.start` | Closes an ended run after review. Operations ask a person again as usual. |

```json
{"command": "run.start", "args": {"max_minutes": 600, "max_operations": 5000, "max_consecutive_failures": 5}}
```

All three limits are required:

- `max_minutes`, 1 to 720 (12 hours). The deadline is absolute.
- `max_operations`, 1 to 100,000. Every operation that is not read-only counts, including those
  covered by a session permission.
- `max_consecutive_failures`, 1 to 100. A refusal is not a failure. An operation whose outcome is
  uncertain ends the run at once, because nobody can check the state before the next change.

A run ends when it reaches its deadline, its operation budget or its failure limit, or when
`run.stop` is called. An ended run keeps holding: every operation that is not read-only is
refused until the owner closes the run or starts a new one, so the budget bounds the whole night
and not only the part before it ran out. Reads and the `run.*` commands keep working.

While a run is active a second `run.start` is a question like any other, so it is deferred.

A run belongs to the whole broker, not to the session that asked for it. While it is active, a
question from any session on that broker is deferred, and any session can call `run.stop`.

## What the agent receives

A deferred operation fails with `ConsentRequired`, `execution.policy_decision` is `deferred`,
and the error carries a `deferred` object:

```json
{
  "code": "ConsentRequired",
  "deferred": {
    "execution": "deferred",
    "pending_id": "a347f2289164",
    "run": "a139b606e26a",
    "reason": "approval_required",
    "alternatives": [
      "Continue with work that does not depend on this operation",
      "Use route.plan to look for a route that the current permissions already cover"
    ]
  }
}
```

`reason` is `approval_required` when the operation needed a person, or `desktop_locked` when it
acts on the interactive desktop while the screen is locked (see below). The operation did not run
and nobody was asked. Only the broker issues deferrals: a `deferred` field in an error that a
provider returns is removed.

The audit record of a deferred operation has the decision `deferred`.

## Session permissions during a run

Session permissions the owner gave before leaving keep working during the run, inside their own
limits. While a run is active their idle limit (`idle_seconds`) is not applied, so a long render
or export does not end them; their absolute end (`ttl_seconds`), operation budget and rate still
apply. This is the one thing a run extends, and the `run.start` question says so in words. When
the run ends, each permission's idle clock starts again from that moment. To cover a
whole night, raise `ttl_seconds` (up to 28,800 seconds, 8 hours) in the owner configuration.

## Locked screen

On Windows, while the session is locked or a secure prompt is showing, changes made through
`window.*`, `ui.*`, `screen.*`, `input.*`, `pointer.*` and `clipboard.*` are deferred with
`desktop_locked` instead of running blind: keystrokes would go nowhere and captures would be
blank. Driver operations (Blender, Godot, MLT, Motion, LibreOffice) do not depend on the desktop
and keep running. Reads are not deferred; they may return little while the screen is locked.
Clipboard changes are deferred too, although the clipboard itself works on a locked desktop; this
costs only a deferral and keeps the rule simple.
Other hosts do not report a locked desktop yet, so there the desktop is treated as available.
Checked on a Windows laptop with the screen locked for over a minute: clipboard changes were
deferred until it was unlocked, while file writes kept running.

## The morning report

`run.report` returns the report, and the broker keeps it as `report.json` and `report.md` in a
private directory under its state directory (`unattended/<run>/`). It lists what was done, what
is pending and why, what failed and whether its outcome is known. For each pending operation,
`report.md` says what the approval question would say, such as what it changes outside the part
the task was given, and shows the request. Long requests are cut there and complete in
`report.json`. While the run collects
deferrals, refusals and failures, the files are rewritten at most every two seconds; a start, an
end, a stop, a close, every `run.report` and a broker shutdown write them at once.

Only operations that went through Semwright are in the report. Anything the agent did with other
tools, such as its own shell or other MCP servers, is not governed or recorded by Semwright.

The report is never read as an approval. To let a pending operation run, close the run and let
the agent run it again: it then asks in the Semwright window as usual.
