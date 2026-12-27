# Compatibility and verification levels

This table separates implementation from evidence. A compile or cross-target check is not a live
desktop certificate. Historical review evidence is exact-SHA scoped; current claims use the newest
applicable source/run evidence. The earlier `241000c268d1bf1dc29d4e91a913097ac0d020cb`
preflight keeps its failed Windows result as historical evidence. Consult
[platforms](platforms.md), [verification](../VERIFY.md) and the
[integrated semantic-creation ledger](semantic-creation/INTEGRATION.md).

| Environment or route | Implementation boundary | Current evidence | Remaining |
|---|---|---|---|
| Rust toolchain | MSRV 1.89; development pin 1.98.1 | locked workspace CI on both policy points | raise MSRV only through an explicit reviewed change |
| Native SDK | application-owned model/storage/transactions over optional cooperation contracts and canonical Driver Host | public exact-SHA repository/file-profile/Driver/Graph/binding/package + real Host runs; six-platform portable baseline | Host E2E is currently a Linux accepted profile; portability does not imply real Host certification on every OS |
| Linux portable/runtime core | Provider Runtime + platform boundary | workspace fmt/check/Clippy/tests/doctests/docs and source contract gates | live desktop matrix remains separate |
| GNOME Wayland | AT-SPI + optional GJS bridge + portal | real GNOME Shell 46.0 Wayland semantic GTK/AT-SPI mutation, delta and stale-ref run; owner-approved keyboard+pointer `ConnectToEIS` grant/stop lifecycle; controlled Ubuntu 24.04 host acceptance with the `d442ee18` AT-SPI backport, including direct lifetime churn, normal/guarded Semwright snapshots, event-driven churn, stale-ref recovery and semantic mutation without SIGSEGV | broader Noble hardware/session and physical mixed-scale/multi-monitor matrix; historical isolated VM input and bridge-reconnect evidence is recorded separately |
| Plasma Wayland | AT-SPI + KWin bridge + portal | hosted KWin 6 Wayland mailbox lifecycle; historical isolated Plasma 5.27 VM portal_notify keyboard delivery, cancellation, focus denial and restart recovery | broader physical scaling/multi-monitor failure matrix |
| Sway / i3-style IPC | typed native socket commands/tree | hosted real headless Sway IPC lifecycle plus Rust tests | broader restart/scaling/multi-output matrix |
| Hyprland | native JSON socket / dispatch | Rust tests plus hardware-backed nested Hyprland 0.56.2/KWin 6.7.5 lifecycle: list/focus/move/resize/stale-ref/cleanup and synthetic second output at scale 1.25 | physical Hyprland login, compositor restart/focus-drift/cancellation and physical mixed-scale matrix |
| Native X11 | EWMH + explicit XTEST fallback | hosted real Openbox/EWMH session plus bounded lifecycle/cancellation tests | broader real-login, scaling and multi-monitor matrix |
| AT-SPI | dedicated accessibility bus | hosted real GTK + native Qt fixtures and real GNOME Wayland GTK run; delta/resync/stale-ref lifecycle; Noble guard and temporary `2.52.0-1build1+semwright1` backport both exercised in CI and on a controlled real GNOME host | keep the guard for unpatched Noble systems until Ubuntu ships an equivalent/newer official fix; broaden patched-host coverage beyond the current controlled machine |
| Portal | portal provider | restore-token/clipboard fixtures, EIS protocol fixture, real synthetic PipeWire frame capture and real GNOME owner-approved keyboard+pointer `ConnectToEIS` grant/stop lifecycle | historical isolated GNOME/Plasma VM keyboard delivery/cancellation and focused GNOME pointer evidence are bounded to their recorded environments; additional physical desktop coverage remains |
| macOS ARM64 / Intel | `platform-macos[-sys]` + Swift/C Apple bridge | native hosted macOS CI on Apple Silicon and Intel plus both Darwin target checks | TCC/live interactive Mac acceptance |
| macOS Accessibility/Input/Capture | AXUIElement / CoreGraphics / ScreenCaptureKit | native hosted builds/noninteractive platform checks; actual TCC-gated operation depends on an authorized desktop | real authorized interactive Mac |
| macOS arbitrary drivers/plugins | platform launcher boundary | deliberately unavailable | prove supported isolation model before enabling |
| Blender | add-on in your own Blender, and a separate sandboxed driver | 5.3 and 4.5 LTS certified: first task in CI on Linux, macOS and Windows; the driver runs both on Linux and 4.5 LTS on Windows | the driver with Blender 5.3 in the Windows sandbox; other versions from 4.2 start without certification |
| LibreOffice / MLT / KiCad / OBS | first-party DriverProviders | repository-specific tests/integration gates | per-application live matrix varies |
| Figma | official Plugin API via authenticated loopback DriverProvider bridge | typed/plugin/fake-host tests, sandboxed host CI and historical Figma 126.5.6 driver-protocol proof at 3cd86958 | full CLI/broker and broader Design/FigJam/Motion acceptance are not established by that limited proof |
| Chromium | private-profile CDP adapter | real hosted browser integration on Linux and Windows x64 (Google Chrome) | macOS; Windows ARM64; interactive Windows evidence |
| Plugins | platform sandbox service | Linux Bubblewrap/Landlock with executed hostile plugin/driver fixtures; platform-specific Windows authority tests | independent review and broader platform/live coverage |
| Windows | UIA, input/capture, named-pipe IPC and restricted process-launch host | run `37228279724` at source `04cf0ef7062d134b71206d832375be9545553bb4` passed native x64/ARM64 and both sealed-tool compatibility jobs; earlier fixture failures remain historical evidence | interactive consent/capture/UIPI/session/display matrix remains open under R18 |
| Windows window capture and window-relative pointer | `screen.capture_window`, `pointer.click_at`, `pointer.drag` (WGC CreateForWindow, per-monitor DPI v2 thread, `SetCursorPos` + `SendInput`) | unit tests for coordinate mapping, scaling and drag paths; Windows cross-target Clippy; hosted Windows noninteractive jobs | not yet run on a real desktop: capture border, click accuracy at 125%/150% scaling, a secondary monitor at negative coordinates and drag cancellation remain unverified |

## Evidence anchors

- Native SDK portability: run `37179820287` at `d4c7a7795a8a529b3fb170c52564788579ce19e0`
  passed Ubuntu x64/ARM64, Windows x64/ARM64 and macOS arm64/x64. The public integration head
  `09f71d490ac86f8f8e86dcda6c2552f50c59d487` then passed canonical run `37181039129`
  and Linux real-Host run `37181039113`.
- Windows native host: run `37228279724` at
  `04cf0ef7062d134b71206d832375be9545553bb4` passed native x64, native ARM64 and the two
  sealed-tool compatibility jobs. Interactive certification remains separate.
- Portable candidate distribution: run `37146331051` at
  `9954c1f95f68305f32f153fe5ab302441845b7ed` passed the six native bundle lanes and the
  global manifest job.

These anchors are historical exact-SHA evidence. Later source revisions do not inherit PASS unless
their affected workflows execute successfully.

Bridge manifests and source availability are not support guarantees. macOS support must not be announced solely from Linux cross-compilation or hosted noninteractive tests. Windows is implemented, but a hosted job or cross-check does not imply interactive acceptance,
full Linux-equivalent isolation, or a fallback after a failed target/focus precondition.
