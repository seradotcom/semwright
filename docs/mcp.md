# MCP frontend

`semwright-mcp` uses the official `rmcp` 3.13.0 SDK over stdio. It contains no independent
desktop execution logic: all tool calls go through a local broker session
(a Unix socket on Linux and macOS, a named pipe on Windows). The SDK owns protocol
negotiation, framing, cancellation reception and the MCP Tasks wire contract; Semwright maps those
requests back to its session-scoped broker jobs.

The always-visible surface remains deliberately small: doctor/capability discovery, command
search/describe, snapshot/find/audit, `capabilities_search`, `capabilities_describe`,
`semwright_route_plan`, and two execution gateways. `semwright_execute` is synchronous. `semwright_execute_task` is explicit
asynchronous execution and is usable only by clients that negotiated
`io.modelcontextprotocol/tasks`. Both validate again inside broker policy. Risk annotations are
informational and do not substitute for authorization.

```json
{"mcpServers":{"semwright":{"command":"/home/YOUR_USER/.local/bin/semwright-mcp","args":["--start-broker"]}}}
```

`semwright connect <app>` writes this entry for you; by hand, replace the path. `--start-broker` starts the
broker when none answers; without it the broker must already be running. `--socket` chooses another endpoint,
and `--part` gives the session [only its part of a document](permissions.md#giving-a-task-part-of-a-document).
Both processes must share a login UID and runtime. For a private fake session use the fake
socket explicitly; never mistake a fixture response for observation of your desktop.

`--session-file` enables an explicitly shared private ticket; otherwise the server keeps
its session in-process. When the server ends, that session ends too, and the applications open in
it close. The Blender driver first keeps a
[copy of unsaved work](../crates/driver-blender/README.md#copies-of-unsaved-work).
A session with a ticket file stays for 30 minutes, so that another server can return to it. Tickets do not grant more capabilities and cannot approve sensitive
commands. Do not put tickets or browser debug endpoints in model prompts. Stdio stdout is
reserved for MCP; human diagnostics go to stderr.

The current implementation does not advertise arbitrary evaluation, approval, shell,
roots-based grant escalation or a tool for turning policy off. MCP Tasks are an adapter over
Semwright's bounded in-memory JobStore: task IDs remain broker-session scoped, are not durable
across daemon restarts, and never self-approve work. Semwright tasks currently never enter
`input_required`, so `tasks/update` rejects updates unless a future negotiated provider contract
adds an outstanding input request. Search/describe/execute remains the deliberate small surface.
The read-only inspector and CLI use the same registry, errors and policy.

The compatible catalog additions are `capabilities_search` and `capabilities_describe`. See [capability discovery](capabilities.md).

`semwright_route_plan` (CLI: `semwright route plan CMD...` or `--candidates-json`) takes the
candidate commands an agent considers equivalent for one intent and reports, without executing,
the route each would take: level 1 native operation, 2 application API or MCP, 3 accessibility
element, 4 pixel input; its fidelity (`exact`, `structured`, `semantic`, `visual`); and why every
other candidate was rejected. It uses the same route selection as execution, picks the lowest
available non-denied level, and never falls back: escalating is a new explicit request, legitimate
only after an unavailable or unsupported result known to have had no effect.

Instead of listing candidates, an agent can name an intent and let Semwright propose the routes:

```json
{"intent": "text.set", "target": {"app": "figma", "name": "Title"}, "value": "Launch day"}
```

Semwright answers with every route it knows for that intent, most semantic first: here the Figma
driver's `driver.figma.text.patch` (native), `browser.element.fill` (DOM), `ui.set_text`
(accessibility) and `input.type` (typed input). Each route is planned exactly like a caller
candidate and carries the `args` to execute it. A route that cannot be planned yet says why:
`not_installed` when no provider offers the command, or `needs_target` with the `missing` field
and, when the target names the element, a read-only `resolve_with` lookup (`ui.find`,
`browser.semantic.query`, `driver.figma.node.search`, `blender.object.list`) whose result is
passed back as `target.ref`, `target.node_id` or `target.object` in the next plan. Intents today:
`text.set`, `text.read`, `element.activate`, `value.set`, `toggle.set`, `option.select`,
`object.transform` and `app.open`. `element.activate` also lists `pointer.click_at` last: it
needs a `win:` reference and a point in `value` (`{"x", "y", "capture"}`). Without a point it
proposes `screen.read_elements` when the target has a `name`, which finds that text in the window
with OCR and returns its `center` and capture id, and `screen.capture_window` otherwise. Equivalence for these routes is declared by Semwright
(`equivalence: declared_by_semwright`), never by a provider's own metadata; caller candidates may
be added to the same plan (`mixed`). `escalation.ladder` lists the eligible routes in the order an
explicit escalation would follow. Nothing in it runs on its own: after a failure the agent plans or
executes the next route itself, under the same rules as above. CLI: `semwright route plan --intent
text.set --target-json '{"app":"figma","name":"Title"}' --value-json '"Launch day"'`.

## MCP and Semwright

[**Model Context Protocol (MCP)**](https://modelcontextprotocol.io/docs/learn/architecture) defines how an AI application connects to servers that expose tools, resources and prompts. The server implements what its tools actually do.

**Semwright provides the application runtime behind those calls:** application integrations, permissions, object references, bounded jobs and execution evidence. Its MCP frontend lets your existing agent use that runtime.

| Component | Role |
| --- | --- |
| **MCP** | The communication protocol for discovering and calling tools, and exchanging context. |
| **An MCP server** | A program that exposes tools and context using that protocol. |
| **Semwright** | An application execution runtime, reachable through its MCP server or directly through CLI and Recipes. |

```mermaid
flowchart TB
  Agent["Your AI agent"] <-->|MCP| Frontend["Semwright MCP frontend"]
  Frontend <--> Runtime["Semwright runtime: permissions, objects and audit"]
  CLI["CLI / Recipes"] --> Runtime
  Runtime <--> Drivers["Application integrations"]
  Drivers <--> Blender["Blender"]
  Drivers <--> Browser["Chromium"]
  Drivers <--> Documents["LibreOffice"]
```

**They work together.** Use MCP to connect your agent; use Semwright to discover and run supported application operations through a shared execution and permission model. An MCP server can implement permissions and application logic of its own; Semwright supplies that runtime across its integrations.
