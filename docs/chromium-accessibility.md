# Chromium and Electron apps

Chrome, Edge and Electron apps such as VS Code, Slack, Discord and Notion draw
their content with Chromium. To save memory, Chromium builds the accessibility tree for that
content only when it believes an assistive technology (a screen reader) is reading it. Until then
`ui.snapshot` sees the window frame and an empty document, and an agent is pushed toward
screenshots and pixel clicks.

Semwright asks for the tree the way a screen reader does, so these apps can be driven through
semantic UI operations (`ui.snapshot`, `ui.find`, `ui.invoke`, `ui.set_text`) instead of pixels.

## Apps that are already running

- **Windows.** Before `ui.snapshot` or `ui.find` walks the UI Automation tree, Semwright sends
  each renderer host window (`Chrome_RenderWidgetHostHWND`) of every visible Chromium window
  (class `Chrome_WidgetWin_*`) the requests a screen reader sends: the MSAA client object and its
  name, and the UI Automation root, AutomationId and TextPattern. The first time a renderer is seen,
  Semwright waits up to 1.5 seconds for its web tree to appear; later snapshots do not wait. No
  system-wide setting such as the screen reader flag is changed.
- **macOS.** When Semwright first observes an application it sets `AXManualAccessibility` on the
  application element, the app-scoped request that Chromium and Electron honour. Semwright does
  not set `AXEnhancedUserInterface`, which changes window animation and positioning in some apps.
- **Linux.** Chromium follows the desktop's accessibility setting. Launch
  through `app.launch` with `chromium_accessibility` (below) when the desktop does not enable it.

Chromium may still keep parts of the tree minimal for apps that disable accessibility themselves.
When a snapshot of an app stays empty, launch it through `app.launch` with
`chromium_accessibility = true`. Some apps keep their web content hidden even then: Figma desktop
126 on Windows exposes only empty documents with or without the switch, so use the Figma driver
for Figma.

`ui.find` with `app: "pid:N"` starts its walk at that app's top-level windows on Windows, so a
large Electron window is searched within its own budget instead of after the rest of the desktop.
An app-scoped `ui.find` defaults to depth 32, because page and editor content sits more than eight
levels below the window.

## Launching with the tree enabled

An owner-configured launch key can start a Chromium or Electron app with
`--force-renderer-accessibility`, which builds the full tree from startup. On Linux Semwright also
sets `ACCESSIBILITY_ENABLED=1`, which Electron reads at startup.

```toml
[applications.code]
executable = 'C:\Users\YOUR_USER\AppData\Local\Programs\Microsoft VS Code\Code.exe'
sha256 = "<lowercase SHA-256 of that file>"
chromium_accessibility = true
```

The agent calls `app.launch` with `{"application": "code"}`. It never supplies the executable,
arguments, environment or working directory. Each launch requires approval and re-verifies the
file's digest, so an app that updates itself (VS Code, Slack) needs its digest refreshed after an
update. On Windows the executable must not be readable or writable by an untrusted principal,
such as a sandbox users group added by another tool; Semwright refuses to start with such a
launch key and names the reason.

## Shortcuts

`input.key` accepts an optional `modifiers` list (`ctrl`, `shift`, `alt`, `meta`) for shortcuts
such as Ctrl+S, sent to the focused window only. Windows supports modifiers; the X11, portal and
macOS backends refuse them for now instead of dropping them. Shortcuts that act on the desktop
shell rather than the focused window (Alt+Tab, Alt+F4, Ctrl+Esc, Ctrl+Shift+Esc, Ctrl+Alt+Del and
any Windows-key chord) are refused; use `window.focus` or `window.close`, which carry their own
approval. This list guards against accidents, not against a determined caller: other keys, such as
Alt+Space for the window menu or Ctrl+V for paste, reach the focused window like any keystroke, and
`input.key` carries the same approval as other synthetic input.
