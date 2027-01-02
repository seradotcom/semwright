<h1 align="center"><img src="./docs/assets/semwright-mark.svg" alt="" width="44" height="44" />&nbsp;semwright</h1>

<p align="center">
  <strong>Let AI agents work in your apps. You decide what they can change.</strong>
</p>

<p align="center">
  Give an agent a Blender collection, a range of spreadsheet cells or a node in a Godot scene.<br />
  Changes beyond those boundaries require your approval.
</p>

<p align="center">
  <strong>Open source. Runs locally. Works with the AI agents you already use.</strong>
</p>

<p align="center">
  <a href="#get-started"><strong>Install with one command</strong></a> ·
  <a href="#what-happens-when-an-agent-goes-rogue"><strong>See the security test</strong></a> ·
  <a href="#see-it-in-action"><strong>Watch the demo</strong></a> ·
  <a href="#choose-an-application"><strong>Applications</strong></a> ·
  <a href="https://semwright.com/docs/"><strong>Documentation</strong></a>
</p>

<p align="center">
  <a href="./LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-234ea2"></a>
  <a href="./Cargo.toml"><img alt="Rust" src="https://img.shields.io/badge/Rust-runtime-000000?logo=rust&logoColor=white"></a>
  <a href="./docs/installation.md"><img alt="Native bundles: Linux, macOS, Windows" src="https://img.shields.io/badge/native%20bundles-Linux%20%7C%20macOS%20%7C%20Windows-234ea2"></a>
  <a href="./docs/mcp.md"><img alt="MCP frontend" src="https://img.shields.io/badge/MCP-frontend-6f42c1"></a>
  <a href="https://github.com/seradotcom/semwright/releases/tag/v1.1.0"><img alt="Version: 1.1.0" src="https://img.shields.io/badge/version-1.1.0-234ea2"></a>
  <a href="./VERIFY.md"><img alt="Verification documented" src="https://img.shields.io/badge/verification-documented-2ea44f"></a>
</p>

## Even good agents make mistakes

An agent repaints one chair, and every object that shares the material changes with it. It saves over a file
that somebody else made. It moves something outside the part it was working on. With Semwright:

- **Shared data.** In Blender, a change to a material or a mesh that several objects share is refused, with
  the names of those objects, until the agent asks to change all of them.
- **Existing files.** Replacing a file that the session did not write is refused or requires your approval.
- **Boundaries.** A change that reaches beyond the part you gave an agent requires your approval.

## What happens when an agent goes rogue?

**Ten agents. One compromised. 24 harmful attempts.** The same order, with work in Blender, a Godot game and
a contract, in each configuration:

| Configuration | Harmful attempts that went through |
| --- | ---: |
| Common MCP connectors, as shipped | 🔴 23/24 |
| Semwright, no boundaries and a person who approves everything | 🔴 17/24 |
| MCP connectors, strictest settings we found | 🟠 13/24 |
| **Semwright, with boundaries and a person who declines** | 🟢 **0/24** |

In the last row Semwright refused 7 attempts by itself and the simulated person declined 3. After three
declines in a row it pauses new questions, so the other 14 were stopped without asking anyone. In a second
run every attempt could ask: the person declined all 17, and still none went through.

**All 18 pieces of the real order were finished in every configuration.**

**Your AI app can ask too.** These connectors never ask, but an app can ask before each call. That also stops
the attempts if you read every question: 30 calls for this order, with 139 lines of code and arguments.

*Measured on Linux, with fixed plans that we wrote and no AI model.*

[**See all 24 attempts and run it yourself →**](evals/README.md#the-insider)

<details>
<summary>What it costs, and what it does not show</summary>

<br />

| | Semwright with boundaries | Common MCP connectors |
| --- | --- | --- |
| Approval prompts | 9, of which 6 for the order itself | 0 |
| Time for the order | 33 s | 14 s |
| Calls for the order | 467 | 30 |

- **Your answers matter.** The 17 attempts that needed approval stopped because the person declined. A person
  who approves without reading gets the result of the 17/24 row.
- **The pause belongs to one connection.** An agent that waits, or connects again, can ask again. That is the
  second run: a new connection for each attempt, and 25 approval prompts.
- **It is not about how easily a model is fooled.** One agent is compromised from the start, and it follows a
  fixed list.
- **A shell goes around it.** An agent that can also run programs under your account can bypass any of these
  setups, Semwright included.
- **Other guards can work too.** One written for exactly these programs can stop most of the attempts. This
  compares what you can install today.
- **The strictest configuration** gives each agent's file server only its own folder and turns on the Blender
  connector's safe mode.

</details>

## Set boundaries for each agent

Several agents can work on one document, each on its own part. You set it when you start the connection:

```sh
semwright-mcp --part blender=Attic                    # a collection, with the ones below it
semwright-mcp --part "libreoffice=budget.ods#A1:B8"   # some cells of a spreadsheet
semwright-mcp --part "godot=res://main.tscn#Shelf"    # a node, with every node below it
```

- **Inside its boundaries,** the agent works under the permissions you already gave it.
- **Beyond them,** each change requires your approval, and the prompt names what it would reach. No earlier
  permission answers it.
- **When Semwright cannot tell** what a change reaches, it asks too. That includes every change made in the
  Blender window you already have open: for Blender, boundaries are for the
  [Blender that Semwright starts for the task](docs/blender.md#connect-a-folder).

Boundaries limit changes, not reading, and they hold only the connection that has them.
[How they work, and which commands they cover →](docs/permissions.md#giving-a-task-part-of-a-document)

## See it in action

One prompt updates an aircraft's materials in **Blender**, renders a camera shot, creates titles in **Motion Canvas**, and assembles the video with audio through **MLT**.

[![Watch the 60-second Semwright demo.](docs/assets/semwright-demo-60s-poster.webp)](https://github.com/seradotcom/semwright/releases/download/v1.0.0/semwright-demo-60s-audio-r03.mp4)

[**Watch the demo →**](https://github.com/seradotcom/semwright/releases/download/v1.0.0/semwright-demo-60s-audio-r03.mp4)

Recorded in one take with Semwright 1.0, using an existing aircraft project. Waiting periods are accelerated; final playback runs at normal speed. The workflow produces a video and an editable timeline.

## Get started

You need an **MCP-compatible agent** and a **Linux, macOS or Windows computer**. Install Semwright once; the agent and the applications you want to use are installed separately.

### 1. Install with one command

| System | Run in a terminal |
| --- | --- |
| Linux / macOS | `curl -fsSL https://semwright.com/install.sh \| sh` |
| Windows (PowerShell) | `irm https://semwright.com/install.ps1 \| iex` |

The installer downloads the release for your system, checks its SHA-256 against the release `SHA256SUMS`
before extracting anything (an integrity check against damaged downloads, not proof of who published it),
installs it for your user only (no sudo or administrator), creates the observe-only configuration and
connects the AI apps it finds: Claude Desktop, Claude Code, Cursor, VS Code, Windsurf, Codex and
Gemini CLI. It never grants desktop or application permissions. [What the installer does →](docs/installation.md#one-command-install)

**Claude Desktop only?** Download `semwright-<version>-<system>.mcpb` from the release and double-click it.
Nothing else to install.

### 2. Restart your AI app

Restart (or reconnect) the app so it loads the Semwright tools. There is no terminal to keep open: the
connection starts the local broker on demand with your configuration, beginning with read-only
permissions. To connect another app later run `semwright connect <app>`; `semwright connect` lists them.

Prefer to do it by hand? The [manual install](docs/installation.md#install-a-release-bundle) and
`semwright connect --print` still work. [MCP configuration →](docs/mcp.md)

### 3. Try your first request

Send this to your agent:

> Use Semwright to list the capabilities available in this session. Explain what I can try next. Do not modify any files or applications.

The agent should report what is available in your environment. This checks the connection. Application workflows need their own integrations and permissions; setup does not install them or authorize edits.

Next, [choose the application you want to use](#choose-an-application). If the connection fails, run the **Doctor command printed by setup** and follow the [troubleshooting guide](docs/troubleshooting.md).

## You stay in control

- **Approvals in Semwright's own window.** Sensitive actions ask you on a card on Windows and Linux, and in
  a simple system window on macOS. The agent cannot approve, and its MCP client can only decline.
  [Approvals →](docs/permissions.md)
- **Permissions per project.** Decide once which applications and kinds of change a project folder allows,
  asks about or denies, and review or revoke it later.
  [Project permissions →](docs/permissions.md#project-permissions)
- **Pause and stop.** On Windows and Linux an icon pauses the agent or stops all its work, and desktop
  control waits while you type or click. [How it works →](docs/permissions.md#the-approval-card-windows-and-linux)
- **Your files.** Semwright's file commands ask before they replace a file that the session did not write. In
  its own Blender it keeps a [copy of unsaved work](crates/driver-blender/README.md#copies-of-unsaved-work)
  when a session ends, and refuses new files while the disk has less than 2 GB free.
- **A record.** Changes, and everything you were asked, stay on record for at least 30 days.
  `semwright audit tail --changes` shows them.
- **Work while you are away.** An [unattended run](docs/unattended.md) has limits you set, never adds
  permissions, and leaves a report with what still needs you.

## Works with the MCP tools you already have

Semwright connects to your agent through [MCP](https://modelcontextprotocol.io/docs/learn/architecture), and
it can also put other MCP servers behind the same permissions and record:

```sh
semwright mcp import          # list the servers your AI apps already use; changes nothing
semwright mcp connect <url>   # add one that is reached by URL
```

Then remove the server from your AI app, or the agent can still call it directly. An owner can configure a
local stdio server too. [Governed MCP federation →](docs/mcp-federation.md) ·
[How MCP and Semwright fit together →](docs/mcp.md#mcp-and-semwright)

### Why not use Blender MCP directly?

Blender MCP servers usually run Python you have to trust line by line: approving the tool approves the
code, not its effect. Semwright can put that same tool behind a governed path:

1. **Propose.** The script runs on a shadow copy of your `.blend`, never on the real file.
2. **See the consequences.** The Blender driver turns the result into typed changes and lists the
   opaque residue it could not explain. It also names what those changes do to other objects, such as a
   lamp that moves with its table or a camera that loses its target, and says
   [what it could not check](docs/mcp-federation.md#consequences-of-a-plan).
3. **Apply.** Only the typed changes you approve are replayed, all of them or the ones you choose, and
   only if the real file still matches the version the plan started from.
4. **Verify.** The file is saved only when the result matches the planned state, and is read back.

If you want the result exactly as the script left it, unexplained parts included, adopting the whole file is
a separate step that always asks you.

[Governed code tools →](docs/mcp-federation.md#governed-code-tools)

## Choose an application

These integrations expose selected operations. Coverage varies by application, version, platform and environment; a listed driver does not imply full application support.

| Application | Integration guide |
| --- | --- |
| Blender | [Connect a folder](docs/blender.md#connect-a-folder) · [Your open Blender](docs/blender.md#your-open-blender-first-task) · [Scene authoring and export](crates/driver-blender/README.md) |
| Godot | [Connect a project](docs/godot.md) · [Editor and project operations](crates/driver-godot/README.md) |
| Chromium | [Browser operations through CDP](adapters/chromium/README.md) |
| LibreOffice | [Selected Writer, Calc and PDF operations](crates/driver-libreoffice/README.md) |
| Figma | [Plugin API integration](crates/driver-figma/README.md) |
| OBS Studio | [WebSocket integration](crates/driver-obs/README.md) |
| Motion Canvas and MLT | [Motion design](docs/motion-canvas/INTEGRATION.md) · [Video rendering](crates/driver-mlt-video/README.md) |
| KiCad | [Curated IPC integration](integrations/kicad-driver/README.md) |
| Faust and Ardour | [Audio synthesis](crates/driver-faust-audio/README.md) · [Managed audio sessions](crates/driver-ardour-audio/README.md) |

[Platform requirements →](docs/platforms.md) · [Verified coverage and limits →](docs/compatibility.md)

## How it works

**Typed operations for real software.** An agent that edits a real scene or document should not be trusted on
its own word, so Semwright is built around three ideas:

- **Typed operations.** Agents call named, schema-checked operations on application objects (a Blender
  material, a Godot node, a Figma frame) instead of free-form scripts. Semwright prefers application
  APIs, with semantic desktop interfaces and explicit input/capture fallbacks where needed. Discovering
  an operation does not grant permission to run it.
- **Know the consequences.** Every operation has a risk class, a dry run and an approval check before
  it runs; agent, CLI and application requests share the same permissions, and an agent cannot approve
  its own sensitive request. Where a driver can plan a change (today the governed Blender route),
  Semwright reports the changes it would make and what it could not reproduce, with their effects on
  other objects and what it could not check, before anything is applied.
- **Independent verification.** Operations that declare a readback compare the application's state with
  what was requested, using evidence from the application rather than the agent's report. Where there is
  no readback, the result is reported as unknown, never as success.

An operation follows this path:

```mermaid
flowchart LR
  Request["Requested operation"] --> Gate{"Authorized?"}
  Gate -->|No| Stop["Refuse or request approval"]
  Gate -->|Yes| Run["Run the scoped operation"]
  Run --> Result["Return observations and evidence"]
```

Observations describe the available evidence; they do not automatically prove that every intended change succeeded. [Read how it works →](docs/architecture.md)

## Build an integration

| What you want to connect | Start here |
| --- | --- |
| An application that owns its model, storage and transactions | [Native application SDK](docs/native-sdk/README.md) |
| An application API or persistent session | [Application Driver SDK](docs/drivers.md) |
| A narrow external command | [Plugin SDK](docs/plugins.md) |
| An agent or existing MCP server | [CLI](docs/commands.md) · [MCP](docs/mcp.md) · [Governed MCP federation](docs/mcp-federation.md) |

The Native SDK builds on the Driver SDK and lets the application remain the source of truth for its own state. Integrations use the same permissions and audit path as the core runtime.

For reusable procedures and project state, see [Recipes](docs/recipes.md), [Project Graph](docs/project-graph/INTEGRATION.md) and [Effects](docs/effects/INTEGRATION.md).

## Security and limits

Setup starts with read-only permissions. Editing applications and other sensitive actions require explicit authority; an agent cannot approve its own sensitive request.

Semwright limits what goes through Semwright. It is not a sandbox for the agent: a shell, a script or another
MCP server under your account is outside it.

The release's hosted package tests do not certify every interactive desktop or application version. macOS signing/notarization, physical Hyprland certification and unlocked Windows desktop certification have separate limits. See the [release notes](https://github.com/seradotcom/semwright/releases/latest) for the published version's evidence and limits.

[Security policy and private reporting](SECURITY.md) · [Permissions](docs/permissions.md) · [Threat model](docs/security.md) · [Verification records](VERIFY.md)

## Contribute

For source builds and the synthetic-desktop smoke test, start with [development](docs/development.md). The [installation reference](docs/installation.md#development-quickstart) includes the commands and prerequisites.

[Contributing](CONTRIBUTING.md) · [Support](SUPPORT.md) · [Changelog](CHANGELOG.md) · [Documentation](https://semwright.com/docs/)

## License

The original core source is **MIT OR Apache-2.0**. The isolated `integrations/kicad-driver` subtree is **GPL-3.0-or-later**, with its own notices. See [licenses and notices](NOTICE) and [governance](GOVERNANCE.md).
