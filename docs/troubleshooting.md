# Troubleshooting without guessing

| Symptom | Check | Safe next action |
|---|---|---|
| `cargo` not found | Toolchain actually installed and in PATH | Install an official toolchain; no binary is bundled here |
| `--locked` fails | `Cargo.lock` is committed; a manifest changed without it, or the toolchain is older than the pinned one | Restore or update the lock on purpose, then retry |
| Root startup rejected | UID and whether a real or fake daemon was requested | Run as the graphical login user; do not remove the safety check |
| IPC unavailable | Broker running, runtime folder, exact socket or named pipe, same user | Use `semwright config paths`; start foreground broker and inspect stderr |
| Socket already exists | Another live broker/session bus owner | Stop your own prior broker; do not blindly delete the socket |
| Configuration denied | Regular single-link file, owner and `0600`; correct top-level keys | Fix your explicit config; unknown keys are rejected |
| Read works, mutation fails | `policy.allow`, application scope and risk | Review owner configuration, not model-provided confirmation fields |
| `ConsentRequired` and no question appears | Broker started by hand or as a service without an approval window, or no graphical session (on Linux without the card, `zenity` in `/usr/bin`) | Start it in your login session with `--approval-dialog`, or in a terminal with `--approval-console` |
| Questions stop appearing after several declines | [When you keep declining](permissions.md#when-you-keep-declining) | Tell the agent what you do want; do not loosen the policy to silence it |
| Desktop actions wait or are refused | Semwright's icon: paused by you, or waiting while you type or click | Choose **Resume agent** in its menu |
| New files are refused in Blender | Less than 2 GB free on the disk | Free some space; saving over the open file still works |
| Blender closed with unsaved work | `semwright-recovery` in the workspace | Open the newest [copy](../crates/driver-blender/README.md#copies-of-unsaved-work) and save it under a name of your own |
| Portal chooser missing/cancelled | Matching portal/backend in your real login session | Inspect portal services and retry only after explicit user intent |
| AT-SPI empty/partial tree | Accessibility service/app support, node/depth budget | Use a known accessible fixture; do not infer there are no controls |
| `ResourceExhausted` broker session limit | Counts in the error and the broker log: connected sessions, sessions with unfinished work and quiet sessions that keep an application such as Blender open | Close Semwright clients you no longer use or let work finish; raise `max_sessions` (4 to 128) only for many simultaneous clients. Never stop another broker to free a slot |
| `StaleReference` | Same session, time elapsed, app/tree generation | Re-observe and resolve intent; never force-use or rewrite a stale ID |
| Duplicate `Save` controls | Discovery count/candidates and ancestry | Refine exact semantics or choose a verified ref; do not pick the first |
| Window input refused | Expected window focus and explicit input grants | Re-observe focus; do not silently route to global input |
| KWin snapshot stale | Broker/script lifecycle and heartbeat | Restart your own script after broker startup; inspect current snapshot |
| Chromium origin denied | Exact scheme/host/port in owner allowlist | Use a trusted local test origin, not a wildcard/normal-profile debugger |
| Plugin `SandboxDenied` | bubblewrap, user namespaces, Landlock and helper | Validate platform support; never replace with direct execution |
| Unknown action outcome | Timeout/cancel/disconnect after dispatch | Inspect application state before retrying; no success/rollback assumption |
| `The record of past changes is full` | `kept-*.jsonl` in the audit folder, 1 GiB in total | Move those files to your own archive; no restart is needed |
| Audit cannot be written | Owner/mode, space and bounded rotation | Restore the audit sink before authorizing more work |

`doctor` reads runtime conditions; the [compatibility table](compatibility.md) records what has been
tested, which is a separate fact. Do not “fix” an unavailable feature by returning fake
results. Review only redacted metadata in bug reports. Browser cookies, clipboard text,
session tickets and private screenshots should not appear in issue trackers.
