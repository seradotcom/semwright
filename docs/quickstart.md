# Quick start

Semwright's native bundle installs the **core runtime as one matched version**. You do not need separate downloads for the CLI, daemon, MCP frontend, or terminal inspector.

The portable bundle contains:

| Command | Purpose |
| --- | --- |
| `semwright` | CLI and first-run setup |
| `semwrightd` | local broker/daemon |
| `semwright-mcp` | MCP frontend for compatible agent clients |
| `semwright-inspect` | read-only terminal UI / inspector |
| `semwright-sandbox` | platform isolation helper or fail-closed compatibility sentinel |
| `semwright-godot-driver` | Godot driver, used by `semwright godot connect` |
| `semwright-blender-driver`, `semwright-blender-session-runner` | Blender driver, used by `semwright blender connect` |

Application integrations have their own runtime requirements and evidence. Third-party applications, optional driver packages, and models are **not** silently downloaded by core setup.

> Download the matching bundle and `SHA256SUMS` from [Semwright v1.1.0](https://github.com/seradotcom/semwright/releases/tag/v1.1.0). Verify the checksum before extracting a bundle.

## Fastest path: one command

```sh
curl -fsSL https://semwright.com/install.sh | sh
```

```powershell
irm https://semwright.com/install.ps1 | iex
```

This checks the download's integrity, installs, runs setup and connects the AI apps it finds. Restart the app and you are
done: the connection starts the broker on demand. Claude Desktop users can instead double-click the
`.mcpb` file from the release. See [one-command install](installation.md#one-command-install) for
exactly what it does. The steps below are the manual path.

## 1. Install and run safe setup

### Linux portable bundle

After extracting the matching `x86_64` or `aarch64` archive:

```sh
./install.sh
"$HOME/.local/share/semwright/bin/semwright" setup
```

On Debian/Ubuntu, the `.deb` is an alternative:

```sh
sudo apt install ./semwright_1.1.0_amd64.deb
semwright setup
```

Use the arm64 package on aarch64.

### Windows

After extracting the matching x86_64 or ARM64 ZIP:

```powershell
.\Install-Semwright.ps1
& "$env:LOCALAPPDATA\Programs\Semwright\bin\semwright.exe" setup
```

The installer is per-user and does not edit PATH, registry, services, or Windows security settings.

### macOS

After extracting the Apple Silicon (`arm64`) or Intel (`x86_64`) archive:

```sh
./install.sh
"$HOME/.local/share/semwright/bin/semwright" setup
```

The portable archive is unsigned/unnotarized until signing infrastructure is explicitly established; the helpers never disable Gatekeeper, SIP, or TCC.

`semwright setup` is deliberately safe and repeatable. It creates only a private observe-only config when missing and a ready-to-copy MCP client snippet. It preserves existing files and does **not** start a service, grant desktop/application permissions, approve sensitive actions, or edit a third-party MCP client.

Use `--dry-run --json setup` first if you want to inspect the paths without writing anything.

## 2. Start the broker and verify it

`semwright setup` prints the exact commands for your installation. With the default portable prefix:

### Linux

```sh
"$HOME/.local/share/semwright/bin/semwrightd" \
  --config "$HOME/.config/semwright/daemon.toml"
```

In another terminal:

```sh
"$HOME/.local/share/semwright/bin/semwright" --json doctor
"$HOME/.local/share/semwright/bin/semwright-inspect"
```

### Windows

```powershell
& "$env:LOCALAPPDATA\Programs\Semwright\bin\semwrightd.exe" `
  --config "$env:APPDATA\Semwright\config\daemon.toml"
```

In another terminal:

```powershell
& "$env:LOCALAPPDATA\Programs\Semwright\bin\semwright.exe" --json doctor
& "$env:LOCALAPPDATA\Programs\Semwright\bin\semwright-inspect.exe"
```

### macOS

```sh
"$HOME/.local/share/semwright/bin/semwrightd" \
  --config "$HOME/Library/Application Support/Semwright/config/daemon.toml"
```

In another terminal:

```sh
"$HOME/.local/share/semwright/bin/semwright" --json doctor
"$HOME/.local/share/semwright/bin/semwright-inspect"
```

Start with the observe-only policy. Live desktop/application access may require explicit OS consent or Semwright grants; setup never fabricates those approvals.

A broker started this way has nowhere to ask you, so actions that need an approval are refused. Add
`--approval-dialog` to get Semwright's approval window. A broker started by your AI app already uses it.
See [permissions](permissions.md).

## 3. Connect an agent through MCP

Setup creates `mcp-client.json` with the exact installed `semwright-mcp` path:

| Platform | Generated snippet |
| --- | --- |
| Linux | `~/.config/semwright/mcp-client.json` |
| Windows | `%APPDATA%\Semwright\config\mcp-client.json` |
| macOS | `~/Library/Application Support/Semwright/config/mcp-client.json` |

Run `semwright connect --detected` to add it for you, or copy the entry into the MCP client you choose. With `--start-broker` (included in the generated entry) the MCP frontend starts the broker on demand with this config; it never broadens policy.

## 4. First real task: Blender

If you have Blender 4.2 or newer, one flow takes you from installation to a verified scene saved
in a project folder you choose. It works the same on Windows, macOS and Linux:

```sh
semwright blender detect
semwright blender install-addon
semwright blender setup --workspace <project folder>
semwrightd --config <path to daemon.toml> --approval-dialog   # restart the broker in a terminal
semwright blender launch
semwright blender first-task
```

`detect` finds your Blender, `install-addon` copies the built-in add-on into Blender's user add-on
folder, `setup` grants that one folder to the broker, `launch` opens Blender with the add-on enabled
for that session, and `first-task` adds a cube with a material, saves a new copy and checks it. It needs no
approval: it never opens a file over your scene or replaces a file. Add `--dry-run` to see what a command
would do, and `--json` for a machine-readable result. Details: [Blender](blender.md).

## 5. A Godot project you already have

```sh
semwright godot connect <project folder>
```

It says what agents will be able to do and waits for your yes. Then it installs the add-on in the
project, pairs and opens the editor, and shows how much of the project Semwright understands without
changing it. `semwright godot disconnect <project folder>` gives the project back as it was.
Details: [Godot](godot.md).

## What should I install?

For normal use, install the **one native Semwright core bundle** for your OS and architecture. Splitting CLI/TUI/MCP into separately versioned downloads would create avoidable version-skew and support problems.

Use whichever interface you need after installation:

- terminal automation: `semwright`;
- agent integration: `semwright-mcp`;
- visual terminal inspection: `semwright-inspect`.

Then add only the application integrations you actually need. See [drivers](drivers.md) and the individual application guides for prerequisites, native runtime requirements, and current support.

If you are developing an application that should expose Semwright cooperation while keeping its
own database/model/transaction boundary, start with the [Native SDK](native-sdk/README.md) rather
than inventing a custom broker or persistence layer. It is a developer integration surface; normal
users do not install a second Native SDK runtime alongside the core bundle.

## Remove or upgrade

Portable installs include a reversible uninstaller. Normal upgrades are intentionally conservative: stop the broker, uninstall the unchanged receipt-owned files, install the new bundle, then rerun `semwright setup`. Existing owner configuration is preserved and setup does not overwrite it.

For exact commands, checksum rules, `.deb` installation, custom prefixes, source builds, and security boundaries, continue with the full [installation guide](installation.md).
