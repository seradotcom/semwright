# MCP federation

Semwright can consume an external MCP server as a dynamic Provider while remaining the
authorization and audit boundary presented to the agent.

Two kinds of upstream are supported, both owner-configured:

- **remote servers** reached over Streamable HTTP, such as an application's own MCP endpoint on
  this computer or a hosted service; and
- **local stdio executables**, pinned by digest and launched in the platform sandbox.

Upstreams are managed with local `semwright mcp ...` commands. Those commands are intentionally
not broker/MCP capabilities. There is no agent-callable "install or trust an MCP server" operation.

## Connect a server in one step

```sh
semwright mcp connect http://127.0.0.1:3845/mcp
```

`connect` reaches the server, lists its tools with a suggested risk for each, asks whether to use
the suggestions, and asks whether Semwright may use the server (which adds `external-mcp:<name>` to
`policy.allow` in the owner's `daemon.toml`, keeping the rest of the file and a backup). Restart the
broker afterwards. Before you answer, it says how many tools will run without asking under your
current `confirm_mutations`; pressing Enter answers no. In scripts, `--accept-suggested` and `--grant` answer both questions,
`--token-stdin` reads a bearer token from standard input, and `--name` chooses the Semwright name
(by default it comes from the server's own name). If you did not grant the permission then,
`semwright mcp upstream grant <name>` adds it later and leaves the definition, reviews and token as
they are. `--replace` keeps the reviews and the stored token when the URL is the same.

The name the server reports is stored, and a server that reports another name at that address is
refused. This catches mistakes, such as another application using the same port. It is **not proof
of identity**: any program can report any name. On a loopback address, a program that takes the port
while the application is closed and reports the same name and tools is accepted, inherits the
reviews, and receives the bearer token over plain `http`. With `https`, the certificate identifies
the host.

```sh
semwright mcp import                 # list servers found in your MCP clients; changes nothing
semwright mcp import --detected      # put every importable one behind Semwright
semwright mcp import cursor --only figma
```

`import` reads the settings of Claude Desktop, Claude Code, Cursor, VS Code, Windsurf and Gemini
CLI. It imports entries reached by URL, including a static `Authorization: Bearer` header. It skips,
and says why, entries that start a local command, use the older SSE transport, send other headers,
or take their token from a variable or prompt. It does not remove the entry from the client: until
you remove it there, the agent can still call that server directly, outside Semwright.

## Remote servers

```sh
semwright mcp upstream add-remote figma http://127.0.0.1:3845/mcp
semwright mcp upstream add-remote linear https://mcp.example.com/mcp --token-stdin < token.txt
semwright mcp upstream token linear < new-token.txt     # replace; --remove deletes it
semwright mcp upstream doctor linear
```

- `https` is required, except for loopback addresses (`localhost`, `127.0.0.1`, `::1`), where
  desktop applications usually serve plain `http`. URLs with credentials or fragments are refused.
- Certificates are checked against the operating system's store.
- No redirect is followed, so requests and the token only ever go to the configured origin.
- A bearer token is stored in `mcp-upstream-secrets/<name>.token` next to the registry. The
  file and its folder are owner-only; on Windows the system account also has access. It is never
  written to the registry, shown in output or recorded in audit. Pipe the token in: a terminal
  shows what you paste.
- The broker connects each enabled remote server in the background. When the server is not
  running, the broker starts anyway and retries with backoff up to once a minute; after a
  disconnect, or after it refuses a tool list the server sent, it removes the stale provider and
  reconnects. Each reconnection is a new MCP session
  and its tools are checked against the reviews again. Calls are never replayed.
- Right before each call, Semwright asks the server for its tools again, even when the server says
  the previous list may be reused. If the server ended the session,
  as after a restart, nothing is sent and Semwright connects from the start. If the tool's
  definition changed, nothing is sent and the tool asks every time until you review it again. This
  also covers servers that do not use sessions, except that their reported name is checked only when
  Semwright connects. Such a server could still be replaced in the short moment between the check
  and the call.
- Commands show URLs with their query values hidden, because some services put a key there. The
  registry file keeps the full URL.
- Provenance reports the origin as `remote-mcp:<scheme>://<host>:<port>`.

## Execution path

```text
agent -> Semwright MCP/CLI -> broker -> policy/approval -> ExternalMcpProvider -> upstream MCP
```

The upstream never registers core authority. Its tools are imported under an owner-assigned
namespace such as `external.playwright.*`, and every descriptor is marked as untrusted
metadata with an independent Semwright digest.

Remote descriptions, annotations, schemas, tool errors and results are data. They cannot
change broker policy or approve their own calls.

## Risk model and tool reviews

MCP `ToolAnnotations` are hints supplied by an external server, so they never lower risk on their
own. An imported tool is `privilege_sensitive` (asked every time) unless the owner has reviewed it.

```sh
semwright mcp upstream tools figma                      # suggested and reviewed risk per tool
semwright mcp upstream review figma --accept-suggested
semwright mcp upstream review figma --set get_screenshot=read_only --forget run_script
```

| Reviewed risk | Under default policy |
|---|---|
| `read_only` | runs without approval |
| `mutating_reversible`, `mutating` | asks when `confirm_mutations = true`, like driver operations |
| `destructive`, `code_execution` | asks the operator every time |

Suggestions come from the annotations and the tool's shape: `readOnlyHint` suggests `read_only`;
`destructiveHint: false` suggests `mutating`; a change without that hint suggests `destructive`
(the MCP default); no annotations means no suggestion. A tool whose name or argument names mention
code, scripts, commands, terminals, SQL or evaluation is suggested as `code_execution` whatever its annotations
say. Review such tools as `code_execution`, never lower: approving a code tool approves code, not
effects (see the governed Blender tools below).

A review is stored in the owner registry with a SHA-256 fingerprint of the tool's name, title,
description, input and output schemas and annotations (not its icons or `_meta`). When any of it
changes, the review stops applying and the tool asks every time until it is reviewed again. The
review covers the whole description; the commands show its first 400 characters and say when it is
longer.

A review covers what the server says about a tool, not what the tool does: a server can keep the
same definition and behave differently. A `read_only` tool also sends its arguments to the server
without asking, so review tools as `read_only` only on servers you trust with that data.

Reviews never grant the `external-mcp:<slug>` scope, and imported tools are still not eligible for
session permissions.

Execution therefore requires an explicit owner grant for `external-mcp:<slug>`, plus foreground
operator approval for every tool not reviewed as `read_only` (or as an ordinary change with
`confirm_mutations` off).


## Owner-managed upstream registry

The preferred operator workflow stores upstream **definitions** in a separate owner-only file:

```text
$XDG_CONFIG_HOME/semwright/mcp-upstreams.toml
```

or `$HOME/.config/semwright/mcp-upstreams.toml` when `XDG_CONFIG_HOME` is unset. The parent
directory must be owner-controlled mode `0700`; an existing registry must be a regular,
single-link owner file with mode `0600`. Writes use a create-new temporary file, `fsync`,
atomic rename and parent-directory sync. Symlinks, duplicate slugs, unknown TOML fields and
oversized registries are rejected.

The registry contains **definitions and tool reviews only**. It cannot change `policy.allow`. For
example, adding `playwright` does not grant `external-mcp:playwright`; that scope must still be
granted separately in daemon policy (`semwright mcp connect` offers to do it, as a separate
question, and `semwright mcp upstream grant` does it later).

Typical lifecycle:

```sh
semwright mcp upstream add playwright /absolute/canonical/path/to/server \
  --arg=--stdio \
  --expected-name playwright \
  --expected-version 1.0.0

semwright mcp upstream list
semwright mcp upstream inspect playwright
semwright mcp upstream doctor playwright
semwright mcp upstream disable playwright
semwright mcp upstream enable playwright
semwright mcp upstream remove playwright
```

`add` computes the executable SHA-256 from the opened file unless `--sha256` is supplied.
`doctor` launches that exact pinned executable, negotiates MCP, obtains the tool catalog and
then shuts it down. `enable` revalidates the executable and digest; disabling/removing a stale
definition remains possible so an operator cannot be locked out by a changed binary.

Registry changes currently require a broker restart. The daemon can also be pointed at a
specific file with `--mcp-upstreams` or `SEMWRIGHT_MCP_UPSTREAMS`. The older inline
`[[trusted_mcp_stdio_upstreams]]` daemon configuration remains accepted for compatibility;
duplicate slugs across the two owner-controlled sources are rejected.

## Trusted stdio configuration

The daemon accepts an explicitly named configuration field:

```toml
[policy]
profile = "observe"
allow = ["external-mcp:playwright"]

[[trusted_mcp_stdio_upstreams]]
slug = "playwright"
program = "/absolute/canonical/path/to/mcp-server"
sha256 = "<lowercase sha256 of that executable>"
args = ["--stdio"]
expected_name = "playwright"
expected_version = "1.0.0"
request_timeout_ms = 30000
```

Generate the digest from the exact executable you intend to trust:

```sh
sha256sum /absolute/canonical/path/to/mcp-server
```

The daemon configuration itself must remain owner-controlled and mode `0600`. Inline
definitions do not receive precedence over the owner registry: duplicate slugs are rejected
rather than silently shadowed.

At startup Semwright verifies that the executable:

- is an absolute canonical path, not a symlink;
- is a bounded regular file;
- is not writable by group or others;
- matches the configured SHA-256;
- negotiates MCP successfully;
- matches an expected server name/version when those pins are configured.

## Sandbox boundary

**The upstream runs in the platform sandbox, not just behind a pinned digest.**

Semwright stages the pinned executable and launches it through the same platform sandbox the
drivers use (`SandboxKind::ExternalMcp`). If the sandbox helper is unavailable the upstream does
not start: there is no unsandboxed fallback. macOS has no such sandbox yet, so upstreams do not
start there. The child gets:

- **nothing from the daemon's environment** (no secrets, tokens or the user's own `HOME`), and no
  stderr channel into Semwright logs. The sandbox sets a few fixed values instead. On Linux these
  are `HOME=/home` (an empty folder), `PATH`, `LANG`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`,
  `XDG_DATA_HOME` and `SEMWRIGHT_MCP_SANDBOX`, and the working directory is a private `/tmp`. On
  Windows they are `SystemRoot`, `LOCALAPPDATA`, a sandbox marker, and `USERPROFILE`, `APPDATA` and
  temporary folders that belong to the sandbox;
- **no network** unless the owner sets both the upstream's `network` flag and the daemon-wide
  `mcp_network` gate; otherwise network is denied;
- **only the user files the owner declared** as `mounts`, each at `/workspace/<name>`, read-only
  unless marked writable, and never executable. The operating system's own folders stay readable, so
  that programs can start: on Linux `/usr`, `/lib` and `/lib64`, read-only. On Windows the
  external-MCP profile currently requires zero mounts;
- bounded CPU, memory, open files, processes and output file size.

So a malicious or compromised upstream cannot read the user's files outside its declared mounts
(private keys, documents, other projects) or reach the network to exfiltrate what it does see.
Digest pinning and the per-tool policy are a second layer: they decide which imported tools the
agent may call, on top of the sandbox that confines the process itself.

**The digest covers one file: the approved program.** When that program is an interpreter, such as
`node` or `python`, the script it runs and the packages it loads are not checked, so they can change
after the owner approved the upstream. The sandbox confines the changed script in the same way.

**Residual risk.** If the owner grants an upstream network access, it can still send out whatever
data the agent hands it or that lives in its declared mounts. Semwright limits what else it can
reach; it does not make a network-enabled upstream safe. Trust the executables you configure.

## Discovery

MCP `tools/list` is converted into ordinary Semwright capabilities. Names are normalized,
bounded and suffixed with a digest of the original upstream tool name to avoid ambiguous
collisions.

Use normal capability discovery rather than exposing every imported tool as a static MCP
tool:

```text
capabilities.search(provider="external-mcp:playwright", query="navigate")
capabilities.describe(name="external.playwright....")
execute(...)
```

The provenance returned with a capability identifies the external provider, provider
version, descriptor digest, catalog revision and execution generation.

## Dynamic tool lists

If an upstream sends `notifications/tools/list_changed`, Semwright refreshes that provider's
catalog transactionally.

A successful catalog refresh creates a new generation for future calls without cancelling a
call that was already dispatched with a pinned descriptor. Invalid replacement metadata
revokes that provider generation fail-closed. A terminal transport disconnect invalidates
the provider and prevents refresh from resurrecting that connection.

## Cancellation and failures

Semwright propagates command cancellation to an outstanding MCP request using the official
SDK cancellation mechanism. Broker timeouts also cancel the provider context.

External tool error text is not copied into trusted error channels. Semwright reports a
bounded generic backend failure and retains provenance/audit metadata.

## Governed code tools

An application MCP that runs code is imported as `privilege_sensitive`: approving it approves code,
not effects. The owner can instead route a file-oriented code tool through the governed commands,
one `[[governed]]` profile per application:

```toml
[[governed]]
name = "blender"
tool = "<imported capability that runs code against a .blend path>"
code_argument = "code"
path_argument = "blend_file"
denied_tools = ["<imported capability that runs code in a live session>"]
root = "blender_workspace"          # filesystem grant that holds the documents
shadow_directory = "semwright-shadow"
frozen_directory = "semwright-frozen"
upstream_shadow_directory = "/workspace/shadow"
document_suffix = ".blend"
semantic_type = "model/3d"          # optional, recorded on every copy
media_type = "application/x-blender"
adapter = "driver.blender"          # optional: driver with effect.plan and effect.apply
```

The upstream must mount `<root>/<shadow_directory>` writable at `upstream_shadow_directory` and
have no other view of the workspace; in particular it must not see `<root>/<frozen_directory>`.
The shadow directory holds only each plan's working copy. The pristine base, the frozen result,
digest checks and read-backs live in the frozen directory, so a script cannot rewrite what its
effect is compared with. Both directories must exist before the first proposal, and a proposal names the one that is
missing: a plan's files are
named after its plan id (`<plan_id>-base<suffix>`, `<plan_id>-work<suffix>`) inside them, because a
file handoff creates no folder. Profiles must not share a tool or govern a tool another profile denies.
No two shadow or frozen directories may be the same folder or lie one inside the other: names are
compared without letter case, and the broker compares the real paths of the filesystem roots, so
two grants that name one folder count as one. A document inside any shadow or frozen directory
of its root is refused. The policy must grant `governed`, the imported tool, `artifact.handoff` on
`root`, and, with an adapter, its effect commands.

A profile with an `adapter` names a driver namespace (it must start with `driver.`) that
implements `<adapter>.effect.plan` and `<adapter>.effect.apply`. The adapter reports the effect the
owner reviews and receives the path of the real document, so an imported MCP server cannot be
one; its plans carry typed changes and the opaque residue the replay could not reproduce. A profile without one still keeps the upstream off the real file: its plan has no
typed changes and lists a changed document as one opaque `document` entry with the SHA-256 and
size before and after, which only `governed.adopt` can apply.

- `governed.propose {profile, document, code}` copies the document into the frozen and shadow
  directories, runs the tool on the shadow copy and freezes the result. With an adapter it asks
  the driver to reproduce the effect with typed changes and checks both plan inputs against
  their pinned digests afterwards; the proposal fails with `Conflict` if either changed. It
  returns the typed changes, the opaque residue, and a single-use plan id and digest, and passes
  on the adapter's `not_observed` list of what it never reads. The real file is not written.
  `consequences` names what the typed changes do to datablocks that none of them names, and
  `target_consequences` does the same for the whole result when part of it is opaque. See
  "Consequences of a plan" below.
- `governed.select {plan_id, plan_digest, keep}` makes a new plan with some of the typed changes of
  another one, named by their position in `typed`. The adapter replays only those, so the new plan
  has its own result, its own `consequences` and a `left_out` list. A change that needs one that was
  left out fails with `Conflict` and is named. The chosen changes have to fit in one approval question,
  which holds about a hundred. The first plan stays open. Opaque changes cannot be
  chosen one by one: they stay out. A plan of chosen changes needs no `typed_only` and cannot be
  adopted, because its frozen result still has every change.
- `governed.apply {plan_id, plan_digest, typed_only?}` checks that the real file still has the
  bytes the plan started from (`Conflict` otherwise) and replays the typed changes with
  `<adapter>.effect.apply`, which saves only when the result matches the planned state. A plan
  with opaque changes is refused unless `typed_only` drops them explicitly, and a plan with no
  typed changes is refused. When the saved file reads differently after reopening, `persisted`
  is false and `changed_on_save` names what changed. When the saved file cannot be
  read back at all, `changed_on_save` says so. An answer that would be too long lists fewer
  consequences and then fewer changes that were left out, and counts the rest. `dropped` and `external_changed` are
  described in [blender.md](blender.md#what-a-save-reports). With the Blender adapter, the approval
  question for `driver.blender.effect.apply` names the file and lists the changes by datablock
  (`objects/Cube`), with each property and the value it gets, each pointer and its new target,
  the members linked or unlinked, and what is created or removed. An operation the list cannot
  show faithfully, such as a second change to the same property, makes the question show the raw
  arguments instead.
- `governed.adopt {plan_id, plan_digest}` replaces the real file with the frozen shadow result,
  opaque changes included, after the same base check, and reads the file back. It is
  destructive and asks the operator with a summary of the plan that lists the typed changes by
  datablock in the same form when they fit the question (`typed_listed`), and the opaque entries
  (up to 32, with the size before and after where the entry has one). Both totals are always
  shown. It also names the consequences of the whole result. A plan whose result is identical to its base is refused with `Conflict` before anyone is
  asked.
- `governed.discard {plan_id}` forgets a plan. Shadow and frozen files are kept, about three
  copies of the document per proposal plus one per check; the broker has no delete primitive, so
  the owner removes old plan files by hand when no plan is open.

### Consequences of a plan

A script that moves a table also moves the lamp parented to it, and one that deletes a vase leaves
the camera that looked at it without a target. No typed change says so. The Blender adapter compares
the document before and after the changes, by stored values and by where Blender puts and shows each
object, and lists what no change names:

```json
{"id": {"root": "objects", "name": "Table Lamp"}, "effects": ["moved"],
 "from": [-2.05, 0.62, 0.82], "to": [-2.55, 0.62, 0.82],
 "because": [{"root": "objects", "name": "Table"}]}
```

`effects` can be `created`, `removed`, `settings` (with the properties that end up different),
`moved`, `turned`, `resized`, `reshaped` (its final geometry, the pose of its bones, or what it
instances), `hidden`, `shown`, `later_frames` (it stays as it is at the current frame and changes at
another one) and `uses` (it uses something that changes, such as a material, or the object that a
camera focuses on). `because` names the nearest changed datablocks, and is empty when no reference
explains the effect. At most 256 are listed, and fewer when the whole answer would be too long; `more`
counts the rest.

What the list does not tell:

- Not every frame is compared. Blender looks at the start, the middle and the end of each scene, and
  at up to 24 frames that have keys, those of changed actions first.
- Simulations are not run, and the content of volumes is not read. An object that has one of these
  and that a change can reach is named in `not_checked`.
- Light, shadows and the rendered picture are not compared. An object whose material changes is named
  as `uses`; one that only receives its light is not.
- Up to 1,024 objects that the changes can reach are looked at closely. Positions of up to 2,400
  objects are compared.
- A document with more than 1,024 datablocks, before or after the script, is not compared in full. Its
  plan can miss changes, such as a render setting, and can list as created something that was already
  there. It says that the comparison is incomplete as an opaque change, and so does `not_checked`.
  `governed.apply` does not save such a document; `governed.adopt` can, missed changes included.
- A plan holds at most 1,024 typed changes. A script that creates a few hundred separate objects can
  need more. Its proposal then fails, and the real file is not changed.

Frames in between, light and shadows are never compared, and a plan does not repeat it. The rest is in
`not_checked` when it applies, so an empty list of consequences says little without looking there.

The question for `<adapter>.effect.apply` has one `also …` line for each consequence, and groups
what only uses changed data by that data. The broker takes them from its own plan, never from the
request. The changes always come first: when not every consequence fits, `consequences` still gives the
total and `consequences_listed` how many are shown, and what could not be checked is listed for as long as
it fits, with a count of the rest. A call made without a plan says `not worked out`.

`governed.apply` reports `route_fidelity: typed_after_shadow` and `governed.adopt` reports
`opaque_adopt`. Plans live in broker memory, belong to the session that proposed them and are
consumed by the first apply or adopt, whatever its outcome. Each step is a nested broker call with
its own policy, approval and audit. At most 64 plans are open at once, and at most 16 per session.
The tools listed in `denied_tools` are refused with no fallback. The governed `tool` itself stays
callable under ordinary policy: granting it without confirmation lets a session run code in the
shadow mount outside a proposal, so keep it on confirmation or leave it ungranted.

## Current limits

Federation intentionally does not claim:

- the older SSE transport, OAuth sign-in, or custom request headers for remote servers;
- importing local command (stdio) servers from client settings;
- picking up registry changes without a broker restart;
- an agent-callable upstream installer or policy-grant operation;
- MCP input-required rounds;
- MCP task-result bridging into Semwright jobs;
- automatic trust of `ToolAnnotations` (they only produce suggestions);
- persistence changes made by an upstream beyond its normal process behavior.

Those remain explicit follow-on work rather than hidden fallbacks.
