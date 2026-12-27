# Permissions and external confirmation

Owner configuration is read only at startup. It must be a single-link, user-owned regular
file with mode `0600`. Unknown settings are rejected. An agent cannot replace the profile,
provide a grant, choose a more powerful backend, or approve a request in the wire protocol.

| Profile | Baseline grant in this source |
|---|---|
| `observe` | Desktop/application/window/UI/process metadata |
| `desktop` | Observe + window management, semantic UI mutation, notifications |
| `workspace` | Same baseline; named filesystem roots must still be explicitly configured |
| `developer` | Same baseline; does not silently enable shell, plugins, or broad home access |

This is deliberately stricter than the blueprint's shorthand “desktop includes input”.
Input, clipboard, screen capture, app launching and application adapters require separate
`policy.allow` entries. `policy.deny` wins over baseline/explicit grants. `shell.exec` is
rejected because this build has no unrestricted-shell implementation. There is no unsafe
full-user profile.

```toml
[policy]
profile = "desktop"
apps = ["org.gnome.TextEditor"]
allow = ["input.keyboard", "input.pointer", "screen.capture"]
confirm_mutations = true
```

An application scope is exact, not fuzzy. Discover actual app IDs before configuring it.
No app list means no per-app restriction, not a magical automatic selection. Browser
commands use `org.semwright.Chromium`; Blender uses `org.blender.Blender` in this model.
Some native window managers expose class identifiers rather than desktop-file IDs.

Named filesystem grants use `[[policy.filesystem]]`, with `name`, canonical absolute
`path`, `read` and `write`. Roots may not overlap daemon runtime, state, configuration,
`/proc`, `/sys`, `/dev` or `/run`. A root must not be `/`. Credential, autostart and PATH
locations in the home directory (such as `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/autostart`,
`~/.config/systemd`, `~/.local/bin` and shell startup files) cannot be granted as a whole, through
an ancestor or for writing; a read-only grant of one file inside one remains possible. The Linux implementation uses
FD-relative resolution and atomic writes; it does not merely compare string prefixes.
See [security](security.md) for trusted-root and application-path limitations.

`driver_only`, a list of grant names under `[policy]`, reserves those folders for application
drivers. Generic file commands such as `filesystem.write` and `artifact.handoff`, browser uploads
and plugins cannot use them, so an agent works on a project only through the commands that know its
protection rules. `semwright godot connect` reserves each project it connects. The broker refuses to
start when another grant is a reserved folder, or lies above or inside one, because generic commands
would reach it through that grant. The message names both grants and the configuration file, and
narrowing or removing the other one solves it. Two reserved grants may overlap. If a reserved folder
no longer exists, the broker starts without the drivers that need it; any other missing grant still
stops it.

Risk classes `destructive`, `secret_access`, `code_execution` and `privilege_sensitive`
always need human approval after capability checks. `confirm_mutations=true` adds a gate
for ordinary mutations. The broker asks the person at the desktop in one of two ways:

- `--approval-dialog`: a broker-owned desktop window with the buttons **Approve once**,
  **Approve for this session** (only when a session permission is offered) and **Decline**.
  macOS uses `osascript`. Windows and Linux show each question as a card instead; see
  [the approval card](#the-approval-card-windows-and-linux). When the card cannot start they use a
  task dialog on Windows and `zenity` from `/usr/bin` on Linux. Closing the window, Escape, or no answer within five minutes declines.
  **Approve for this session** issues the narrowest permission, `session-command`. A broker
  started automatically by `semwright-mcp` uses this mode. If the host cannot show the window
  (no graphical session, no `zenity`), the broker still starts, and every approval is refused.
- `--approval-console`: run the daemon **in the foreground** and type the exact challenge on
  its terminal. This mode also offers `session-provider`.

In `--approval-dialog` mode, the broker's window opens for every question. An MCP client that
supports form elicitation is told about its own request at the same time, with **Answer in the
Semwright window** and **Decline**. Declining there closes the window and declines. Nothing a
client sends can approve: a client's answer cannot be attributed to a person (a client can answer
forms with a hook or an automatic mode), so approving happens only in the window. A client that
cannot show the form, fails, or closes it leaves the question to the window. Mark Semwright's
tools as always allowed in the agent client, so the person approves once, in Semwright, instead
of twice.

The approval itself stays inside the broker process. Other broker I/O,
including Semwright's own desktop input, is blocked while the question is open, so an agent
cannot use Semwright to answer it. No `confirmed:true`, `--yes` or recipe input substitutes for
this decision, and an MCP elicitation response can only decline. A tool outside Semwright that controls the same
desktop could still press the window's buttons on macOS, and on Linux in a Wayland session or in
the `zenity` window; use the console mode when that matters. A
systemd user service has no approval console and returns `ConsentRequired`.

### The approval card (Windows and Linux)

On Windows and Linux, `--approval-dialog` shows each question as a card in the center of the
screen. This section describes Windows; [on Linux](#the-card-on-linux) lists what differs there. Drag it by any part that is not a button to move it; the next cards appear where you
left it, until the broker restarts. The card never takes keyboard focus, so typing in another
app is never interrupted and a keystroke can never answer it.

- **A plain sentence first.** The card looks like a Windows dialog, in light, dark or
  high-contrast mode. It names the program, shows its icon and says what the agent wants to do,
  such as `Press "Save" in Notepad?`. **Details** holds the rest: the exact command and arguments,
  and what each longer-lasting choice keeps. It starts open whenever the sentence does not say
  everything the request carries, or when a name had to be shortened or cleaned, and then it lists
  the original name; a question about a whole application starts closed, and its
  details name the first step. Actions that delete, run code, show private information or change
  permissions carry a warning, and no button is highlighted. Program and control names come from
  the programs themselves, so they are shortened and stripped of characters that could restyle or
  reorder the text.
- **One card at a time.** Questions wait in arrival order; the card shows how many more are
  waiting, and the time left on its Decline button. A shown card waits five minutes for an
  answer, then declines. Time in the queue does not count toward those five minutes, but the broker ends every
  request ten and a half minutes after it starts. A queued question whose request is cancelled
  leaves the queue without a card. Only a visible card is recorded in `approval.shown`.
- **Only real clicks answer.** A button counts only when Windows reports a real mouse press and
  release over it, with no other window covering it. The button is taken from where that click
  happened, never from a window message. Synthetic input from any program (`SendInput`, Semwright's own included),
  posted window messages and accessibility Invoke calls cannot press it: the card has no
  invokable child controls. Buttons stay disabled for 0.7 seconds each time a card
  appears, so a double-click never answers the next question. This closes the gap the task dialog has with other desktop tools.
- **Notification area icon.** It shows whether Semwright is idle, working, waiting for an
  approval or paused, and its menu offers **Pause agent** / **Resume agent** and
  **Stop all agent work**.
- **Stop shortcut: Ctrl+Alt+Shift+S.** Stop, from the shortcut or the menu, declines every shown
  and queued card, cancels every running request and revokes every session's references, jobs and
  session permissions. It also ends an active [unattended run](unattended.md): changes stay
  refused until the owner closes it. Open applications stay open, such as the agent's Blender,
  until its chat ends. One that is still working has 10 seconds to finish, then it is closed and
  its unsaved changes are lost; its next command says so. The same goes for one whose chat ended
  while it was working. A stop does not undo what was already
  written. The chat can go on, but it has to ask for every session permission again. It stays in
  its project, with the rules remembered there and any limit it works under. A pause set from the
  menu stays set after a stop. If another program owns the shortcut, the broker logs a warning,
  the menu does not show it, and the menu item still works.
- **Pause while you use the computer.** While you press keys or mouse buttons outside Semwright's
  own windows, and for three seconds after, requests that control the desktop (`input.*`,
  `pointer.*`, `window.*` and `ui.*` commands that change something) wait instead of running, so
  the agent never types or clicks over you. Reads and driver operations (for example Blender or
  Figma edits through their drivers) keep running. The broker checks this for every operation
  when it starts and again right before it acts, so it also covers an action you just approved
  and each step of a recipe or workflow that is already running. After a wait, an action whose
  permission you took back meanwhile is refused. A recipe step that waits longer than its own
  timeout ends without acting. Only real input counts; the broker records that
  input happened, never which key or where you typed.
- **Your mouse stays yours.** On Windows, `pointer.click` presses wherever the pointer is, so it
  runs only while the pointer is exactly where the same session left it. If you moved it, even
  without pressing anything, the click is refused. A `pointer.click` that would need a question on
  the card is refused without asking, because answering would move the pointer.
  `pointer.click_at` carries its position and can ask. `pointer.scroll` still scrolls wherever the
  pointer is.

The card cannot be answered from the keyboard or with assistive technology, because it accepts
only real clicks. Use the console mode when that matters.

If the card cannot start (for example Windows refuses the input hook), the broker falls back
to the modal approval window.

### The card on Linux

The card, its queue, the five minutes and the stop work as on Windows, on X11 and on Wayland. What
the desktop itself offers differs, and [the approval card on macOS and Linux](approval-surface.md)
says what each one can guarantee.

- **Real clicks.** On X11 only clicks from an input device answer. Wayland does not say where a
  click came from, so there a different program that already controls the pointer could press a
  button. Semwright's own input stays still while a question is open.
- **Status icon.** Its menu has **Pause agent** and **Stop all agent work**, which act at once. Any
  program in the session can choose a menu item, so **Resume agent** opens a card, and only its
  **Resume** button ends the pause. GNOME shows such icons only with an extension.
- **Stop shortcut.** Ctrl+Alt+Shift+S on X11. On Wayland the desktop asks the person once and may
  give other keys. That needs xdg-desktop-portal 1.20 or later and a desktop with global shortcuts,
  such as GNOME 48; without them there is no shortcut and the icon's menu is the way to stop. When
  there is neither, the broker logs a warning. For the desktop to know who asks, the broker writes
  `io.github.seradotcom.Semwright.desktop` in `~/.local/share/applications`. It does not appear in
  menus, and can be deleted once Semwright is removed.
- **Pause while you use the computer.** Works on X11, GNOME, and Wayland desktops that report idle
  time. On Wayland the desktop does not say who made the input, so while an agent types or moves the
  pointer, and for 0.6 seconds after, the person is not noticed.
- **`pointer.click`** presses wherever the pointer is, so one that needs a question is refused
  without asking, as on Windows. There is no `pointer.click_at` on Linux: use `ui.invoke` or a
  driver.
- **Not on Linux yet:** the card that asks how a new project starts, the permissions window, and the
  program's icon on the card, which shows its initial instead.

If the display is lost, for example because the desktop's compositor restarted, the open question
ends without an answer and later ones use `zenity`, the one that ends a pause too. The status icon,
and a stop shortcut given by a Wayland desktop, still pause and stop. What is gone until the broker
is restarted: the card, the X11 shortcut, and waiting while you use the computer, so an agent with
permission can type or click while you do. The broker logs a warning when this happens.

## Last-resort pixel route (Windows)

Semantic routes come first: application drivers, then UI Automation (`ui.*`). When a surface
exposes neither, three commands let an agent see a window and act on it by position. Each one is
bound to a live `win:` reference from `window.list`; none of them can address the whole screen.

- `screen.capture_window` (`screen.capture` grant, `secret_access`) takes one frame of that window
  with Windows.Graphics.Capture, without the system picker. Windows draws its capture border
  around the window while the frame is taken. It is approved like any other `secret_access`
  action, with one difference: the approval window also offers **Approve for this session**, which
  lets later captures of that same window, and `screen.read_elements` on that window, run without
  asking in that session, within the usual session permission limits. These two commands only look
  at the window the operator approved, so they share one window permission; it is the only kind of
  `secret_access` permission a session can hold. It never extends to another window, another
  command or another session. Listing windows again, or a title change such as an unsaved-changes
  marker, keeps the same reference and the same permission; a window that closed, or a process
  that restarted, gets a new reference and asks again. The PNG is reduced so its longest edge is at most `max_edge` (default
  1568 pixels), saved as a private artifact that is deleted after two minutes, and its SHA-256 is
  recorded. `semwright-mcp` hands the image to the model as MCP image content after checking the
  file against that size and hash. With `include_image: false` the image is not handed over and,
  on Windows, no file is written at all: it stays in broker memory for two minutes, usable only
  through its capture id (text recognition, aimed clicks). The audit log never contains image
  bytes.
- `pointer.click_at` and `pointer.drag` (`input.pointer` grant, `mutating`) click, double-click or
  drag inside that window. The window must be in the foreground. With `capture`, `x` and `y` are
  pixels of that capture's image and the broker converts them; without it they are whole window
  pixels. A capture id belongs to the session that took it and aims clicks for ten minutes. The
  broker refuses a point outside the window or off every monitor, a point another window covers,
  a capture from a different window, and a window resized since the capture. It checks the window
  position again immediately before the input, so a window that moved in between is not clicked.
  A drag checks the end point again before releasing the button: if the window moved or another
  window now covers that point, it presses Escape to cancel the drag, then releases the button and
  reports a conflict. Capture files left by a broker that stopped early are deleted when the
  broker starts again.
  Pass `restore_cursor: true` to put the person's cursor back afterwards (see
  [desktop coexistence](desktop-coexistence.md)).

Coordinates are physical pixels. Image pixel (0, 0) is the top-left corner of the window's visible
frame, the same rectangle the capture shows. The broker measures the window, the monitors and the
cursor with a per-monitor DPI aware thread, so that positions are meant to stay exact on scaled
displays and on monitors left of or above the primary one. That is the design; it has not yet been
exercised on a real desktop (see [compatibility](compatibility.md)). The result reports `origin` (the frame's top-left on the
virtual desktop), `dpi_scale` and `image_scale`. A click reports `delivery_verified: false`:
verify the effect with `ui.*`, a driver, or a fresh capture.

## Protected apps (Windows)

Some apps are never exposed to an agent, whatever the profile or permission: password managers
(1Password, Bitwarden, KeePass, KeePassXC, Dashlane, LastPass, Enpass, NordPass, RoboForm, Keeper,
Proton Pass), the Windows credential and sign-in prompts (`CredentialUIBroker.exe`, `consent.exe`,
`LogonUI.exe`) and Semwright's own executables, so its approval window can never be read or
clicked by an agent. Their windows are left out of `window.list`; capture, text recognition, input
and window actions on them are refused; and the UI Automation tree leaves their elements out of
`ui.snapshot` and `ui.find`, refuses an app-scoped `ui.find` for them and refuses any `ui:`
reference into them, all with `PermissionDenied`.

Protection is by executable file name. A password manager that runs inside a browser (an
extension or a web vault) is part of the browser process and is not covered.

A process whose executable cannot be identified (Windows refuses to name it, or it exited) is
treated as protected, except the desktop itself. Events from protected apps are not passed on.

## Session permissions for ordinary mutations

Typing one challenge per edit does not scale to real work, and an operator who approves the
same prompt a hundred times stops reading it. When `confirm_mutations=true`, the approval
prompt for an ordinary mutation (`mutating_reversible` or `mutating`) of an installed driver
therefore offers three answers on the same trusted console (the approval window offers the
first two as **Approve once** and **Approve for this session**):

| Answer | Effect |
|---|---|
| `approve <challenge>` | This operation only. |
| `session-command <challenge>` | This operation, and later uses of the same command. |
| `session-provider <challenge>` | This operation, and any command of the same provider at this risk or lower. |

A session permission is a decision by the operator, never by the client. It exists only in
broker memory and is bound to the broker session, the provider and its current generation,
the resolved target application and the approved risk as a ceiling. A permission approved
for a reversible edit does not cover a non-reversible one. It is not persisted, not
transferable to another session, and not visible to or extendable by the wire protocol.

Only typed driver operations are eligible. Builtin commands such as raw keyboard and pointer
input, generic UI automation, browser control, filesystem writes, recipes and workflow replay
keep one prompt per operation: their effect depends on free-form arguments or on whatever
currently holds focus, so one approval says little about the next call. Imported MCP tools
and plugins are not eligible either. There are two exceptions. Looking at a window
(`screen.capture_window` and `screen.read_elements` with a `ref`), described above: that permission
is pinned to one window reference and covers no other command. And acting on one app's
controls, described next.

### App permissions (Windows)

`ui.invoke`, `ui.toggle`, `ui.expand`, `ui.select` and `ui.set_value` on a `ui:` reference act on
one control through a typed accessibility pattern. On Windows, **Approve for this session** on
one of them gives an app permission: Semwright may then use any of those five commands on that
app's controls without asking, up to the approved risk, until the app closes. The permission is
pinned to one run of the app (its process id and start time, as UI Automation reports them), so
a restarted app, or a new process that reuses the id, asks again. It has the ordinary limits
(`ttl_seconds`, `max_operations`, `max_operations_per_minute`, `idle_seconds`, failures).

It never covers `ui.set_text` (free text), keyboard or pointer input, window actions, or any
other app. Controls whose accessible name suggests deleting, overwriting, sending, paying,
running code or changing an account (for example *Delete*, *Don't Save*, *Send*, *Pay*, *Run*,
*Sign out*) ask every time, with an `Asked because:` line, and the permission stays for the
app's other controls. Names are checked in English and Spanish only, so an app in another
language gets no caution from its names. A control with no name, such as an icon button, also
asks. The name comes from the app, so it can only add a question: a control whose name hides
what it does still runs under the permission.

No app permission is offered for web content or for web browsers. A page in Chrome, Edge,
Firefox, an Electron app or a WebView2 control runs in the same process as every other page and
tab, and its labels are chosen by the page, so one approval there would cover anything any page
shows. Those controls keep one approval per operation until a permission can be pinned to one
site.

The confirmation buttons of a dialog (*OK*, *Yes*) run under the permission. The action that
opened the dialog is the one to look at: if it was risky, it was asked about.

On macOS and Linux these commands keep one prompt per operation.

#### One answer for an application

Where the approval window supports it, the question is about the application instead of the
step: *Let the agent work in Notepad?*

- **For this task** covers looking at that application (`ui.snapshot` and `ui.find` limited to it,
  `ui.inspect`, `ui.get_value`, `ui.read_text`, `screen.read_elements`, and
  `screen.capture_window` with `include_image: false`), the five commands above and typing with
  `ui.set_text`.
- **Only look** covers the first group. The change that raised the question is refused, and so are
  later changes in that application, without another question.

The answer lasts until the application closes or the session ends, and never more than eight
hours. It also ends when the client asks for nothing for 30 minutes, even if the client is still
open. It is pinned to one run of the program, like the permission above. Changes stay within
`max_operations_per_minute`, and repeated failures or an uncertain result end it.

These still ask every time: controls without a name or with a risky one, typing or
pressing a control in a program that runs what is typed or opened there (terminals, File Explorer,
the Registry Editor, management consoles), handing the image of a window to the client, and keyboard or pointer input. Browsers,
applications that are built on a web engine or embed a web view, and system processes that host windows of other programs
never get this offer. A project that denies the application, or an effect the project asks about,
is not affected by the answer. A terminal inside another program, such as a code editor's, is not
recognized, and neither is a web view that draws without a window of its own (WebView2 visual
hosting, off-screen CEF); controls inside such a view still ask when an action names them.

The broker returns to the operator, with a fresh prompt, when any of these happens:

- the command is `destructive`, `secret_access`, `code_execution` or `privilege_sensitive`.
  These classes ask every time and never carry a session offer;
- the request falls outside the permission: another session, provider, provider generation,
  application, command (for `session-command`), app run (for an app permission) or a higher
  risk;
- under an app permission, the control's name suggests a risky action;
- the permission reaches `max_operations` or `ttl_seconds`;
- more than `max_operations_per_minute` operations arrive within one minute;
- one operation carries a collection larger than `max_items_per_operation` in its
  arguments, for example a long list of node identifiers. The broker asks about that
  operation and keeps the permission for the small ones that follow;
- the provider reports that it now works on a different document, project or scene (the
  `context.changed` provider event). The Figma driver emits it when a plugin session for
  another document connects;
- an operation ends with an uncertain outcome, or `max_consecutive_failures` operations
  fail in a row;
- the session ends or the broker restarts.

These triggers are fixed broker rules. No model output, Skill text or client argument can
relax them. Limits are owner configuration and are read only at startup:

```toml
[policy.session_grants]
enabled = true                  # false: one prompt per operation, no session offer
ttl_seconds = 1800              # 1..=28800
max_operations = 200            # 1..=10000
max_operations_per_minute = 60  # 1..=600
max_consecutive_failures = 3    # 1..=100
max_items_per_operation = 25    # 1..=10000
idle_seconds = 600              # 1..=28800; a permission unused this long ends

[policy.session_grants.window]  # looking at one window (capture, text recognition)
ttl_seconds = 7200              # 1..=28800
max_operations = 1000           # 1..=10000
idle_seconds = 900              # 1..=28800
```

When a prompt appears for an operation that a permission would otherwise cover, the console
states the reason on an `Asked because:` line.

The size check counts the largest array or nested object anywhere in the validated
arguments. It needs no provider cooperation and no knowledge of field names, so it applies
equally to every driver. It is deliberately conservative: a long list that is not a list of
targets also asks.

Every audit record of an operation that created or used a session permission carries its
`grant` identifier. The approving operation is recorded as `allow_after_confirmation` and
later covered operations as `allow_under_grant`, so the full extent of one operator decision
can be reconstructed from the audit chain. The same decision string is returned to the
client in `execution.policy_decision`.

An operation that put a question to someone also carries `approval`: `shown` lists where the
question actually went (`client` when it was delivered to the requesting client, `window` for the
broker's approval window, `console` for the terminal), and `answer` is one of `approved_once`,
`approved_for_session`, `approved_for_task`, `approved_and_remembered`, `approved_for_application`, `approved_look_only`, `declined`, `expired`,
`cancelled`, `failed` or `not_shown` (no surface could show it). Counting records with a
non-empty `shown` gives the number of prompts a person saw, rather than the number of decisions.

During an [unattended run](unattended.md) no question is put to anyone: operations that would ask
are deferred (decision `deferred`) and session permissions skip their idle limit, keeping their
absolute end and budgets.

Application scope, capability grants, filesystem roots and `policy.deny` are evaluated for
every operation before a session permission is consulted. A session permission can only
remove a repeated prompt; it cannot authorize anything that policy would deny.

Portal permission is an additional boundary. Approving a broker action does not dismiss
a compositor's chooser; approving a chooser does not grant every command in the broker.
Do not give a model direct access to the operator terminal or a separate unrestricted
shell and then expect this boundary to contain it.

## When you keep declining

After you decline three questions of a session in a row, its questions rest for one minute. Each
further refusal doubles the rest, up to 30 minutes. Meanwhile, whatever would ask is refused without
opening a window, and the answer tells the agent how long to wait and to talk to you. Everything that
needs no question goes on, and so do the questions of other sessions. One approval starts the count
again; a question that expires does not count. Stopping the work does not end the rest.

The audit log records those requests with the decision `deny` and no `approval`.

## Project permissions

A project policy is the owner's standing answer for one project folder: which applications an
agent may look at or change there, which kinds of effect are allowed, asked about or denied,
and which approvals were remembered. It sits below the global policy and can only narrow it,
with one exception that mirrors session permissions: it can remove a repeated question for an
ordinary typed operation.

The principle is maximum autonomy with the minimum authority needed.

### What decides an operation

Every operation is decided on its own, in this order:

1. The global policy. A global denial is final.
2. The project's "never" entries, then the task limit of the session.
3. The strictest of the application row and the row of each effect the operation has
   (create, modify, overwrite or delete a file, leave the project, render, export, hand over
   an image, run code, publish, install, clipboard, take focus, pointer or keyboard input).
4. Sensitive classes, effects that cannot be delegated (delete, run code, publish, install)
   and free-form input always ask, whatever the rows say.
5. Rows that allow, and then remembered rules.

A session asks to work in a project by name. Naming a project gives nothing by itself: the
policy removes a question only for an operation the broker places inside the project from its
own facts. An operation without a file target is placed there when all the writable folders of
its driver are under the project folder. An operation with file targets is placed there when
every one of them resolves under the project folder and, for a driver that can also write
elsewhere, inside the driver's folders. File targets are the arguments named like a path
(`path`, `output`, `files`, anything ending in `_path`, `_file` or `_dir`, at any level) and
any argument that is an absolute location. A change the broker cannot place asks. A target
outside the folder counts as leaving the project.

How the effects of an operation are known depends on where it comes from. For built-in
commands, focus, pointer and keyboard effects come from a fixed table. For everything else
they are worked out from the command's risk class, the capabilities it requires, whether it
has a file target and whether that file exists, and from words in the command's name:
`delete`, `remove`, `trash` or `purge` for deleting, `render`, `export`, `publish`, `upload`,
`share` and `install` for those effects. Drivers do not declare an effect class yet. The broker keeps a short list for the drivers
that ship with Semwright, for commands whose effect the name does not show (starting a stream
or a virtual camera in OBS publishes, recording, baking and movie capture render, running a
Godot project's tests runs code). Any other driver command named differently is classified
by its risk class and file targets alone. A
destructive command is then treated as overwriting and always asks; a publishing command
under another name is not recognised as publishing and follows the application row.

### Starting a project

The first time a session asks to work in a folder without a policy, the owner is asked once:

- **Start working** applies the starting policy. Usual work inside the project is allowed,
  modifying or overwriting files, handing over images and pointer or keyboard input ask, and
  deleting, leaving the project, running code, publishing, installing, the clipboard and taking
  focus are denied.
- **Set up permissions** writes the same policy as a proposal. Nothing applies until the owner
  confirms it.

Until a policy is confirmed, every operation asks exactly as it does without a project.

On Windows the question is a card that names the project and its folder, with **Start
working**, **Set up permissions** and **Decline**. On macOS and Linux there is no first-run
question yet, so a project without a policy keeps asking about each operation.

If two sessions ask about the same project, the first answer decides. A later one never replaces
the policy, the remembered rules or the proposal that the project already has.

### Remembering an approval

When an ordinary typed operation inside the project asks, the approval shows the exact rule
that can be kept: the command, the application, the folder and the effects it may have. The
owner can approve once, keep the rule for the rest of the session, or remember it for the
project, with **Approve once**, **Approve for this task** and **Remember for this project**.
The rule is shown word for word with its guarantee label, for example:

```text
driver.blender.export.gltf (driver:blender) in blender, only inside outputs/, may create files, export and nothing else
```

The answer carries only that choice. The broker keeps the rule it showed, so no surface can save
a different one, and an agent can never create, widen or renew a rule. A rule kept for the
session also ends when its client asks for nothing for 30 minutes, even if the client is still
open. Deleting, running code, publishing and installing are never offered for remembering. The
macOS dialog has room for three buttons, so there the task and session choices give way to
**Remember for this project**.

Rules are checked on every operation and are never turned into stored permissions. Suspending
or revoking one takes effect on the next operation in every session. A rule saved for one
integration version is sent back for review when the integration is updated, and an update
never widens it.

Where a platform backend can name the program an application is running as (its package, or
the path of its executable), remembering a rule ties the application to that program. If the
application later turns out to be another program, its rules are suspended until the owner
looks at them. An app whose installer puts every version in its own folder counts as another
program after an update. Nothing reports the running program to the broker for driver
applications yet, so their rules rely on the integration version.

### Applications without an integration

A project policy has a row per application. An application with an installed integration is
named by that integration. An application without one, such as a text editor reached through
accessibility, is named by its program where the platform backend can read it from the running
process: `package:<family name>` for a packaged Windows app, otherwise `exe:<path of the
executable>`. Windows reports this for window and UI element references. On other platforms,
and for a process that refuses to be identified, the operation stays under the row for
applications that are not listed.

Such a row decides two things. Its look setting says whether reading that application's
windows and elements is allowed, asked about or denied. Its edit setting can deny changes or
keep asking; it cannot allow them, because operations on an application without an
integration are free-form input and always ask. The name comes from the process the reference
was issued for, never from the window title or from anything a client sends. A program
installed in another folder, including a new version of an app whose installer gives every
version its own folder, is another application and starts under the row for applications that
are not listed. An `exe:` row names a path, not the file's contents or its signature: whatever
program is at that path later gets the row. The broker keeps the programs that operations in a project were about since it
started, so a permissions surface can offer them to the owner by name.

A read that is not tied to one application can show any of them: `ui.snapshot` and `ui.find`
without an application, `ui.hit_test`, and screen captures and screen text without a window.
In a project such a read follows the look setting for applications that are not listed. While
the project keeps away from an application, by a look setting of Deny or by a negative rule
about it, the read is refused and the reason names that application; reading one application or
window still works. On Windows, `ui.snapshot` and `ui.find` limited to `pid:N` follow the row
of that process's program. On Linux and macOS the broker cannot tell which program a window
belongs to, so a Deny row for a program without a driver is enforced only on Windows. On the
other systems, a read that names such a program follows the look setting for applications that
are not listed. `window.list` and `app.list` stay available, because they give the references
that name one application, so the titles of open windows remain visible to the client.

### Task limits

A session may work under a limit that narrows the project policy for one task: only some
applications, only some folders, or looking only. A limit can be narrowed again but not
widened, and a session under a limit cannot move to another project to leave it. With a folder
limit, a change whose target is unknown or outside those folders is refused.

### Where policies live and who can change them

Each project has two files in Semwright's private state directory, under `permissions/`: a
working file and the copy the owner last confirmed. Only the confirmed copy has authority. An
edit that removes authority applies at once; an edit that adds any waits until the owner
confirms the listed changes in Semwright. If the project folder is moved, the whole policy is
put on hold and every operation asks until the owner confirms it again.

The rules in force when an operation is about to run decide. If the owner changes a rule to Deny
while an approval question is open, the answer to that question does not let the operation run.

The audit log records, for each operation of a session that works in a project, the project,
the digest of the policy in force, its verdict and the rule that applied. Decisions read
`allow_under_project_policy` or `allow_under_task_permission` when a question was removed.

### The permissions window (Windows)

**Permissions…** in the tray menu opens a window with one page per project. It shows what the policy
allows, one permission per row with its choices at the right (looking and making changes per
application, and each kind of effect: files, rendering and exporting, code and publishing, and the
screen, mouse and keyboard), the rules remembered from approvals with how often and when each was
last used, and any change that waits for the owner. A rule unused for 30 days asks whether you still
need it. Each rule can be suspended, resumed or revoked. A rule stopped by an integration update was
written for the earlier version, so it can only be revoked: choose **Remember for this project** the
next time Semwright asks to keep it for the new one.

Edits to the policy rows apply only when you press **Save**, in the bar that appears at the bottom
with what is not saved yet. A change that adds authority, made by editing the working file or by
choosing **Set up permissions** on the first-run card, is shown as a list of changes with **Confirm
changes**; until then the project keeps its current policy. Only what the window shows is saved: if
the project changed after you looked, nothing is saved and the window asks you to look again.
Choosing **Set up permissions** opens this window on the new project without taking focus.

The **Always blocked** section lists the negative rules Semwright can enforce: never delete, never
overwrite existing files, never leave the project folder, never publish, never run code, never
install extensions, never use the clipboard, and never use one of the project's applications. A
negative rule wins over every row, remembered rule, permission and approval: the operation is
refused without asking.

These rules apply to commands whose effect Semwright knows. Clicks and typing in an application
follow the rows above instead: pressing **Delete** inside a program, or sending a form on a web
page, is not a delete or a publish for these rules. "Never use" an application that has a driver
covers the commands of that driver; clicks in its window follow the rows for other applications.
"Never use" a program without a driver covers looking, clicks and typing in its windows. "Never
delete" refuses every command classed as destructive, which includes some that do not delete a file:
`driver.blender.file.open`, for example, replaces what is open in Blender. Like every limit here, a
negative rule covers only what goes through Semwright.

**Programs without a driver** have their own section. A program that operations in a project reached
through its windows or UI elements since Semwright started is listed there with **Add**, and follows
the rows for other applications until you press it; its own rows start at Ask. Looking at it can be
allowed, asked about or denied. Changing something in it is free-form input, so that row offers only
Ask and Deny. **Remove** puts the program back under the rows for other applications.

Like the approval card, the window takes only real mouse clicks: a click another program sends or
injects does nothing. Buttons wait a moment after the content changes, so a double click cannot
confirm something you have not read. macOS and Linux have no permissions window yet.

### What this does not cover

Semwright governs only what goes through it. An agent that also has its own terminal or file
tools can still use them, and a process running as the same user can rewrite the policy files:
the confirmed copy detects an edited working file, it does not stop that. Keeping an agent to
Semwright alone, or running it under another account, closes that gap; Semwright does not do
it for you.

### What Semwright can guarantee

A driver is not the same as a safe operation, and Semwright governs only what passes through its
broker. Every rule, card and policy row has one of four levels that says how much Semwright
knows about the operation. The approval card and the commands below name it. The permissions window
says it in a sentence above the rows where Semwright knows less, those about visual interaction:

| Label | What Semwright guarantees | Where it applies |
| -- | -- | -- |
| Verified effect | Checks concrete properties of the result. | Bounded Blender and Godot workflows with effect checks. |
| Typed operation | Knows and restricts the command and its parameters, but does not check the result. | Driver operations: Blender, Godot, Figma, LibreOffice, MLT, Motion. |
| Visual interaction | Restricts the window and the interaction, but knows little about the consequences. | Accessibility, text recognition, keys and clicks by position. |
| Outside Semwright | Nothing. The agent client or the operating system decides. | The agent's own terminal and file tools. |

Semwright offers a rule only at a precision its route can enforce. When a route cannot enforce a
narrow rule, the rule is not offered; it never turns silently into a wider one.

### Asking about project permissions

These commands answer questions about the permission policies before anything runs. They are
broker commands, so they work from the CLI and, through `semwright_execute`, from MCP clients;
an agent may use all of them:

| CLI | Broker command | What it does |
|---|---|---|
| `semwright permissions use PROJECT [--read-only]` | `permissions.project.use` | Works in a project under its confirmed policy for this session |
| `semwright permissions check CMD...`, `--steps-json`, or `--intent` | `permissions.check` | Sorts a task's steps into needed, optional, forbidden, unknown and allowed |
| `semwright permissions explain CMD --args-json` | `permissions.explain` | Explains one decision layer by layer |
| `semwright permissions list` | `permissions.list` | Lists rows, "never" rules and remembered rules with their use |
| `semwright permissions revoke RULE... [--suspend]` | `permissions.revoke` | Removes or stops remembered rules |

`check` and `explain` resolve every step with the same decision `execute` makes (global policy,
then the project policy and any task limit) and execute, approve and record nothing. A step is:

- **needed** when it is required and would ask the owner. Only these are proposed by default.
- **optional** when it is an alternative, or marked optional, and would ask.
- **forbidden** when a policy refuses it. No approval lets it through.
- **unknown** when what it would touch is only known when it runs, for example a route that
  still needs a live reference.
- **allowed** when it runs without a question.

`compatible` is `yes` when every required step is allowed, `no` when a required step is
forbidden, and `partially` otherwise. `needs_interactive_desktop` says whether some step uses an
accessibility or pixel route, or moves input, focus, the clipboard or reads the screen, and so
needs a real unlocked desktop. With `--intent`, the route Semwright would select is the required
step and the other routes are optional alternatives.

Each step also carries its guarantee level (verified effect, typed operation, visual interaction),
and every report repeats that Semwright governs only what goes through it: an agent with its
own terminal or file tools can still act outside it.

For a step that asks, the report shows the exact rule the owner could remember for the project,
built from the same fields that decide what the rule covers, or says why the step asks every
time (destructive, secret, code and privilege classes, and deleting, running code, publishing
and installing). A global denial is never resolvable from a project.

`permissions.project.use` only relaxes operations the broker itself places inside the project.
A task limit passed with it can only narrow, binding the same project again keeps the limit,
and a session under a task limit cannot switch to another project. Naming a new project with a
`--root` folder asks the owner how it starts, at most three times per session; after that a new
project waits until the owner sets it up. The name a client gives is only its label for the
project, not an identity: a setup surface shows it as the client's label next to the folder
the broker resolved, and the folder is what the policy covers.

`permissions.list` shows an agent which operations skip a question in the current project.
That is the purpose of the report, so give a project only the rules you are comfortable with an
agent knowing about and using.

None of these commands can give a project more permissions. `revoke` only removes or stops
rules and ends every session permission issued under them; adding, resuming or widening a rule
is the owner's decision in a Semwright window. A policy the owner has not confirmed is never
used by these reports.

## Replacing a file that already exists

Creating a file and losing one are different decisions, so `filesystem.write` and
`artifact.handoff` ask before they replace a file, also when `confirm_mutations=false`. The
question says that the current contents will be lost, has the risk class `destructive` and is
never covered by a session permission. `permissions.check` and a dry run report it in advance.

There is no question when:

- nothing exists at that path;
- the same session wrote the file and its contents have not changed since;
- the copy is the one the owner just approved by adopting a governed Blender plan.

An answer covers only the contents that were there when the question was asked. If someone saves
the file in the meantime, the write fails with `Conflict` and their version stays. Semwright
compares the contents immediately before replacing them, so a save in that last instant, between
the comparison and the replacement, can still be lost. A file that appears between the check and
the write also stays: a new file is published without replacing, or, on macOS, after looking again
immediately before writing.

A file that cannot be compared is not replaced: above 64 MiB, or when reading it fails, the write
is refused without a question. In a folder granted for writing but not for reading, Semwright
cannot see what is there: the first write over an existing file fails with `Conflict`, and sending
it again asks the owner. That question says that changes saved there before the answer will be
lost too. For the same reason, a session that rewrites its own file there is asked every time.

`overwrite:false` on `artifact.handoff` never replaces a file and never asks.

Files that an application driver writes, such as a Blender render, follow the rules of that
driver's own commands.

## Giving a task part of a document

Several tasks can work on one document, each on its own part. Start the MCP server of a task with
the places it was given, and repeat `--part` for more:

```sh
semwright-mcp --part blender=Attic --part "blender=Attic Props"
semwright-mcp --part "libreoffice=budget.ods#A1:B8"
semwright-mcp --part "godot=res://main.tscn#Shelf"
```

| Application | A place is |
| --- | --- |
| `blender` | a collection of the open file, with the collections below it |
| `libreoffice` | a spreadsheet of the driver workspace, or some of its cells after `#` |
| `godot` | a scene, or a node of it after `#`, with every node below it |

Before a change of that application runs, the broker looks at what it reaches:

- A change that stays in those places runs as the policy says.
- A change that reaches anything else asks you first, and the question names it. No policy, project
  rule or session permission answers that question, and it cannot be remembered.
- When the broker cannot tell, you are asked too. That is always the case for a change that does
  not go through the driver of that application:
  - the built-in `blender.*` commands, which work in the Blender you have open, and the
    `governed.*` ones, placed in the application of their profile's adapter; a profile without
    an adapter, or with one for an application that has no parts, names none, so its changes ask
    whatever part the session has;
  - the application's window, and typing, clicking or closing a window when Semwright cannot name
    the program behind it, which on Linux and macOS is always the case;
  - an imported MCP tool or a plugin, whatever it is for, because nothing says which application
    it is connected to. A tool that you reviewed as read-only does not ask.

In Blender the driver answers, because it knows what else uses a material, a mesh or a parent, and
the settings of the scene count as outside. What follows an object of the part, such as another
object that hangs from it, counts only when the change can reach it: moving a table asks about the
lamp that hangs from it, painting the table does not. When the driver cannot tell, it counts. What
the task made since it opened the file is its own.
An object that is also in a collection outside the part counts as outside, and a few commands, such
as `driver.blender.effect.apply`, cannot be placed. A change that names something that does not
exist fails without a question.

In LibreOffice and Godot the broker reads the request. In LibreOffice it places setting a cell, and
the commands that only make a new file. In Godot it places creating, moving, changing and
removing nodes, setting up a light, a sound, a body or a text, the cells of a map, and saving the
open scene without its external resources, when the task has a place in that scene. Every other
change asks, such as an animation or a material, because it can be kept in a file that other scenes
use. A Godot node is looked for in the scene that is open in the editor, and only while one project
is connected.

`permissions.part.use` does the same for the current session. A part never allows anything, so an
agent may set one for itself; it can only drop places from it afterwards, also after you stop its
work. If the server cannot set the part, it runs nothing. `permissions.check` reports these changes
as `unknown`, because what they reach is only known when they run.
`driver.blender.semantic.outside` answers it for Blender without making the change.

In Blender, a change can stay inside the part and still take the project from everybody: a scene
that saves in a second can be too heavy for any Blender to open. So before a task with a part saves
over a file, a second Blender with the same limits opens a copy and plays the scenes that the task
can have changed, which takes about a second for an ordinary scene. If it cannot in 25 seconds, you
are asked before the file is replaced; in an unattended run nothing is saved. A scene that was
already too much for that Blender without the change cannot be compared, so each save of it asks.
The check looks at some frames of a scene, not at every one, so it cannot catch
every case. `driver.blender.file.still_opens` answers it without saving.

A part holds the session that has it and nothing else. Another client, a session without a part,
or a program that the agent can run outside Semwright is not limited by it, so give every task that
shares a document its own part.

A part is about what a change reaches in the document. It does not limit which files the task reads
or writes; the filesystem roots and the driver workspaces do that, and
[replacing a file](#replacing-a-file-that-already-exists) has its own question. Reading the whole
document stays allowed.

## Cross-root artifact transfer

`artifact.handoff` never accepts host absolute paths. It requires two parameterized filesystem
authorities: `filesystem.read:source_root` and `filesystem.write:destination_root`. Policy
resolves those requirements against the request's named grants independently, so read authority
on one root cannot satisfy write authority on another. Base denies such as `filesystem.read`
or `filesystem.write` also deny their parameterized forms.
