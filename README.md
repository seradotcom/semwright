<h1 align="center"><img src="./docs/assets/semwright-mark.svg" alt="" width="44" height="44" />&nbsp;semwright</h1>

<p align="center">
  <strong>Typed operations for real software.</strong>
</p>

<p align="center">
  Know what a change will do before it runs, and verify it after.<br />
  Semwright connects MCP-compatible agents to desktop and professional applications through typed operations,<br />
  shows the consequences of a change first, and checks the result against the application itself.
</p>

<p align="center">
  <a href="./LICENSE-MIT"><img alt="License: MIT OR Apache-2.0" src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-234ea2"></a>
  <a href="./Cargo.toml"><img alt="Rust" src="https://img.shields.io/badge/Rust-runtime-000000?logo=rust&logoColor=white"></a>
  <a href="./docs/installation.md"><img alt="Native bundles: Linux, macOS, Windows" src="https://img.shields.io/badge/native%20bundles-Linux%20%7C%20macOS%20%7C%20Windows-234ea2"></a>
  <a href="./docs/mcp.md"><img alt="MCP frontend" src="https://img.shields.io/badge/MCP-frontend-6f42c1"></a>
  <a href="https://github.com/seradotcom/semwright/releases/tag/v1.1.0"><img alt="Version: 1.1.0" src="https://img.shields.io/badge/version-1.1.0-234ea2"></a>
  <a href="./VERIFY.md"><img alt="Verification documented" src="https://img.shields.io/badge/verification-documented-2ea44f"></a>
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> ·
  <a href="#why-not-use-blender-mcp-directly"><strong>Why not Blender MCP directly?</strong></a> ·
  <a href="#mcp-and-semwright"><strong>MCP and Semwright</strong></a> ·
  <a href="https://semwright.com/docs/"><strong>Documentation</strong></a> ·
  <a href="#choose-an-application"><strong>Applications</strong></a> ·
  <a href="#build-an-integration"><strong>Build an integration</strong></a>
</p>

## See it in action

One prompt updates an aircraft's materials in **Blender**, renders a camera shot, creates titles in **Motion Canvas**, and assembles the video with audio through **MLT**.

[![Watch the 60-second Semwright demo.](docs/assets/semwright-demo-60s-poster.webp)](https://github.com/seradotcom/semwright/releases/download/v1.0.0/semwright-demo-60s-audio-r03.mp4)

[**Watch the demo →**](https://github.com/seradotcom/semwright/releases/download/v1.0.0/semwright-demo-60s-audio-r03.mp4)

Recorded in one take using an existing aircraft project. Waiting periods are accelerated; final playback runs at normal speed. The workflow produces a video and an editable timeline.

The recorded workflow, simplified:

```mermaid
flowchart LR
  Blender["Blender: materials and camera"] --> Shot["Rendered shot"]
  Shot --> MLT["MLT: assemble video"]
  Motion["Motion Canvas: titles"] --> MLT
  Audio["Audio"] --> MLT
  MLT --> Output["Video and editable timeline"]
```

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

## Why Semwright?

Semwright is an open runtime that runs locally between your agent and your software. An agent that
edits a real scene or document should not be trusted on its own word, so Semwright is built around
three ideas:

- **Typed operations.** Agents call named, schema-checked operations on application objects (a Blender
  material, a Godot node, a Figma frame) instead of free-form scripts. Semwright prefers application
  APIs, with semantic desktop interfaces and explicit input/capture fallbacks where needed. Discovering
  an operation does not grant permission to run it.
- **Know the consequences.** Every operation has a risk class, a dry run and an approval check before
  it runs; agent, CLI and application requests share the same permissions, and an agent cannot approve
  its own sensitive request. Where a driver can plan a change (today the governed Blender route),
  Semwright reports which objects and properties it will touch and what it cannot explain, before
  anything is applied.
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

## You stay in control

- **Approvals in Semwright's own window.** Sensitive actions ask you on a card on Windows and Linux, and in
  a simple system window on macOS. The agent cannot approve, and its MCP client can only decline.
  [Approvals →](docs/permissions.md)
- **Permissions per project.** Decide once which applications and kinds of change a project folder allows,
  asks about or denies, and review or revoke it later.
  [Project permissions →](docs/permissions.md#project-permissions)
- **Only its part of a document.** Give a task a Blender collection, some LibreOffice cells or a Godot node;
  a change that reaches anything else asks you first.
  [Parts →](docs/permissions.md#giving-a-task-part-of-a-document)
- **Pause and stop.** On Windows and Linux an icon pauses the agent or stops all its work, and desktop
  control waits while you type or click. [How it works →](docs/permissions.md#the-approval-card-windows-and-linux)
- **Your files.** Semwright's file commands ask before they replace a file that the session did not write. In
  its own Blender it keeps a [copy of unsaved work](crates/driver-blender/README.md#copies-of-unsaved-work)
  when a session ends, and refuses new files while the disk has less than 2 GB free.
- **Work while you are away.** An [unattended run](docs/unattended.md) has limits you set, never adds
  permissions, and leaves a report with what still needs you.

These limits cover what goes through Semwright. An agent that also has a shell under your account can act
outside it.

## Why not use Blender MCP directly?

Blender MCP servers usually run Python you have to trust line by line: approving the tool approves the
code, not its effect. Semwright can put that same tool behind a governed path:

1. **Propose.** The script runs on a shadow copy of your `.blend`, never on the real file.
2. **See the consequences.** The Blender driver turns the result into typed changes and lists the
   opaque residue it could not explain.
3. **Apply.** Only the typed changes you approve are replayed, and only if the real file still matches
   the version the plan started from.
4. **Verify.** The file is saved only when the result matches the planned state, and is read back.

If you want the result exactly as the script left it, unexplained parts included, adopting the whole file is
a separate step that always asks you.

[Governed code tools →](docs/mcp-federation.md#governed-code-tools)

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

Already have an MCP server? Semwright can put it behind the same permission and audit path. `semwright mcp connect <url>` adds a server that is reached by URL, `semwright mcp import` finds the ones your AI apps already use, and a local stdio server can be configured by its owner. [Governed MCP federation →](docs/mcp-federation.md) · [MCP connection guide →](docs/mcp.md)

## Choose an application

These integrations expose selected operations. Coverage varies by application, version, platform and environment; a listed driver does not imply full application support.

| Application | Integration guide |
| --- | --- |
| Blender | [First task](docs/blender.md) · [Scene authoring and export](crates/driver-blender/README.md) |
| Godot | [Connect a project](docs/godot.md) · [Editor and project operations](crates/driver-godot/README.md) |
| Chromium | [Browser operations through CDP](adapters/chromium/README.md) |
| LibreOffice | [Selected Writer, Calc and PDF operations](crates/driver-libreoffice/README.md) |
| Figma | [Plugin API integration](crates/driver-figma/README.md) |
| OBS Studio | [WebSocket integration](crates/driver-obs/README.md) |
| Motion Canvas and MLT | [Motion design](docs/motion-canvas/INTEGRATION.md) · [Video rendering](crates/driver-mlt-video/README.md) |
| KiCad | [Curated IPC integration](integrations/kicad-driver/README.md) |
| Faust and Ardour | [Audio synthesis](crates/driver-faust-audio/README.md) · [Managed audio sessions](crates/driver-ardour-audio/README.md) |

[Platform requirements →](docs/platforms.md) · [Verified coverage and limits →](docs/compatibility.md)

## Build an integration

| What you want to connect | Start here |
| --- | --- |
| An application that owns its model, storage and transactions | [Native application SDK](docs/native-sdk/README.md) |
| An application API or persistent session | [Application Driver SDK](docs/drivers.md) |
| A narrow external command | [Plugin SDK](docs/plugins.md) |
| An agent or existing MCP server | [CLI](docs/commands.md) · [MCP](docs/mcp.md) · [Governed MCP federation](docs/mcp-federation.md) |

The Native SDK builds on the Driver SDK and lets the application remain the source of truth for its own state. Integrations use the same permissions and audit path as the core runtime.

For reusable procedures and project state, see [Recipes](docs/recipes.md), [Project Graph](docs/project-graph/INTEGRATION.md) and [Effects](docs/effects/INTEGRATION.md).

## Security and verification

Setup starts with read-only permissions. Editing applications and other sensitive actions require explicit authority; an agent cannot approve its own sensitive request.

The release's hosted package tests do not certify every interactive desktop or application version. macOS signing/notarization, physical Hyprland certification and unlocked Windows desktop certification have separate limits. See the [release notes](https://github.com/seradotcom/semwright/releases/latest) for the published version's evidence and limits.

[Security policy and private reporting](SECURITY.md) · [Permissions](docs/permissions.md) · [Threat model](docs/security.md) · [Verification records](VERIFY.md)

## Contribute

For source builds and the synthetic-desktop smoke test, start with [development](docs/development.md). The [installation reference](docs/installation.md#development-quickstart) includes the commands and prerequisites.

[Contributing](CONTRIBUTING.md) · [Support](SUPPORT.md) · [Changelog](CHANGELOG.md) · [Documentation](https://semwright.com/docs/)

## License

The original core source is **MIT OR Apache-2.0**. The isolated `integrations/kicad-driver` subtree is **GPL-3.0-or-later**, with its own notices. See [licenses and notices](NOTICE) and [governance](GOVERNANCE.md).
