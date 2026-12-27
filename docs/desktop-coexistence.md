# Desktop coexistence

Being allowed to change an application is not the same as being allowed to interrupt the
person using the computer. An agent with permission to edit a Blender scene should be able
to do that while the person types in another window, without taking the keyboard focus or
moving the cursor.

`semwright_types::desktop_effects(command, args)` is the single table that says, for each
built-in command, whether it can take focus, move the cursor or send keys, and whether it
only works while its target is the foreground window. Project policy and
`permissions check` read this table; they never trust a client's own description of what an
operation will do.

## What each command does to the desktop

| Command | Focus | Cursor / keys | Needs foreground | Notes |
|---|---|---|---|---|
| Driver commands (`blender.*`, `driver.*`, …), files, jobs, reads | never | no | no | Drivers talk to the application over their own channel. |
| `window.list`, `window.move`, `window.resize`, `ui.snapshot`, `ui.find`, `ui.inspect`, `ui.hit_test`, `ui.read_text`, `ui.get_value` | never | no | no | Move and resize use `SWP_NOACTIVATE` on Windows. |
| `screen.capture_window`, `screen.read_elements` | never | no | no | Windows Graphics Capture of one window, no picker. |
| `browser.*` (except below) | never | no | no | The private browser is driven over CDP, not the system cursor. |
| `app.launch` | Windows: unlikely; macOS/Linux: possible; `foreground: true`: always | no | no | See below. |
| `ui.invoke`, `ui.set_text`, `ui.set_value`, `ui.toggle`, `ui.select`, `ui.expand` | possible | no | no | UI Automation patterns do not activate the window themselves, but the application answers them and some activate on purpose. |
| `window.close`, `app.close` | possible | no | no | The application may ask "save changes?". |
| `browser.launch`, `browser.tab.open` | possible | no | no | A new browser window can come to the front. |
| `screen.capture`, `screen.stream.start` | always | no | no | The system picker is a window the person must answer. |
| `window.focus`, `browser.tab.focus` | always | no | no | Taking the foreground is what they do. |
| `input.key`, `input.type` | never | keys | yes | Refused unless the target already has the focus. |
| `pointer.move`, `pointer.click`, `pointer.scroll`, `pointer.click_at`, `pointer.drag` | never | cursor | yes | Refused unless the target is the foreground window. |

An unlisted command in a desktop family (`app.`, `window.`, `ui.`, `screen.`, `portal.`,
`desktop.`) is treated as able to take focus, and an unlisted `input.` or `pointer.`
command as using both cursor and keyboard.

The keyboard and pointer commands never take focus themselves: Semwright refuses them
when the target is not already in front, so a task that needs them also needs either the
person to hand over the window or a `window.focus`, which policy can deny. Prefer `ui.*`
patterns or a driver, which work in the background.

## Starting applications in the background on Windows

`app.launch` on Windows starts the application with `STARTF_USESHOWWINDOW` and
`SW_SHOWNOACTIVATE`: its first window appears behind the window the person is using. The
broker is not the foreground process, so a later attempt by the application to bring
itself forward is normally refused by Windows while the person is using the computer. That
protection lapses after the foreground lock timeout (about 200 seconds without input),
which is why the table says "unlikely" rather than "never". Pass `foreground: true` (CLI:
`semwright app launch KEY --foreground`) to activate the window; the result's `activation`
field reports which was asked.

Driver processes started in the Windows sandbox use the same show state, so a driver that
opens an editor window does not take the focus either.

macOS starts the executable directly and cannot ask for a background start, so it reports
`activation: "not_controlled"`. Linux leaves activation to the compositor.

## Putting the cursor back

`pointer.click_at` and `pointer.drag` accept `restore_cursor: true`. After the click or
drag, Semwright waits briefly for Windows to deliver the injected button events, then moves
the cursor back to where it was, unless it is no longer where Semwright left it (the person
took the mouse back). `cursor_restored` in the result says whether it moved back. A failed
restore never turns a delivered click into an error, so the agent does not retry it.

## Not covered yet

- Pixel clicks and synthetic keys still go to the foreground window. Posting mouse messages
  to a background window works for some classic Win32 controls but not for Chromium,
  Electron or most modern UI, so it is not offered as a general route.
- Whether a given application activates itself on a UI Automation invoke is measured per
  application, not promised.
- On macOS agent input does not wait while the person uses the computer. On Windows and Linux it
  does; see [the approval card](permissions.md#the-approval-card-windows-and-linux).
