# Build, install, start and uninstall

Want the shortest path? Start with the **[three-step quick start](quickstart.md)**. This page is the
complete reference for package selection, checksums, custom prefixes, source builds and removal.

## One-command install

```sh
# Linux and macOS
curl -fsSL https://semwright.com/install.sh | sh
```

```powershell
# Windows PowerShell (normal, not elevated)
irm https://semwright.com/install.ps1 | iex
```

Read the script first if you prefer ([install.sh](https://semwright.com/install.sh),
[install.ps1](https://semwright.com/install.ps1); the same files are attached to each release and
listed in its `SHA256SUMS`). It is short and does only this, in order:

1. picks the release bundle for your OS and CPU from GitHub Releases (`SEMWRIGHT_VERSION` pins one);
2. downloads `SHA256SUMS` and the bundle and **stops before extracting** if the hash differs. Both
   come from the same release, so this is an integrity check (it catches a damaged or truncated
   download), not proof of publisher identity;
3. runs the bundle's own receipt-checked installer into `~/.local/share/semwright` (Linux, macOS)
   or `%LOCALAPPDATA%\Programs\Semwright` (Windows). Program files stay apart from the folders where
   the broker keeps its state and configuration. An existing install is upgraded only through its own
   uninstaller, which refuses if any installed file changed. An install left by an earlier version
   in `%LOCALAPPDATA%\Semwright` or `~/Library/Application Support/Semwright` is removed the same way
   once your AI apps point at the new location; its configuration and history are kept;
4. runs `semwright setup`, which creates the observe-only config only when none exists;
5. runs `semwright connect --detected` (skip with `SEMWRIGHT_NO_CONNECT=1`).

It never uses sudo or administrator rights, never edits PATH, shell profiles, the registry or
services, and never changes the PowerShell execution policy. If your execution policy blocks the
bundled installer script, the installer stops and tells you; it does not bypass it.

### Connect AI apps: `semwright connect`

`semwright connect` lists supported clients and whether each was found. `semwright connect
claude-desktop cursor` (or `--detected`) adds one `semwright` entry that runs the installed
`semwright-mcp --start-broker`. It is an explicit owner command that agents cannot call. It:

- edits only the `semwright` entry and keeps every other server and setting;
- writes a timestamped `*.semwright-backup-*` copy before changing an existing file, then replaces the
  file atomically;
- refuses symlinked files and files that are not plain JSON (for example JSONC with comments);
- supports `--dry-run`, `--remove` and `--print` (show the entry to paste by hand).

| Client | File |
| --- | --- |
| `claude-desktop` | `Claude/claude_desktop_config.json` in the app config directory |
| `claude-code` | `~/.claude.json` (user scope) |
| `cursor` | `~/.cursor/mcp.json` |
| `vscode` | `Code/User/mcp.json` in the app config directory |
| `windsurf` | `~/.codeium/windsurf/mcp_config.json` |
| `codex` | `~/.codex/config.toml` (`[mcp_servers.semwright]`) |
| `gemini` | `~/.gemini/settings.json` |

### Broker on demand

With `--start-broker`, `semwright-mcp` starts the sibling `semwrightd` when no broker answers. It
asks the sibling `semwright setup` for the exact broker command, accepts only the sibling daemon with
`--config <absolute path>`, and starts it detached so it is shared by later sessions. Your existing
`daemon.toml` is used unchanged. Actions that need an approval ask in Semwright's own window on your
desktop; without a graphical session they are refused. See [permissions](permissions.md). Broker
output goes to `broker-autostart.log` in the private runtime directory. When the broker does not start, the client
gets its reason and the full path of that file. A socket left by a crashed broker is removed
only when it is owned by you, sits in your private (0700) runtime directory and refuses connections;
anything else is reported, not replaced. Without the flag, `semwright-mcp` behaves as before.

### Claude Desktop bundle (`.mcpb`)

`scripts/release/build_mcpb.py --bundle-dir <verified portable bundle> --platform darwin|win32|linux`
produces `semwright-<version>-<system>.mcpb`: the checksum-verified bundle under `server/`, with
Claude Desktop pointed at `server/bin/semwright-mcp --start-broker`. Double-clicking it installs
Semwright in Claude Desktop with no terminal step.

## Install a release bundle

The normal installation path is the [Semwright v1.1.0 public release](https://github.com/seradotcom/semwright/releases/tag/v1.1.0):
download the matching bundle and `SHA256SUMS`, verify, install, run `semwright setup`, then copy the
printed MCP configuration into your client. No Rust build is required.

Each release's notes state its verification evidence and limits, including the status of
independent security review.
Build from source below remains a secondary contributor path.

| Platform | Architecture | Public package |
| --- | --- | --- |
| Linux | x86_64 | [tar.gz](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-x86_64.tar.gz) · [amd64 deb](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright_1.1.0_amd64.deb) |
| Linux | aarch64 | [tar.gz](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-aarch64.tar.gz) · [arm64 deb](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright_1.1.0_arm64.deb) |
| macOS | Intel x86_64 | [tar.gz](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-macos-x86_64.tar.gz) |
| macOS | Apple Silicon arm64 | [tar.gz](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-macos-arm64.tar.gz) |
| Windows | x86_64 | [zip](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-windows-x86_64.zip) |
| Windows | ARM64 | [zip](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-windows-arm64.zip) |

[Download SHA256SUMS](https://github.com/seradotcom/semwright/releases/download/v1.1.0/SHA256SUMS).

Claude Desktop bundles, built from the packages above:
[macOS Apple Silicon](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-macos-arm64.mcpb) ·
[macOS Intel](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-macos-x86_64.mcpb) ·
[Windows x86_64](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-windows-x86_64.mcpb) ·
[Windows ARM64](https://github.com/seradotcom/semwright/releases/download/v1.1.0/semwright-1.1.0-windows-arm64.mcpb).

Each portable bundle contains all five commands (`semwright`, `semwrightd`, `semwright-mcp`,
`semwright-inspect`, `semwright-sandbox`), the drivers that
[`semwright godot connect`](godot.md) and [`semwright blender connect`](blender.md#connect-a-folder)
use, required packaged macOS native libraries where applicable,
licenses, install/support/security notes, an observe-only example, complete internal checksums and
install/uninstall helpers. Third-party applications, other application drivers, models and user
data are not bundled or automatically installed. Native system dependencies still apply; a portable
archive is not a fully static operating-system image.

Verify the archive against its external checksum record before extraction, then inspect the included
helpers. The installer verifies every internal checksum before copying files. Hashes establish
matching bytes, not publisher identity or safety of an untrusted installer. Stop rather than bypass
an operating-system or organization security policy.

### Linux — x86_64 or aarch64

Choose the matching architecture; the examples below use 1.1.0:

```sh
sha256sum semwright-1.1.0-x86_64.tar.gz
# Compare with the matching entry in the external SHA256SUMS.
tar -xzf semwright-1.1.0-x86_64.tar.gz
cd semwright-1.1.0-x86_64
./install.sh
"$HOME/.local/share/semwright/bin/semwright" setup
```

The default prefix is `$HOME/.local/share/semwright`; an optional
`./install.sh --prefix "$HOME/path/to/new-semwright"` selects another new directory under HOME.
Do not use sudo for the portable installer. The archive targets the native Ubuntu 24.04 build
baseline; other Linux distributions/library versions require separate compatibility validation.

On compatible Debian/Ubuntu systems, the matching `.deb` is an alternative:

```sh
sudo apt install ./semwright_1.1.0_amd64.deb
semwright --help
# Later, to remove the package:
sudo apt remove semwright
```

Use `_arm64.deb` on aarch64. The package manager handles the system-wide `/usr/bin` installation;
it does not enable a service or give the daemon root authority. Never run the daemon as root.

### Windows — x86_64 or ARM64

Check the ZIP's SHA-256 against the matching external manifest entry, then extract it:

```powershell
Get-FileHash .\semwright-1.1.0-windows-x86_64.zip -Algorithm SHA256
Expand-Archive .\semwright-1.1.0-windows-x86_64.zip -DestinationPath .\semwright-release
Set-Location .\semwright-release\semwright-1.1.0-windows-x86_64
.\Install-Semwright.ps1
& "$env:LOCALAPPDATA\Programs\Semwright\bin\semwright.exe" setup
```

Use the `windows-arm64` ZIP for ARM64. Installation defaults to `%LOCALAPPDATA%\Programs\Semwright`,
requires no administrator rights, and accepts `-Prefix` for another new directory under your user
profile. It never edits PATH, registry, services or security settings. These are unsigned portable
ZIPs, not MSI/MSIX or Authenticode-signed applications. SmartScreen and script execution policy are
not bypassed. Where unsigned scripts are prohibited, stop and use an organization-approved
evaluation/distribution method. No reputation or signing claim is made.

### macOS — Apple Silicon or Intel

Use `macos-arm64` for Apple Silicon and `macos-x86_64` for Intel:

```sh
shasum -a 256 semwright-1.1.0-macos-arm64.tar.gz
# Compare with the matching entry in the external SHA256SUMS.
tar -xzf semwright-1.1.0-macos-arm64.tar.gz
cd semwright-1.1.0-macos-arm64
./install.sh
"$HOME/.local/share/semwright/bin/semwright" setup
```

The default prefix is `$HOME/.local/share/semwright`; `--prefix` selects another new
directory under HOME. Native runtime libraries remain beside the commands in the packaged layout.
These are unsigned/unnotarized archives, not notarized apps or TCC-certified deployments. Helpers do
not remove quarantine, disable Gatekeeper/SIP, change TCC databases or grant consent.

### Safe first-time setup

After any portable install, run the installed `semwright setup` command. It performs only local,
non-authorizing onboarding:

- creates the platform-native private config directory when missing;
- creates `daemon.toml` with the `observe` policy only when that file does not already exist;
- creates a ready-to-copy `mcp-client.json` snippet pointing at the exact sibling `semwright-mcp`;
- reports whether CLI, daemon, MCP and TUI binaries are present beside the running CLI;
- prints the broker, doctor and TUI next steps for the current installation.

The command is intentionally idempotent and **never overwrites** existing config/snippet files. Use
`semwright --dry-run --json setup` to inspect the proposed paths without writing anything.

Normal setup requires the daemon, MCP server, inspector and sandbox executables beside the CLI. If
any are missing, it identifies them and stops before writing configuration. Dry-run still reports
the missing components without creating files. This presence check does not verify binary identity.

To select a different configuration location, use `semwright setup --config-dir <absolute-path>`.
The selected directory must already exist and be owner-private; setup refuses symbolic-link or
reparse-point ancestors and does not change the directory's existing permissions. On Windows it
also checks directory ancestry and existing setup files before writing. Dry-run may show a proposed
nonexistent path without creating it. This option selects configuration only: it does not move broker
state or session tickets, so it is not by itself an all-on-one-volume runtime profile.

On Windows, the daemon reads owner configuration and referenced driver or plugin manifests only
from private, non-reparse directories and single-link files with trusted owner and ACLs. The
verified file is read through the same handle; a public or writable-by-others owner file is
refused rather than silently changing its ACL. Keep these files in an owner-private location.
The one exception is Semwright's own `%APPDATA%\Semwright\config`: it is closed to everyone but the
owner and the system when no other account could have changed it, because `AppData` may let other
programs' accounts read.
A folder above them is refused too when another account, or a group of apps, can change it. The
access that Windows records for one installed app package, as some desktop apps add to `AppData`, is
accepted there and on installed programs, because it admits no other account. Programs are still
compared with their pinned digest. It is not accepted on the private folder or the files.
An application that Semwright starts where it is installed, such as a browser under `AppData`, has its
digest checked just before the start. The files next to it are not checked, and that app can change
them, as it can change any other program there.

On Windows, an owner can select the broker's data root by setting `SEMWRIGHT_DATA_DIR` to an
existing absolute owner-private directory before starting Semwright. Runtime, state, config and
cache are separate children of that root. Existing child directories must already be private;
Semwright refuses unsafe roots or children rather than changing their ACLs or falling back to
Known Folders. For new children Semwright requests protected owner/SYSTEM ACLs at creation and
validates them before use. All related processes must receive the same setting.
`semwright config paths` initializes and reports the selected children. `setup` selects the root's
`config` child unless `--config-dir` is supplied, and includes the selected root in newly generated
MCP snippets. Existing snippets are never overwritten; check their environment before copying them.
When a snippet already exists, setup reports `requires_environment_review` and prompts you to
verify `SEMWRIGHT_DATA_DIR`; it does not validate or modify that snippet. Dry-run does not create
children. This setting does not relocate Windows AppContainer profile TEMP or establish
persistent-session or peer-attestation guarantees.

Windows broker connections require a live process handle supplied to the client by a trusted
launcher. A PID or a handle value copied from another process is not sufficient. The optional
`scripts/windows/launch-mcp-with-broker.py` helper forwards an already-provided broker handle to
`semwright-mcp` without consuming MCP stdio or starting a broker. It requires Python on Windows
and an upstream trusted supervisor that owns and passes the actual process handle; it does not
establish executable provenance or provide that supervisor. Clients without the handoff fail closed.

An optional source-tree helper, `scripts/windows/supervise-mcp-broker.py`, can start one explicitly
selected broker and hand its process handle to the MCP helper. It requires Python, an existing
private `SEMWRIGHT_DATA_DIR`, explicit trusted executable paths and an explicit local pipe name.
It refuses a pipe that already exists and serializes cooperating supervisors for that name; it
does not attach to or stop a pre-existing broker. Windows daemons reserve their first pipe instance
before initializing their data and retain it through startup. Older or unrelated binaries need not
follow that ordering, and the supervisor lock is not a universal single-instance guarantee. The
helper owns the broker and its descendants for its lifetime; stopping them does not roll back any
dispatched effect.
These helpers are not yet integrated into the portable package or an installed client profile.

The daemon rejects filesystem grants that overlap the selected data root, including its ancestors
and descendants, using canonical path comparisons. Keep project grants in a separate directory;
equivalence through drive remapping or mapped-network aliases is not qualified by this check.

It does not edit PATH, install/start a service, modify Claude/ChatGPT/Codex/other MCP clients, grant
broker policy, change TCC/portal settings, or approve sensitive operations. Those boundaries remain
explicit owner/OS actions. This keeps one simple setup command without turning onboarding into an
authority escalation.

### Removal and upgrades

Use the installed helper, or the extracted helper with the same explicit prefix:

```sh
# Linux and macOS default:
"$HOME/.local/share/semwright/uninstall.sh"
```

```powershell
# Windows default:
& "$env:LOCALAPPDATA\Programs\Semwright\Uninstall-Semwright.ps1"
```

Stop any broker you started before uninstalling. Installation refuses every existing destination,
including an older install. The uninstaller validates all recorded files before deleting any;
changed, missing or redirected managed files cause refusal. It removes only unchanged receipt-owned
files, retains unknown files and never recursively deletes a user directory. Review a refused
removal rather than overriding it; normal upgrades use clean removal followed by a new installation.
External configuration, audit data, projects, application add-ons and consent remain untouched.

No helper changes PATH. Invoke installed absolute paths, or explicitly add the installed `bin`
directory to your own shell session. The installer prints the exact installed `semwright setup`
command, so first use does not depend on PATH. No daemon starts automatically. Setup creates the
private observe-only config when missing; an existing config is never replaced. Review
[permissions](permissions.md) before a live run and use an ordinary graphical-session user.
Installation/setup checks are not physical desktop or security certification.

## Prerequisites

The source quickstart targets **Ubuntu 24.04, x86_64**. Other platforms have separate
[host and evidence requirements](platforms.md). Use a disposable account, VM or hosted CI runner.
Compilation needs considerably more storage than a source checkout.

Install Git, Bash, a C/C++ build environment, pkg-config, Clang and PipeWire development headers.
On Ubuntu, an administrator can run:

```sh
sudo apt-get update
sudo apt-get install --no-install-recommends -y git build-essential pkg-config clang libpipewire-0.3-dev
```

Install Rust through its official distribution and make Cargo available in your shell.
`rust-toolchain.toml` pins **1.98.1**, including rustfmt and Clippy; the declared workspace MSRV is
**1.89**. Network access is needed for an empty dependency cache. Preserve `Cargo.lock` and use
`--locked`; do not regenerate it to get past a failed build. Never run the daemon as root.

## Development quickstart

Use a new directory, not a checkout containing work to preserve:

```sh
git clone https://github.com/seradotcom/semwright.git semwright
cd semwright
cargo build --locked -p semwright-daemon -p semwright-cli --bins
BIN_DIR=target/debug ./scripts/dev/fake-smoke.sh
```

This follows the development checkout, not a published release. Reproduce an evidence record by
checking out the source SHA named in that record, not assuming older evidence certifies current code.
The smoke creates a private runtime, starts `semwrightd --fake`, connects to its explicit fake socket,
runs doctor, discovers a control and executes `recipes/fake-export.yaml`. The typed recipe asserts
one exact Export match and returns the observed changed result; audit metadata is printed, and the
script cleans up its process/runtime. Its desktop policy is used only in the synthetic backend,
not recommended for a real desktop. This requests no real desktop, credentials, camera or microphone.

Inspect the effect and audit output, not just process exit. A fake smoke is not live application
or security certification. See [verification](../VERIFY.md).

Do **not** run `scripts/dev/bootstrap.sh` on an ordinary checkout. It is for initial dependency
resolution when `Cargo.lock` is absent and intentionally refuses the committed lock. Do not remove
the lock to make bootstrap pass.

## Optional full source build and legacy Linux user install

The quickstart builds two binaries. The source installer expects all eight, so build in a suitable
environment with enough storage:

```sh
cargo build --locked --release \
  -p semwright-cli --bin semwright \
  -p semwright-daemon --bin semwrightd \
  -p semwright-mcp --bin semwright-mcp \
  -p semwright-tui --bin semwright-inspect \
  -p semwright-plugin-host --bin semwright-sandbox \
  -p semwright-driver-godot --bin semwright-godot-driver \
  -p semwright-driver-blender --bin semwright-blender-driver --bin semwright-blender-session-runner
python3 packaging/install/install.py --bin-dir target/release
```

This older Linux source installer writes to `$HOME/.local/bin`, refuses existing files, checks ELF
inputs and records hashes under `$HOME/.local/share/semwright-install`. It remains separate from the
new complete portable bundle prefix/receipt. It installs no service, model, application, policy or
portal grant. Add its binary directory to PATH explicitly. Do not mix the two removal mechanisms.

## Start a foreground broker

Before a live run, inspect the observe-only example and create a private configuration directory.
Copy the example to `$HOME/.config/semwright/daemon.toml` with mode `0600` only when that path does
not already exist. Do not overwrite another configuration. With your installed `bin` explicitly in
PATH, run as your normal user in the graphical login session:

```sh
semwrightd --config "$HOME/.config/semwright/daemon.toml"
# In a second terminal in the same login session:
semwright --json doctor
semwright ui snapshot --max-nodes 100
```

Started like this, the broker refuses every action that needs an approval. Observe access can reveal
application labels. Sensitive actions need human approval: either
the broker's desktop window (`--approval-dialog`, the default when `semwright-mcp` starts the
broker) or a separate foreground `--approval-console`; do not connect an agent to the operator
terminal. See [permissions](permissions.md).

## Optional user service

Only after the foreground path succeeds, review `packaging/systemd-user/semwright.service` in the
source repository. Its sample ExecStart targets the legacy `~/.local/bin`; for a portable install,
explicitly adjust it to that bundle's installed `bin/semwrightd` path. Install the unit only in your
own systemd-user configuration without replacing another unit, reload the user manager and explicitly
enable it. It is never a root service and has no approval console, so sensitive requests return
`ConsentRequired`. Stop it before starting another broker on the same endpoint. No service or
lingering setting is installed by default.

## Distribution and verification

The native package set is Linux x86_64/aarch64 tar.gz and amd64/arm64 deb, Windows x86_64/ARM64 ZIP,
and macOS arm64/x86_64 tar.gz: **six native jobs and eight package files**. Linux binaries are never
used as Windows/macOS payloads. Architecture, internal checksums, deterministic package assembly,
extraction, shipped-helper installation, `semwright setup` dry-run/creation/idempotence, installed
smoke, removal, cleanup, overwrite refusal and changed/unowned-file preservation are checked per
native job. Linux also exercises the actual deb package-manager lifecycle in disposable hosted CI.

`V1_DISTRIBUTION_MANIFEST.json` verifies the actual package hashes against all six exact-SHA native
certificates. Its `release_admission=false` is intentional. Reproducibility here covers repeated
assembly from the same binaries, not independent reproducibility of every compiler input/output.
The macOS/Windows sandbox command remains its documented fail-closed compatibility sentinel;
including that command is not a claim of identical cross-platform isolation functionality.

See [release policy](release-policy.md), [platforms](platforms.md) and the exact run/SHA record.
Green packaging does not imply physical Hyprland, unlocked-Windows, TCC, signing or independent
security acceptance. A tag cannot bypass public admission and an Actions artifact is not a release.

## Remove a legacy source-built Linux install

Stop and disable a user service you explicitly installed, remove only that unit and reload the
user manager. Then use the source installer's own manifest:

```sh
python3 packaging/install/uninstall.py
```

Only unchanged recorded binaries are removed. Changed binaries cause refusal. Configuration, audit,
projects, browser leftovers, portal grants and application add-ons remain for explicit review.
Do not delete an active socket to force shutdown.
