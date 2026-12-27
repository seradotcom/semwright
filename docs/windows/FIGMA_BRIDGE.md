# Figma Bridge on Windows

This procedure needs Semwright 1.1.0 or later. Version 1.0.0 cannot ask for approvals on Windows.

The Figma plugin connects to the Host's IPv4 loopback listener on port 38471. The sandboxed driver consumes the Host-selected Named Pipe, preserving the AppContainer boundary with `network=false`. No loopback exemption, firewall change or ambient Internet capability is required. Cloud REST operations require separate credentials and explicit network authority; this procedure configures the Plugin API route only.

## Prepare the driver

Use a trusted driver build and its independently verified SHA-256 digest. Run the repository helper as the same owner who runs the broker:

```powershell
$receipt = & .\scripts\windows\prepare-figma-driver.ps1 `
  -DriverPath 'C:\path\to\semwright-figma-driver.exe' `
  -ExpectedSha256 '<verified 64-character SHA-256>' | ConvertFrom-Json
$receipt.manifest
```

The helper copies the executable into a fresh owner/SYSTEM-only directory under `%LOCALAPPDATA%\Semwright\drivers\figma`, verifies the copied digest and writes a BOM-free manifest. It rejects reparse-point paths and refuses to replace an installation. It does not edit broker configuration or grant policy permissions. A digest calculated from an untrusted download is not an independent authenticity check.

In the owner's `daemon.toml`, append the returned manifest path to the top-level `drivers` array, preserving existing drivers and policy settings. TOML literal strings accept Windows backslashes directly:

```toml
drivers = ['C:\Users\owner\AppData\Local\Semwright\drivers\figma\INSTALL_ID\driver.json']
```

This entry belongs before `[policy]` or any other table header. Keep `driver_network=false` unless a separate driver already has an owner-approved network requirement. Local Figma bridging does not need that setting enabled.

## Start and pair

Stop the previous broker normally, then start it in a dedicated foreground PowerShell window. To answer on Semwright's [approval card](../permissions.md#the-approval-card-windows-and-linux) instead of typing in this window, use `--approval-dialog` in place of `--approval-console`:

```powershell
& 'C:\path\to\semwrightd.exe' --config "$env:APPDATA\Semwright\config\daemon.toml" --approval-console
```

Keep that window open. With `--approval-console`, services, detached processes and windowless consoles are refused. Approval reads `CONIN$` and writes `CONOUT$`; redirected stdin, MCP and Named Pipe requests cannot provide the affirmative response. Each request gets a fresh challenge, an exact ASCII answer and a five-minute deadline. Application text is escaped and buffered responses are discarded on exit.

Build `crates/driver-figma/plugin` with `npm ci --ignore-scripts` and `npm run build`. In Figma Desktop, import its `manifest.json` through Plugins > Development > Import plugin from manifest, open a disposable file, then run **Semwright Figma Bridge**.

The plugin asks Semwright to connect as soon as it opens; nothing has to be typed. Semwright shows its approval question, **Connect Figma plugin?**, with the file name and a six-digit code. The plugin shows the same code. Press **Connect** only if the two codes match: a different code, or a question while the plugin is closed, means another program on this computer is asking. The question is answered only in Semwright's own window or console, never by an agent or an MCP client form, and the pairing secret never leaves the driver.

Semwright remembers an approved plugin. After Figma or Semwright restarts, the plugin reconnects on its own without asking again. Pressing **Disconnect** in the plugin makes Semwright forget it, so the next connection asks again. Semwright also forgets a plugin that has not connected for 180 days. The broker stores only a SHA-256 digest of each plugin's device token, in `pairing/remembered-devices.json` under its state directory; deleting that file forgets every plugin.

### What a connection request can do

Asking to connect needs no secret, so any program on this computer that can reach the bridge's loopback port (38471 by default) can raise the question. While it is on screen, agent work through Semwright waits for the answer. Approving a request whose code the plugin does not show gives that program the plugin's place in Semwright and a device token that stays valid until you press **Disconnect** or it goes unused for 180 days. To limit this:

- After a request is declined, expires or is abandoned, the bridge asks nobody for 30 seconds. Requests in that time are refused as busy without showing anything.
- At most four requests wait at once, and the broker shows at most two pairing questions at a time.
- Requests from a web page (a WebSocket `Origin` starting with `http://` or `https://`) are refused before anything is shown. Figma runs the plugin with an opaque origin, so this keeps ordinary browser tabs out. It is a filter, not authentication: a local program can send any origin it likes.

### Pairing code fallback

A broker or driver without approval-based pairing (driver protocol before v9) makes the plugin open **Use a pairing code instead**. Request the code in another PowerShell window:

```powershell
& 'C:\path\to\semwright.exe' --json execute driver.figma.pairing.begin
```

If policy requires human confirmation, answer in the broker window. Keep the returned pairing code private, enter it in the plugin and keep **Port** at `38471`. Verify the connection with `driver.figma.session.list` before authorizing mutations.

The helper does not broaden the default observe policy. Existing mutation and SecretAccess approval gates still apply. A policy denial requires an explicit owner policy decision, not a transport bypass.

## Automated evidence

The Windows platform workflow runs detached-startup rejection and a hidden, fixture-owned console against a `--fake` broker. It checks redirected-stdin rejection, exact approval, whitespace/Unicode/length rejection, challenge replay rejection, cancellation without dispatch and stale buffered-input cleanup. The expiry path is implemented but not exercised by this bounded fixture. The Figma authoring workflow installs the production driver into a private directory, launches it through AppContainer with network disabled, authenticates an independent fake plugin through Host loopback and verifies an observable semantic mutation.

These fixtures do not certify a real Figma account, plugin UI, document or unlocked interactive desktop. Real application acceptance remains a separate disposable-file check.
