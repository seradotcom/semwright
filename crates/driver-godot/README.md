# Semwright Godot Driver

First-party semantic Godot 4.x integration built on an authenticated local EditorPlugin bridge plus a pinned Godot runner for validation, runtime tests and exports.

```text
agent
  -> Semwright broker / policy / audit
  -> sandboxed semwright-godot-driver
  -> Host-managed loopback proxy / private Unix socket
  -> authenticated WebSocket bridge
  -> Semwright Godot EditorPlugin
  -> official Godot editor / scene / resource APIs
```

The driver does not expose arbitrary GDScript evaluation, OS.execute, shell execution, coordinate automation or unrestricted object-method invocation.

## Status

The current catalog exposes **189 typed `driver.godot.*` capabilities** with operation-specific strict input/output schemas. Driver Protocol v3 negotiates cooperative cancellation, child events, progress, artifacts, health and broker-native reference validation. The production Rust driver has been exercised end-to-end against both an independent fake editor and Godot 4.7.2-stable and 4.8-stable.
The real acceptance harness creates a disposable Lab Room through the production driver with both 3D and 2D authoring subtrees. It writes resources and managed scripts, persists keyboard/mouse/gamepad InputMap actions, exercises typed 2D/3D navigation and physics, creates signals and animation keyframes, saves/reloads the scene, validates and runs it headlessly, exports a PCK artifact and verifies cancellation. It also verifies real Godot editor events crossing the child-event interface.

## Surface

The curated surface covers project/session inspection, scenes and nodes, project window/rendering/physics/layer settings, autoloads, InputMap, resources, managed GDScript, signals, assets/imports, export presets, localization, animations and recursive AnimationTree state-machine/BlendTree/BlendSpace graphs, TileMap/TileSet, GridMap/MeshLibrary, paths/curves, navigation, physics, audio, particles, rendering, UI/themes, skeletons, multiplayer scene-replication authoring, editor selection/state, bounded editor runs, semantic snapshot diff, validation, runtime tests, pack/build export and deterministic movie capture. A bounded generic substrate additionally exposes read-only ClassDB/project-class introspection, a broad typed Variant codec and provider-owned node/resource/scene refs with freshness validation; discovered methods are never dynamically invoked and refs are never executable handles.

`export.build` requires owner-installed Godot export templates. `movie.capture` requires an owner-configured `runner.display`: an X11 display such as `:99` for a direct Linux runner, or `windows` for a Host-managed runner on Windows, where Godot opens its window on the signed-in desktop from inside the driver sandbox. The driver deliberately refuses that path without one because Godot 4.7.2's dummy headless renderer can crash under `--write-movie`.

## Build and verification

```sh
cargo fmt --all -- --check
cargo test -p semwright-driver-godot --all-targets
cargo clippy -p semwright-driver-godot --all-targets --all-features -- -D warnings
cargo build -p semwright-driver-godot --bin semwright-godot-driver
```

Hosted native integration additionally downloads the pinned official Godot 4.7.2 and 4.8 Linux builds, checks their SHA-256, runs authenticated real-editor acceptance and runs the driver through the real Linux Driver Host sandbox.
## Pairing and project safety

Owner configuration assigns each project a 256-bit project identifier and a secret-file reference. In production the pairing material is delivered read-only under `/run/secrets`; inline secrets are accepted only in explicit development mode. The plugin sends a random nonce, the bridge returns a server challenge, and both sides authenticate the same bounded transcript with HMAC-SHA256 before a session is usable. Under Driver Host the driver listens on a private Unix socket and the Host exposes only the configured 127.0.0.1 port; direct acceptance mode retains a loopback TCP listener.

Short bridge losses enter a bounded reconnect grace period. The EditorPlugin keeps its logical session ID in process memory, reconnects with bounded exponential backoff, performs a fresh HMAC challenge and receives a fresh generation. During that grace window the driver does not report the session as active, but a bounded pending call may continue once the same logical session resumes. Cleanup is generation-scoped so an older socket cannot remove its replacement. Heartbeats retire half-open connections.

A full Godot Editor restart naturally loses the in-process session ID. No interactive re-pair is required because the owner-provided project credential is independent of the plugin process: the restarted plugin authenticates a fresh logical session automatically. The pinned real-Godot acceptance closes and relaunches Godot while keeping the driver alive, then executes the remaining semantic suite through the recovered session.

Opening/importing arbitrary Godot projects is a code-execution boundary: projects can contain `@tool` scripts, EditorPlugins, GDExtensions, custom importers and other executable content. Configure only owner-approved project roots and use disposable fixtures for untrusted projects.

Managed script writing rejects `@tool` and is path-confined to the configured project, but scripts remain project source code and execute when the owner later runs the project. Policy must continue to classify those capabilities accordingly.

## Installation

`semwright godot connect <project folder>` does all of this for a project you already have; see
[Godot](../../docs/godot.md). The rest of this section describes the parts for a setup by hand.

Driver Package v2 can carry the Rust driver together with the reviewed EditorPlugin companion tree:

```sh
semwright driver package create driver.manifest.json semwright-godot.swdp \
  --companion-list crates/driver-godot/companions.list
```

The companion list is checked against `integrations/godot/addons/semwright/` in tests. Package installation stores these files privately under the installed driver version's `companions/` subtree; it does **not** copy them into a Godot project or enable the plugin. Activation remains an explicit owner action: copy the reviewed `addons/semwright/` subtree into the target project's `res://addons/semwright/` and enable it in Godot.

Start from `driver.manifest.example.json`, pin the driver and Godot runtime digests, and provide owner grants for config/project/output, the pairing secret and the Godot runtime tool. Production config refers to those grants by logical mount/secret names rather than Linux, Windows or macOS installation paths. Driver Host exposes the editor bridge through loopback-only authority without granting ambient network access, materializes the named secret read-only and executes the digest-pinned Godot runtime through the platform runtime-tool boundary.

See [security](docs/SECURITY.md), [compatibility](docs/COMPATIBILITY.md), [capabilities](docs/CAPABILITIES.md), [completeness boundary](docs/COMPLETENESS.md), [semantic domains](docs/SEMANTIC_DOMAINS.md), and [SDK closeout](docs/SDK_GAPS.md).


On Windows the Host checks the Godot signature offline. The official Godot 4.7.2 executable does not embed its issuing certificate, so on a computer that has never verified it the Host refuses it with `0x800b010a`. Verify it once online, for example with `Get-AuthenticodeSignature`, and continue only if the result is `Valid`.

On Windows the `godot` tool contract must list `registry_read` and `window_creation` in `windows_lpac`. Without the last one Windows ends Godot when it opens its window for `movie.capture`. The permission belongs to the tool, not to movie capture: once it is listed, a project that Godot validates or tests can also open a window on the desktop, whatever `runner.display` says. If you do not use `movie.capture`, leave `window_creation` out. The `godot-export` tool needs only `registry_read`, to start Godot.

Host-managed semantic export requires a protocol-v8 `godot-export` tool sealed from the reviewed Godot driver binary, with the pinned `godot` tool as its sole executable dependency. Its mount allowlist must include the owner output mount and each project mount used for export. The existing Runner output mount identifies the private `.semwright-home` containing the owner-provisioned `data/godot/export_templates/<version>/` directory. The closed export entrypoint accepts only headless release/debug/pack export, verifies the Host materialized executable and mount paths, and executes Godot with that private XDG data directory (`APPDATA` and `LOCALAPPDATA` on Windows). Host time, CPU, filesystem and output limits remain in force.
