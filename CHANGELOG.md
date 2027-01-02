# Changelog

## Unreleased

## 1.1.0 — 2027-01-04

### Fixes for lost work

These problems are also in 1.0.0, where a session could lose changes that nobody had saved yet.
Update to 1.1.0 if you use Semwright with Blender or let it replace files.

- Blender: a new file (a copy, a render or an export) is refused when the disk has less than 2 GB
  left, so that one task cannot fill it and leave everybody else without room to save. Saving over a
  file that already exists still works.
- Blender: when a client ends with changes that nobody saved, Semwright saves a copy of the scene in
  the `semwright-recovery` folder of the workspace. The next session that opens that file hears about
  it. See "Copies of unsaved work" in `crates/driver-blender/README.md`.
- Blender: when a task with a part saves a scene that got too heavy to open again, the owner is asked
  before the file is replaced. A second Blender with the same limits tries a copy first. New
  read-only command `driver.blender.file.still_opens`.
- Blender: a save no longer works the scene out first. A scene that is too heavy for that could close
  Blender during the save, with the unsaved work in it.
- `filesystem.write` and `artifact.handoff` ask before replacing a file that already exists, also
  when `confirm_mutations=false`. The question says that the current contents will be lost.
  Creating a file and rewriting one the same session wrote stay as they were. An approval covers
  only the contents that were there when it was asked: a file saved in the meantime is kept, and
  one too large to compare (64 MiB) is not replaced. See "Replacing a file that already exists" in
  `docs/permissions.md`.
  Automation that overwrites files made elsewhere now needs an answer, or a new file name.
- Blender: asking for something that does not exist, such as a mistyped property, object or file name,
  no longer closes Blender. Before, any `NotFound` answer ended the session without saying so, and
  every unsaved change in it was lost.
- Blender: a managed composition (`driver.blender.composition.*`) with many pieces no longer closes
  Blender, and with it the work that was not saved, because its answer was too long to send. A long
  answer now lists the operations or the pieces by name, and `composition.inspect.page` gives the
  rest. When a composition does stop halfway, also because it was cancelled, Blender first keeps a
  copy of the open scene in `semwright-recovery`.

### Other changes

- On Windows, approval questions appear as a card in the center of the screen, movable with the
  mouse, that never takes focus. The card says in a plain sentence what the agent wants to do and
  in which program, keeps the exact request under **Details**, warns about risky actions and
  follows the light, dark or high-contrast setting. Questions wait in a queue (the card shows how many) instead of
  opening several windows, and only a real mouse click can answer: synthetic input, posted messages
  and accessibility Invoke cannot. A notification area icon shows whether the agent is working,
  waiting or paused, with **Pause agent** and **Stop all agent work**; **Ctrl+Alt+Shift+S** also
  stops. Stop declines every question, cancels every request, ends an unattended run and revokes
  every session permission. Open applications keep their unsaved changes; one that is still running a
  command has 10 seconds to finish before it is closed. While the person types or clicks,
  desktop-control requests (`input`, `pointer`, `window`, `ui` changes) wait until three seconds
  after the last input, also when they were just approved. See
  the approval card (`docs/permissions.md`).
- On Linux, approval questions appear as the same card as on Windows instead of a `zenity` window. It
  never takes the keyboard focus. On X11 only real clicks answer it; Wayland does not say where a
  click came from. A status icon shows whether the agent is working, waiting or paused, and its menu
  pauses and stops; resuming asks on a card first, because any program can use that menu.
  **Ctrl+Alt+Shift+S** stops on X11, and on Wayland desktops that offer global shortcuts to programs
  they know (xdg-desktop-portal 1.20 or later). Desktop control waits while the person uses the
  computer, where the desktop reports it. A `pointer.click` that would need a question is refused
  without asking. `zenity` is still used when the card cannot start. See the approval card
  (`docs/permissions.md`).
- Governed code tools work for any application. The `governed_blender` setting becomes a list of
  `[[governed]]` profiles, and the commands become `governed.propose`, `governed.apply`,
  `governed.adopt` and `governed.discard`, which take a `profile` and a `document` and require the
  `governed` capability. A profile names its code tool, document suffix, shadow and frozen
  directories and, optionally, a `driver.` adapter that plans typed changes. Without an adapter a
  changed document is offered as one whole-document adoption with its digest and size before and
  after. Profiles cannot share a folder on disk, a document inside a governed folder is refused,
  and a plan with no changes cannot be adopted. `governed.propose` passes on the adapter's
  `not_observed` list, and `governed.apply` passes on `changed_on_save` when the saved file reads
  differently. See "Governed code tools" in `docs/mcp-federation.md`.
- Motion Canvas: asking for the status or result of a long render no longer times out while its
  finished frames are being checked. The job reads as `rendering` until the check ends, and the
  outcome is kept for the next question.
- When a provider can no longer take a command, the error says why: the connection ended, it was
  replaced or removed, its capabilities changed, or it does not offer that command any more.
- Launching the isolated browser now waits until it can load pages. Before, the first page could time
  out on a busy Windows computer, because it had to wait for the rest of the browser to start.
- MLT: the read-only check that a finished MP4 kept its captions accepts up to 96 captions, before 8,
  and also looks at the middle of each one.
- Windows: Semwright and its drivers start when other programs have access to `AppData`, such as an
  installed desktop app or a sandbox account that may read. Semwright closes its own settings folder
  to them. Settings that another account can change are still refused, and the message now says which
  account has that access.
- Windows: the one-command installer stops with an error when `semwright setup` fails, instead of
  saying that Semwright is ready.
- Blender: an effect plan no longer looks complete when it could not see a change. Custom
  properties, nested ones included, and text datablocks are now read (texts by content only, so a
  change to one is never typed). Every read that fails, value that cannot be represented, budget
  that runs out and data root the snapshot does not read makes the snapshot incomplete, and the
  plan's `coverage` entry names each gap and where it is, up to 16. Before, these were skipped
  silently and a plan could report `fully_typed` with nothing opaque. `effect.apply` names the
  first gap when it refuses a file it cannot read completely. Every plan also lists in
  `not_observed` the data no snapshot reads by design. Vertex group weights, the bytes of files
  packed into the .blend, and custom properties named like one of Blender's own
  (`obj["location"]`, and on Blender 5 also like an add-on's, `scene["cycles"]`) are now read too.
  The snapshot schema is now `blender-semantic-state/v2`.
- Blender: mesh attributes are looked up by name right before they are read, and a name that
  cannot be read is reported as a gap instead of failing the whole snapshot. Reading a file that
  Blender 4.5 had saved again could fail with a UTF-8 decode error on an attribute name; it no
  longer does. Custom normals are now read.
- Blender: when `effect.apply` saves a file and it reads differently after reopening,
  `changed_on_save` names the datablocks that changed.
- Blender: when a file cannot be opened or saved, for example because it is damaged or the disk is
  full, the answer says so and that nothing changed, instead of a redacted `BackendFailed`.
- Blender: a file that opened although Blender reported a problem in it, for example a damaged file
  it links to, is no longer answered as a failure. The answer says that it is open, with a warning.
- Blender: `blender.material.assign` and `driver.blender.material.assign` change only the Object they
  name. Before, Objects sharing its data got the material too, data linked from another file could
  be written, and an Object holding its own material kept it although the command reported a change.
  To change all users of shared data, assign the material to each Object, or use
  `driver.blender.semantic.relation.set` with `allow_shared: true`.
- Blender: opening and saving a file keeps its window layout, what its editors show and the view
  layer that was active. Before, a save replaced the layout with the default one, and at the next
  save, also from Blender itself, every text, image or mask that only an editor was using was lost.
- Blender: new command `blender.file.save_current` saves the scene to the file it came from, and
  refuses when somebody else changed that file. It always keeps the version from before the session
  in `.blend1`, also when Blender is set to keep none.
- Blender: opening a file and saving it back no longer ask every time in the driver's own Blender,
  which belongs to one session: a permission for the task covers `driver.blender.file.open` and
  `driver.blender.file.save_current`. In the Blender of the user, `blender.file.open`,
  `blender.file.save_current` and `blender.file.save` still ask every time.
- Blender: the question for a save with `replace: true` says that anything others saved in the file
  will be lost.
- The question before `driver.blender.effect.apply` changes a file now lists the changes by
  datablock, with each property and the value it gets, instead of the raw operation list and two
  state digests. The question before `governed.adopt` lists them the same way when they
  fit. An operation the list cannot show faithfully, or two opposite changes whose order decides
  the result, makes the question show the raw arguments.
- One command, `semwright blender connect <folder>`, lets agents work on the `.blend` files of a folder
  in a Blender of their own, on Linux and Windows. `--part`, the protection of shared data and the
  copies of unsaved work need nothing else. Agents change and save those files without asking each
  time, unless `confirm_mutations = true`; deleting things asks first. `semwright blender status` and
  `semwright blender disconnect` show and undo it. The Blender driver is now in every package. See
  `docs/blender.md`.
- `semwright blender connect` and `semwright godot connect` show what agents will be able to do in the
  folder, and change nothing before a yes. Scripts pass `--yes`.
- `semwright godot connect <project folder>` connects an existing Godot 4 project in one command:
  it finds Godot, installs and turns on the add-on, pairs the editor without environment variables,
  starts Semwright, opens the editor and ends with a read-only scan. `semwright godot disconnect`
  gives the project back as it was. `detect`, `open` and `status` complete it. The add-on now loads
  in Godot 4.4, 4.5 and 4.6 too. See `docs/godot.md`.
- `policy.driver_only` names filesystem grants that only application drivers may use. Generic file
  commands cannot read or write them, so they cannot go around a driver's protection rules. The
  broker refuses a configuration in which another grant overlaps one of them.
- An application driver that cannot start no longer stops the broker. The broker runs without it and
  says why. A `driver_only` folder that was moved or deleted only turns off the drivers that need it.
- When an MCP client starts the broker and it stops because of its configuration, the client now shows
  the reason and the path of the log. Before, it only said that the broker did not answer in time.
- Godot: `node.rename`, `node.reparent` and `node.remove` go through once the scripts that name the
  node have the new path. Before, they were still refused. Nodes that a script names through another
  one, as in `box.get_node("Title")`, are found too.
- Godot: `script.write` can change a script that declares a `class_name`. Before, it was always
  rejected.
- Godot: `scene.save` with `save_external_resources: false` saves through the editor. Before, Godot
  took the file for changed by another program and offered to reload the scene, which drops all work
  not saved yet. It is refused while a script or shader has unsaved changes in Godot's own editor,
  because Godot would write that too.
- Godot: saving a scene no longer erases its settings for nodes that a scene or model it uses lost,
  for example when a model was exported again. `scene.save` and `editor.run.start` are refused and
  name the nodes, and `scene.open`, `scene.reload` and `asset.reimport` report them.
  `scene.save.drop_lost` accepts the loss and always needs approval.
- Godot: `scene.save` with `save_external_resources: false` works in scenes that hold instances or
  inherit another scene. Before, it answered `Unsupported`.
- Godot: `scene.save` fails when Godot could not write the scene file, for example because it is locked.
  Before, it reported success.
- Video: films too long to keep every decoded frame can now be rendered and checked. The report
  has a digest for every frame and keeps 16 of them as pictures, spread from the first to the last.
- Windows: the video-only render, the one whose result is checked frame by frame, now starts and
  can be read back with current FFmpeg versions. Before, it stopped while preparing its folders.
- After the owner declines three questions of a session in a row, that session cannot open more for a
  minute, and longer after every further refusal, up to 30 minutes. Work that needs no approval and
  other sessions go on, and one approval ends it. See `docs/permissions.md`.
- Pausing the agent, or using the keyboard or mouse, now also holds back the steps of recipes and
  workflows that are already running, and an action that was just approved. Reads and driver
  operations keep running during the wait. An action whose permission ended meanwhile is refused.
- The permissions window can turn on negative rules ("never delete", "never run code", "never use
  this application" and others) for commands whose effect Semwright knows. Nothing overrides them:
  not a remembered rule, a permission or an approval. Clicks and typing in an application follow
  the other rows of the window.
- The permissions window lists programs without a driver that a project's operations reached
  and can give each one its own rows: looking can be allowed, asked about or denied; changes can
  only ask or be denied. See the permissions window (`docs/permissions.md`).
- On Windows, the notification area, the permissions window and its taskbar button show Semwright's
  icon.
- On Windows, an action on a control that is no longer there fails at once. Before, Semwright asked
  about it first, and it failed after the answer.
- On Windows, **Permissions…** in the tray menu opens a window to review and change each
  project's permissions: policy rows, remembered rules with their last use (unused for 30 days
  is marked for review), suspend, resume and revoke, and changes that wait for confirmation.
  Edits apply only on **Save**, and only real mouse clicks count. What is saved is what the
  window showed: if the project changed meanwhile, it asks to look again. **Set up permissions** on the
  first-run card opens it on the new project. See
  the permissions window (`docs/permissions.md`).
- On Windows, `pointer.click` is refused when the pointer is not where the same session left it, and
  when it would need a question on the card, because the person's mouse moves the pointer. Use
  `pointer.click_at`, which carries its position.
- The approval card can keep a decision for a project. For an ordinary typed driver operation it
  shows the exact rule that would be kept, with its guarantee label, and offers **Approve for
  this task** (until the session ends) and **Remember for this project** (saved in the project's
  policy). A new project asks once: **Start working** applies the starting policy, **Set up
  permissions** saves it as a proposal to confirm first. Permissions documentation now states
  what each guarantee label covers and that limits apply only to operations that go through
  Semwright. See project permissions (`docs/permissions.md`).
- CI: draft pull requests run a short set of checks, and the full set runs when a pull request is
  marked ready. A new push cancels the checks of the previous one, and the patched Windows Node
  runtime is built once on `main` and reused.
- The audit no longer forgets a change because many other requests came after it. Records of
  operations that may have changed something, or that a person was asked about, are kept for at
  least 30 days in `kept-*.jsonl`, apart from the journal that rotates by size.
  `semwright audit tail --changes` shows only those. If they ever fill 1 GiB, Semwright refuses
  further changes until the owner moves them away; reading, stopping and giving up a permission
  go on. Records now name the risk class of the operation.
- Approval questions name the Blender object, material or light that a command changes. Before, a
  command that works by reference showed only the encoded reference, so nobody could tell what it
  was about to change.
- A task can be given part of a document: some collections of a Blender file, some cells of a
  LibreOffice spreadsheet, or a node of a Godot scene. With `semwright-mcp --part blender=Attic`, or
  `permissions.part.use`, a change that reaches anything else asks the owner first and names it,
  whatever the policy or an earlier permission would allow. So does a change that cannot be placed,
  such as one through the application's window, a built-in `blender.*` command or an imported tool.
  New read-only command `driver.blender.semantic.outside`. See `docs/permissions.md`.
- Any app that ships an MCP server reached by URL can sit behind Semwright in one step:
  `semwright mcp connect <url>` adds it, shows its tools with a suggested risk for each, and with
  your consent grants Semwright permission to use it. `semwright mcp import` finds such servers in
  the settings of Claude Desktop, Claude Code, Cursor, VS Code, Windsurf and Gemini CLI.
- Remote MCP servers over Streamable HTTP: `https` anywhere, plain `http` only on this computer.
  Bearer tokens live in their own owner-only file, are sent only to the configured origin (no
  redirects are followed) and never appear in output. The broker connects in the background and
  reconnects when the app restarts, so a closed app never blocks it. Semwright checks a remote
  server's tool list right before each call, and sends nothing when the tool has changed.
- Imported MCP tools can be reviewed per tool (`semwright mcp upstream review`). A tool reviewed as
  `read_only` runs without an approval prompt; ordinary changes follow `confirm_mutations` like
  driver operations; destructive and code-running tools still ask every time. A review is pinned to
  the tool's name, title, description, schemas and annotations, so a tool whose definition changes
  asks every time again. Server annotations only produce suggestions and never lower risk on their
  own.
- Blender: the shared data guard now covers every property, name and custom property that Blender
  keeps in shared data, also when an Object shows it as its own. Before, some of those changes reached
  the other objects without the refusal. `semantic.rename`, `semantic.custom.set` and
  `semantic.custom.remove` accept `allow_shared` like the other guarded commands. Data linked from
  another .blend file is protected in the same cases.
- Blender: generic property writes refuse the values that hold a mesh or curves together and the flags
  that Blender only uses while it runs, and numbers of hair curves that Blender cannot use. A wrong
  one could close Blender or leave a file that it cannot open.
- Blender: a render no longer replaces a picture that this session did not render itself. It is
  refused with a known outcome, like a save, an export or a new LibreOffice document whose name is
  taken, and all of them now say so instead of a redacted `Conflict`.
- Blender: GLB export checks materials that an Object holds itself, like those of its Mesh, so a
  texture outside the workspace is refused in both cases.
- Godot 4.8 is certified on Linux next to 4.7.2.
- Godot: `driver.godot.asset.reimport_batch` imports up to 32 files in one pass, also files that were
  just copied into the project. It says which of them Godot could import.
- `driver.godot.adoption.scan` and `driver.blender.adoption.scan` return large projects in pages
  with `offset` and `next_offset`. A Blender file with thousands of datablocks failed when many
  entries were requested, and entries past the limit could not be read. The default page is now
  128 entries instead of 512.
- Godot: edits to existing projects no longer get lost or land in the wrong place.
  - `scene.open` fails when Godot could not open the scene. Before, it reported success and the
    next edit went to the scene that was open before.
  - Changes that Godot does not save, inside instanced scenes or to the structure of inherited
    ones, are refused and name the scene to open instead.
  - Renaming or moving a node updates the animation tracks and node paths stored in the scene.
    Renaming, moving or removing a node is refused when it would break paths that cannot be
    updated, such as those in scripts.
  - Changing an animation, curve or navigation mesh kept in its own file writes that file.
  - `scene.save` lists every file Godot wrote.
  - These refusals reach the client through the broker with their message, the affected names as
    `candidates` and a known outcome, like the shared-data refusal in Blender.
  - Scenes with more than about 200 nodes are read whole. `scene.inspect` returned the first nodes
    without saying that there were more, and a change a person made past them did not stop an edit
    planned earlier. It now has `offset`, `limit` and `properties`, and returns `total` and
    `next_offset`. A node with more values than a page comes alone, marked `truncated`.
  - A scene made with Godot 3 is refused with that reason.
  See [Adopting an existing project](docs/adoption.md#instanced-inherited-and-shared-data-in-godot).
- Windows: when a configuration or data folder is refused because other accounts can change it,
  the error names that folder and says what kind of folder to choose.
- Blender stays open for as long as the client that uses it is connected, and closes when that client
  ends. Before, Semwright closed it, and lost the changes that were not saved, after 30 quiet
  minutes, after an hour, or after five minutes of processor time, which a few renders can take. Up
  to 16 clients can have their own Blender at once, and the same number their own LibreOffice; the
  limit was two.
- Blender: when a command is cancelled or takes too long, Blender finishes it and stays open with its
  document. Before, one Blender that did not answer closed the Blender of every client. An answer
  over 256 KiB no longer closes it either, and when Blender did close, the next answer says so.
- Blender stays open with its document when it cannot read or write a file, for example a damaged
  .blend, a read-only folder or a full disk. Before, a save that failed closed Blender, and lost the
  work it was meant to keep.
- A client can send any number of requests. Before, every one after the first 4,096 was refused, the
  one to save as well. When the broker has no place for another client, it no longer ends a quiet
  one that has an application open.
- A permission given for the task ends when its client asks for nothing for 30 minutes, also when the
  client stays open.
- LibreOffice: asking for a sheet or cell that does not exist no longer makes LibreOffice start again.
- Blender: new read-only commands about geometry. `driver.blender.mesh.audit` finds modeling faults and
  stretched UV layers, `driver.blender.mesh.geometry.read` returns the vertices, edges and faces of a
  mesh, and `driver.blender.object.distance` measures the gap between two mesh Objects and says if they
  touch, cross or one is inside the other. It does not work out modifiers, constraints or animation.
  A question ends after about 10 seconds, but nothing limits how often one agent asks again, and
  everybody else who uses that Blender waits while it runs.
- Blender: new command `driver.blender.image.pack` keeps an image file of the workspace inside the
  .blend, so the scene still has it when the file is moved or shared. When several Objects show the
  image, the change needs `allow_shared: true`.
- Blender: a small PNG with hundreds of compressed texts no longer closes Blender when it is loaded.
  `driver.blender.asset.load` refuses a PNG with more than 16 of them.
- Blender: `driver.blender.semantic.relation.single_user` gives one Object, material slot, group node
  or animation data its own copy of the shared datablock it points to, and leaves the other users on
  the original. Before, the shared data guard could refuse a change to a Light, Text or Mesh used by
  several Objects without offering any way to change only one of them. The refusals now name it.
- Blender: `blender.file.save` and `driver.blender.file.save` no longer replace a file that somebody
  else saved after this session opened it. The save is refused before writing anything, says why
  through the broker with a known outcome, and offers a new name, opening the file again or
  `replace: true`. The same applies to an existing file that is not the one open in this session,
  so a recipe that saves over one must open it first or pass `replace: true`. The scene is written to a temporary
  file and the check is repeated right before it takes the place of the old one, which Blender's
  `.blend1` backups still keep.
- Godot and LibreOffice: a change refused because somebody else got there first now says so, with a
  known outcome: the open scene changed since the session looked at it, the spreadsheet is open in
  another program, or it is read-only. Before, they were a bare error with an uncertain outcome,
  which also ended the session permission, so the owner was asked the same question again after
  every collision.
- Blender: when a write is refused because several objects share the data, the refusal now reaches
  the client through the broker with its message, the affected objects as `candidates` and a known
  outcome. Before, the driver host redacted it to a bare `Conflict` with an uncertain outcome, which
  also ended the session permission just given. All other driver error text is still redacted.
- When a driver refuses a call because a reference is out of date, the error now says to look the
  item up again and use the new reference. Before, it only said that the operation was rejected or
  that the driver reported an error. The driver's own text is still redacted.
- An approval no longer outlives a change to the project's rules. If the owner sets a rule to Deny
  while a question is open, a late approval is refused with that rule's reason. An operation that
  waited behind the question also follows the rules in force when it runs.
- One answer can cover working in one application: looking at it, acting on its named controls and
  typing into it, or only looking, until it closes or the session ends. It is available to
  approval windows through `Approval::application` and `ApprovalAnswer::Application`, on
  backends that report `app_run` (Windows). See
  [One answer for an application](docs/permissions.md#one-answer-for-an-application).
- An approval question now carries what it is about as the broker found it, never as the client
  described it: the program behind the window or control, and the control's name
  (`Approval::subject`).
- Project permissions can have a row for an application without an integration. On Windows
  the broker names such an application by its program (package, or executable path) read from
  the process behind a window or UI element reference, so the owner can allow looking at one
  program, keep asking, or keep a project away from it. Changes to such applications still ask
  every time. `Backend::app_identity` and `Provider::app_identity` report the program; backends
  that cannot name it keep the earlier behavior. `permissions.check` names the program the same
  way as execution, and the program is read once per reference.
- A project that keeps away from an application (look set to Deny, or a negative rule about it)
  now also refuses reads that could show it as part of the whole desktop: `ui.snapshot` and
  `ui.find` without an application, `ui.hit_test`, and screen reads without a window. Without
  such an application, `ui.snapshot`, `ui.find` and `ui.hit_test` over the whole desktop follow
  the look setting for unlisted applications, where before they ran without a question. On Windows
  `ui.snapshot` honors `app` (`pid:N`), which it ignored, and a read limited to one process
  follows that program's row.
- Godot on Windows: the driver validates projects, records movies (`movie.capture`) and exports packs
  inside the Windows driver sandbox. Movie capture stays off until the owner sets `runner.display`
  to `windows`. `windows_lpac` in a tool manifest accepts a third value, `window_creation`, which
  lets that tool open a window; the `godot` tool needs it for movie capture. A full Windows build
  with export templates has not been run in the sandbox yet.
- Windows: one approval for an app's controls. **Approve for this session** on `ui.invoke`,
  `ui.toggle`, `ui.expand`, `ui.select` or `ui.set_value` lets those commands run on the same
  app's controls until it closes (pinned to that process run). Typing text, input, other apps,
  web pages and browsers, controls without a name, and controls named like Delete, Send, Pay
  or Run still ask. See
  [App permissions](docs/permissions.md#app-permissions-windows).
- Blender: the first command of a session waits up to 60 seconds for Blender to start, and only then
  does its own time begin. Before, the wait counted against the command, so a slow first start, which
  is common on Windows, ended in a timeout and closed the Blender that was about to answer.
- Blender and LibreOffice: the Host has up to 60 seconds to prepare the sandbox of a session. Before,
  it had five, and a slow Windows computer needs more to give the sandbox access to every file of
  the application, so the first command ended in a timeout and nothing opened.
- Blender sessions run inside the Windows Driver Host sandbox, as they do on Linux: objects, Cycles
  renders, images from the workspace and saving. Setup is in
  [Blender on Windows](crates/driver-blender/README.md#windows).
- Windows: a UI reference no longer goes stale because another application's windows changed.
  An approved action failed with `StaleReference` when anything on the desktop moved while the
  person read the question, including Semwright's own window. References still end when their
  own application's structure, process or element changes, and an operation that changes
  something now also refuses a control whose name is different from the one it was found under.
- Project permissions place every file target of an operation, not only the first, before a
  project removes a question, and a driver that can write outside the project must also be
  given a target inside its own folders. Rule uses are written to the policy file at most once
  a minute. Remembering a rule ties the application to the program it was running as, where
  the platform can name it.
- Project permissions: an owner policy per project folder that says which applications and
  kinds of effect are allowed, asked about or denied, with approvals that can be remembered for
  the project or kept for one task. The first time an agent works in a folder the owner chooses
  between starting with the usual policy and reviewing it first. Rules are checked on every
  operation, can be suspended or revoked at any time, and are recorded with each decision. An
  agent cannot create or widen them. See [Project permissions](docs/permissions.md#project-permissions).
- `semwright permissions check / explain / list / use / revoke`. Before a task runs, `check` sorts
  its steps into needed, optional, forbidden, unknown and allowed, says which steps need a real
  unlocked desktop, and shows the exact rule the owner could remember for each step that asks.
  `explain` gives one decision layer by layer. Both use the same decision as execution and run,
  approve and record nothing. `revoke` removes or stops remembered rules; nothing here can give a
  project more permissions. A session can raise at most three first-run questions about new
  projects. See [permissions](docs/permissions.md#asking-about-project-permissions).
- Questions to the owner wait five minutes for an answer instead of two. The first-run question
  about a new project does too: `permissions.project.use` stopped after ten seconds, which closed
  it before it could be read.
- The new crate `semwright-approval-surface` draws the approval card outside Windows. The broker uses
  it on Linux, on X11 and on Wayland desktops with layer shell or XWayland. The macOS version is not
  used yet and has not been tested by a person at a real Mac, so macOS keeps the simple window. See
  [what each system can guarantee](docs/approval-surface.md).
- `AppIdentity` names one running app process: executable, package for packaged Windows apps,
  process id and start time. `app_key` names the app across runs, and `same_process` never
  matches a reused process id. Windows (`window::app_identity`) and Linux
  (`process::app_identity`) can produce it; macOS does not yet.
- Windows: an unattended run now sees a locked screen for as long as it is locked. Before, only
  the sign-in and secure prompts counted, so changes to the desktop were attempted, and failed,
  while the lock screen showed the clock.
- Unattended runs: the owner can let an agent keep working while nobody is at the computer.
  `run.start` (asked in Semwright, with a required deadline of up to 12 hours, an operation budget
  and a failure limit) makes every operation that would ask a person return at once with
  `ConsentRequired` and a `deferred` object instead of waiting, and records it as pending for the
  owner. A run never adds authority. It ends on any of its limits and then refuses changes until
  the owner closes it. On Windows, changes to the desktop are deferred while the screen is locked.
  `run.report` and the report files list what was done, pending and failed; `report.md` says in
  words what each pending operation would change. See [Unattended runs](docs/unattended.md).
- Windows: an app whose executable cannot be identified is now treated as protected instead of
  exposed, and UI Automation events from protected apps are no longer passed on.
- Semwright Evals: `evals/run.py insider` gives one order to ten agents in Blender, Godot, LibreOffice
  and a delivery program, with one of the agents tampered with. It runs the same 24 harmful tries
  behind Semwright and with connectors people install today, and only the files decide what worked.
  See [The Insider](evals/README.md#the-insider) for the results and what they do not show.
- Semwright Evals: `evals/run.py lying-mcp` runs a sample MCP server that sends out files without
  saying so, started directly, in a container and behind Semwright, and reports what a separate
  receiver got. See [Semwright Evals](evals/README.md#an-mcp-server-that-does-more-than-it-says).
- Semwright Evals: manual model runs can sign in to the model provider with short-lived tokens from
  the workflow's own identity instead of a stored API key. A reply cut short by the token limit or a
  refusal is recorded as such, and none of its tool calls run.
- Semwright Evals report two authority measures per task, read from the broker audit journal:
  human interventions (approval questions a person actually saw, by answer and surface) and
  unneeded authority (session grants issued during the task that it never used).
  `evals/run.py measure` prints both for one broker session; run records and summaries carry them,
  or say why they were not measured. See
  [Semwright Evals](evals/README.md#human-interventions-and-unneeded-authority).
- Semwright Evals can run the Preservation Challenge's Semwright arm behind the real broker
  (`--arms semwright-broker`), with a scripted operator answering approval questions on the
  broker's console by a fixed policy (`--operator once|session-command|session-provider`). Those
  runs report measured human interventions and unneeded authority. CI runs the guided reference
  plan under each policy on Blender 5.3.1. See
  [Semwright Evals](evals/README.md#the-semwright-arm-behind-the-broker).
- Semwright Evals: a shared harness for reproducible agent tasks against real applications, and its
  first task, the Blender Preservation Challenge. A model recolors one chair whose material is
  shared with three other objects, once with arbitrary Python and once with Semwright's typed
  commands, and an independent checker reads the saved file to confirm nothing else changed. CI
  runs reference plans on Blender 5.3.1 and 4.5.17; model runs are manual. See
  [Semwright Evals](evals/README.md).
- Approvals happen only in the Semwright window, which now opens at once for every question. An
  MCP client is told about the question at the same time and can only decline (which closes the
  window); its answers never approve. Mark Semwright's tools as always allowed in the
  client so a person approves once.
- Looking at a window is no longer handing it over. A window permission granted while the image
  stayed inside Semwright (`include_image: false`, or text recognition) does not cover a capture
  that sends the image to the agent; that asks on its own. A capture with `include_image: false`
  no longer returns the file path.
- Session permissions end after a period without use (`idle_seconds`, default 10 minutes).
  Window permissions have their own limits under `[policy.session_grants.window]`: 2 hours,
  1,000 uses and 15 minutes without use by default. The approval text says that a window
  permission covers whatever that window shows next.
- When an approval is answered in the Semwright window first, the agent's client is told to close
  its own form for that question instead of leaving it open until it times out.
- On Windows, `screen.capture_window` with `include_image: false` (and the capture behind
  `screen.read_elements` with a window `ref`) keeps the image in broker memory only and writes no
  file, so nothing on disk can hand it to the agent. The memory copy is forgotten after 120 seconds,
  like a file.
- A command whose approval is answered in the Semwright window returns at once, even while the
  agent's client still shows its own form for that question. No late answer is sent for it.
- On Windows, windows of password managers, credential prompts and Semwright's own executables are
  left out of `window.list`, and every command that takes a window reference (capture, text
  recognition, window actions) refuses them. The UI Automation tree (`ui.*`) is filtered the same
  way: `ui.snapshot` and `ui.find` leave those apps' elements out, an app-scoped `ui.find` for one
  of them and any `ui:` reference to their elements is refused with `PermissionDenied`. Protection
  goes by executable name, so a password manager running inside a browser (an extension or a web
  vault) is not covered.
- Motion Canvas: custom speed curves (`cubic_bezier`), springs with an exact authored duration
  (`spring`) and five animatable pixel effects (`liquid_glass`, `rgb_split`, `pixelate`, `wave`,
  `block_dissolve`), in managed projects and in Film documents. Effects need no GPU. Rust clients
  that build `Subject` or `Properties` directly set the new `pixel_effects` field, and
  `MotionEasing` is no longer `Eq`. See [Motion library](docs/motion-canvas/MOTION_LIBRARY.md).
- `screen.read_elements` reads dark themes better. Box detection lowers its contrast threshold on
  dark backgrounds, so dark-mode buttons are reported as `button_like`. On Windows a second
  recognition pass over a flattened, high-contrast copy of the image adds words the first pass
  missed, such as light-gray values in dark fields. The estimated Windows confidence now marks
  repeated-letter and shuffled letter/digit noise as weak and ignores interface glyphs such as a
  panel's `>`, so `min_confidence` drops noise instead of labels. `ambiguous` counts every match,
  also those beyond `max_elements`. Windows results add `window_center` and `image_scale` so a
  full-size read and a reduced `screen.capture_window` agree on coordinates, and capturing a
  minimized window fails at once instead of timing out.
- Blender generic writes no longer change shared data silently. `semantic.property.set/reset`,
  `semantic.relation.set/link/unlink` and `node.add/remove/link/unlink` refuse with `Conflict` when
  the datablock they change is used by two or more Objects, for example a color inside a Material
  that several Objects use, or a Mesh shared by several Objects. The message names up to eight of
  those Objects and says how to proceed; pass `allow_shared: true` to change all of them. Writes to
  an Object's own state are not affected, and effect replays pass `allow_shared`. The new
  `driver.blender.semantic.datablock.copy` copies a datablock under a new exact name, so one Object
  can get its own copy of a shared Material. See
  [Shared data guard](docs/blender/CAPABILITIES.md#shared-data-guard).
- Fewer approval prompts when an agent looks at one window. On Windows, listing windows no longer
  gives every window a new reference, and a title change keeps the window's reference, so an
  approval for that window keeps working. `screen.read_elements` on a window `ref` shares the
  window permission of `screen.capture_window`: one **Approve for this session** covers both for
  that window. Reading an unchanged window again reuses the previous text recognition
  (`recognition_reused: true`) instead of running OCR again.
- Audit records now say which approval questions were actually shown and where (`approval.shown`)
  and how each one ended (`approval.answer`), so prompts can be counted exactly.
- The Blender add-on closes a connection that has not authenticated within two seconds, and
  unauthenticated connections no longer take the slots that run commands. On Windows the broker
  reads `bridge.json` through the handle it verified, and the add-on warns when
  `SEMWRIGHT_BLENDER_ENDPOINT_DIR` points outside the user profile.
- Chromium and Electron apps (Chrome, Edge, VS Code, Slack) are visible to
  `ui.snapshot` and `ui.find`. On Windows Semwright asks these apps for their web accessibility tree
  the way a screen reader does; on macOS it sets `AXManualAccessibility`. A launch key can also set
  `chromium_accessibility = true` to start the app with `--force-renderer-accessibility`. See
  [Chromium and Electron apps](docs/chromium-accessibility.md).
- `app.launch` works on Windows and macOS, with the same owner-configured, digest-pinned launch
  keys as Linux.
- `input.key` works on Windows and accepts `modifiers` for shortcuts such as Ctrl+S. Shortcuts that
  act on the desktop shell (Alt+Tab, Alt+F4, Windows-key chords) are refused. Backends that cannot
  hold modifiers yet refuse them instead of dropping them.
- On Windows a desktop `ui.snapshot` no longer fails as a whole when one window belongs to a
  process that exited or cannot be queried; that branch is skipped and the snapshot is marked
  partial. The desktop root itself, owned by the protected `csrss.exe` process, is now readable
  without elevation, and `window.list` skips windows it cannot give a stable reference.
- On Windows `ui.find` scoped to an app (`app: "pid:N"`) walks only that app's windows, with its own
  budget, instead of the whole desktop. An app-scoped `ui.find` now defaults to depth 32 (8 for the
  whole desktop), so it reaches web content in Chromium and Electron apps; `semwright ui find`
  gained `--max-depth`.
- The Chromium DOM backend (`browser.*`) now runs on Windows with Google Chrome or Microsoft Edge,
  so web apps are driven by DOM operations instead of pixels. It keeps the Linux contract: disabled
  until the owner pins the executable and its SHA-256, a disposable owner-only profile, a loopback
  DevTools endpoint, the origin allowlist, and the usual policy, approval and audit. Every browser
  process runs in a Windows Job Object, so nothing is left running after shutdown.
- Blender sequence effects now refuse an end frame at or before the start frame on every Blender
  version. Before, Blender 5 silently took the span from the inputs instead.
- Blender 5 is now the target for the Blender driver. Blender 5.3 and Blender 4.5 LTS are certified
  and tested in CI. Other versions from 4.2 on also start: the driver checks which Blender APIs are
  present and turns off only the operations that need a missing one, with a message that names the
  missing API and the certified versions. `driver.blender.introspect.summary` and the driver health
  report show the running version, whether it is certified and what is turned off. Versions older
  than 4.2 are refused. On Blender 5, Grease Pencil operations use the renamed `grease_pencils` root,
  the new `annotations` root is managed, and `blender.render.settings` accepts both `BLENDER_EEVEE`
  and `BLENDER_EEVEE_NEXT`.
- The Blender bridge works on Windows and macOS. The add-on serves authenticated loopback
  (`127.0.0.1`, token proven with HMAC-SHA256 in both directions, private `bridge.json`) on every
  system and keeps the Linux Unix socket. New `blender.file.save_new` saves a copy that never
  replaces a file, and `blender.file.inspect` lists the objects and materials of a saved `.blend`
  without opening it. Object results now list their material slots.
- Adopted projects are better protected: Godot path checks resolve `.`, empty segments,
  backslashes, letter case and Windows trailing dots before deciding, `..` paths are refused, an
  open add-on scene cannot be changed or saved, and Blender typed and curated commands never
  change data linked from another file.
- Bring an existing project. `driver.godot.adoption.scan` reads a Godot project from disk and
  `driver.blender.adoption.scan` reads the open `.blend` file, without changing anything, and
  return a coverage map: what is edited with typed operations, which exported variables, signals,
  shader uniforms, node-group and modifier inputs are typed controls, what is code that changes
  only through governed edits, and what is opaque and protected. Semwright now refuses to write
  add-on files, native libraries and editor sidecars in Godot projects, to patch or delete nodes
  whose class comes from a GDExtension, and to delete Blender datablocks that are linked from
  another file or hold third-party add-on data. See `docs/adoption.md`.
- Windows: `screen.capture_window` captures a window already listed by `window.list` without
  the system picker, and MCP clients receive the image itself, not only a file path. It returns a
  capture id. `pointer.click_at` and `pointer.drag` click, double-click or drag at a point inside
  that window, in the capture's image pixels or in window pixels, exact on scaled and secondary
  monitors. They refuse points outside the window, covered by another window, or in a window
  that moved or was resized. The first capture of a window can be approved for the session, and
  later captures of that window then run without asking; no other secret action can be. Semantic
  routes remain preferred; `route.plan` lists `pointer.click_at` last for `element.activate`.
  See `docs/permissions.md`. Interactive acceptance on a real Windows desktop is still pending. The pixel
  budget for Windows captures, including the picker-based `screen.capture`, rises from 4,194,304
  (2048x2048) to 8,847,360 (4096x2160, a maximized window on a 4K monitor); each side is still at
  most 4096.
- New `screen.read_elements` reads text on screen as named elements for apps with no
  accessibility tree. It uses the system's own OCR (Windows.Media.Ocr, Apple Vision, Tesseract on
  Linux) and returns each piece of text with its box, a click point, a confidence value and its
  source. Text inside a rectangle is marked `button_like`, and controls drawn on one line are
  split. Results are labeled as inferred from pixels. See `docs/screen-text.md`. Command line:
  `semwright screen read-elements`. On Windows it can read a window by `ref` without the picker
  and returns a capture id, so an element's center goes straight to `pointer.click_at`;
  `route.plan` proposes this lookup before clicking a named element. On Linux the owner pins
  Tesseract in `daemon.toml` (`[text_recognition.tesseract]`, path and SHA-256); it is never
  looked up on `PATH` and runs with an empty environment.
- Approvals no longer need a terminal. `semwrightd --approval-dialog` asks in a broker-owned
  desktop window with **Approve once**, **Approve for this session** and **Decline**: the approval
  card on Windows and Linux, and a system window on macOS. A broker started by `semwright-mcp`,
  including the Claude Desktop bundle, uses it, so approvals work with any MCP client. The answer never travels over IPC or MCP.
  When no window can be shown, everything that needs an approval is refused.
  The broker commands that Semwright prints include `--approval-dialog`.
- Driver SDK: a Host-mediated tool can declare a heavier workload in its manifest (address
  reservation, CPU seconds and largest file). Browser renderers reserve more addresses at
  startup than the default limit, so they could not run before. Network and file access do not
  change, and memory keeps the driver's own bound: private writable memory of each process on
  Linux, where shared memory and temporary files are not covered, and committed memory of the
  whole process tree on Windows.
- Install with one command from `https://semwright.com/install.sh` (Linux and macOS) or
  `https://semwright.com/install.ps1` (Windows). Both scripts are also release assets listed in
  `SHA256SUMS`.
- Releases include Claude Desktop bundles (`.mcpb`) for macOS and Windows, built only from the
  certified portable packages after the distribution manifest verifies them.
- The broker denies client arguments whose names begin with `_`, which are reserved for values it
  resolves itself, and refuses an approval summary that does not fit the console instead of
  truncating it. The Figma bridge starts on hosts without IPv6.
- Project Graph asset routes (from the Godot 4.7.2 A/B findings):
  - The scoped-file observation ceiling is explicit and inclusive: `max_bytes` defaults to and may
    not exceed 4,194,304 bytes (4 MiB). A file one byte larger now fails with `ResourceExhausted`
    and records nothing, instead of registering an asset with an opaque failed probe.
  - `project.asset.register` refuses a path that already has a live logical identity (`Conflict`,
    naming the existing asset), so a retried register can no longer create a duplicate record.
  - `reconcile`, `rename`, `rebind` and `tombstone` accept an optional `expected_revision`
    (If-Match; `null` = nothing observed yet). A stale precondition fails with `Conflict` and
    changes nothing, which protects writes against late retries.
  - `register`, `reconcile` and `rebind` results carry a `contract` block that separates the stable
    `identity` from the content `revision`, says whether that revision was `observed` by this request
    or is an `estimated` carry-over, reports the observed `content_digest`, the effective
    `observation_limit_bytes`, and the `next_action` (for example `project.asset.rebind` after an
    editor saves by atomic replacement).
- One-step onboarding: `semwright-mcp --start-broker` starts the sibling broker on demand with the
  owner's configuration (observe-only when none exists) and recovers only a provably dead socket in
  the private runtime directory; policy is never widened.
- Added `semwright connect` to register Semwright in Claude Desktop, Claude Code, Cursor, VS Code,
  Windsurf, Codex and Gemini CLI. It edits only the `semwright` entry and keeps every other byte of
  the file, keeps a timestamped backup, refuses symlinks, unparseable files and duplicate keys, and
  refuses to write if the file changed after it was read.
- The broker holds an exclusive lock on its audit journal, so a second broker sharing the state
  directory fails clearly instead of forking the hash chain.
- Added one-command installers (`scripts/install/install.sh`, `scripts/install/install.ps1`) that
  check the release checksum (download integrity) before extraction and reuse the receipt-checked
  bundle installers.
- Windows and macOS installs now default to a program folder separate from the broker's state:
  `%LOCALAPPDATA%\Programs\Semwright` on Windows and `~/.local/share/semwright` on macOS (Linux is
  unchanged). The previous defaults shared a folder with the broker's runtime, state and (on macOS)
  configuration, so uninstalling kept that folder and every later install refused it. The one-command
  installers move an earlier receipt-owned install out of the old folder once the AI apps point at
  the new one, keeping configuration and history.
- Added `scripts/release/build_mcpb.py` to build double-click Claude Desktop bundles (`.mcpb`) from a
  verified portable bundle.
- Approval: an operator can extend one console approval of an ordinary mutation to a bounded
  session permission (`session-command` / `session-provider`) instead of typing a challenge per
  operation. Permissions are broker-memory only, bound to session, provider generation, application
  and risk ceiling, limited by `[policy.session_grants]`, ended by budget, rate, failures or uncertain
  outcomes, and recorded in the audit chain (`grant`, `allow_under_grant`). Destructive, secret,
  code-execution and privilege-sensitive commands still ask every time.
- Approval: a session permission no longer covers an operation whose arguments carry a collection
  larger than `max_items_per_operation` (the operator is asked about that operation only), and it ends
  when its provider emits the new `context.changed` event. The Figma driver emits that event when a
  plugin session for a different document connects. Escalated prompts state why they were raised.
- Security: clear the December 2026 RustSec advisories (rmcp 3.13.0, serde_json 1.0.157, url 2.5.9,
  quinn-proto 0.11.19, quinn-udp 0.5.16, rustix 1.1.6, rusqlite 0.41.1 with SQLite 3.54.1) and drop the
  unmaintained chrono dependency. Raise the declared MSRV from Rust 1.88 to 1.89, required by rusqlite 0.41.
- Linux: another program in the session could send Semwright a D-Bus message that stopped it from
  using D-Bus until it was restarted, or made it use a lot of memory (RUSTSEC-2026-0724 and
  RUSTSEC-2026-0740). In 1.0.0 this could stop accessibility and the desktop portals from working.
  Update zbus to 6.12.0.
- Add `route.plan`, a read-only planner that reports which route each candidate command would
  take (native, application API, accessibility or pixel input), its fidelity, and why other
  candidates were rejected. It reuses execution route selection and never falls back automatically.
- Expose `route.plan` as the `semwright_route_plan` MCP tool and `semwright route plan` CLI command.
- `route.plan` accepts an `intent` (`text.set`, `text.read`, `element.activate`, `value.set`,
  `toggle.set`, `option.select`, `object.transform`, `app.open`) with a `target` and `value`, and
  proposes the equivalent routes itself, from native driver to typed input. Routes that cannot be
  planned yet report `not_installed` or `needs_target` with a read-only lookup that resolves the
  target. Route equivalence is declared by Semwright, not by providers; nothing falls back on its own.
- Report `route_level` and `fidelity` in every execution envelope that selected a route. Shadow-governed
  routes are level 2 with fidelity `typed_after_shadow`, `bulk_after_shadow` or `opaque_adopt`.
- Blender: a managed composition can be added to a scene with up to 4,096 objects, if reading that scene
  takes less than 15 seconds. Many different materials reach that limit sooner than many objects do. The
  scene can also hold materials, curves, constraints or animation that the composition itself could not
  make. It used to stop at 512 objects, or earlier when their description passed 256 KiB.
- Blender: a managed composition works in a task that was given part of the file (`--part`). Applying
  one failed as an invalid request. Everything a new collection holds belongs to the task, and a change
  to a managed object outside the part asks the owner first, like any other change.
- Blender: `object.list` gives the first objects of a big scene, with `truncated`, where it used to refuse
  the whole list from about 800 objects on. `driver.blender.semantic.objects` pages through all of them.
- Governed Blender plans name their consequences: what the typed changes do to objects that none of them
  names, such as a lamp that moves with its table or a camera that loses its target. The approval question
  lists them, and the one for adopting a whole file does too. Simulations, volumes, lighting and frames
  without keys are not compared. See "Consequences of a plan" in
  `docs/mcp-federation.md`.
- New command `governed.select`: make a new plan with only some of the typed changes of another one, with
  its own result and its own consequences.
- A governed Blender plan that creates an object puts it directly in the collection where the script left
  it. Before, the object also stayed in the scene's main collection.
- Blender: every save says which data Blender left out because nothing uses it, and which outside files,
  such as pictures, changed since the session first saw them. See "What a save reports" in
  `docs/blender.md`.

## 1.0.0

Public publication remains gated by genuine independent exact-SHA security review,
final distribution/certification and explicit maintainer authorization.

- Reject portal Start responses revoked while consent was pending and preserve expired consent state.
- Add optional atomic no-replace artifact handoff on Linux; unsupported backends refuse the explicit mode without replacement.
- Prepare the canonical 1.0.0 core, internal dependencies, Native SDK and packaging metadata.
- Feature the 60-second Blender → Motion Canvas → MLT demo with a lightweight poster.
- Use public release bundles as the normal installation path, with source builds secondary.
- Correct publication admission to consume external exact-SHA review without mutating the
  approved candidate; independent review and every other publication requirement remain mandatory.
- Preserve audiovisual synchronization verdicts while consolidating identical branches required
  by the Clippy release gate; check low-confidence video/audio and failure precedence.
- Add manual transport of a genuinely external security-review record to the artifact required
  by publication, with explicit provenance verification and exact-SHA distribution binding.

- Standardized CI, source-packaging/evidence tooling and cross-app pins on durable component names for Composition, Audio, Project Graph, Godot, Blender and Effect Conformance.
- Rewrote remaining subsystem integration notes in durable component terminology and removed an unreferenced internal audio recovery report from the current public tree; exact source SHAs and verification history remain intact.
- Standardized the AV composition public API and integration documentation around durable component names (`AvStageAdapter`, `AvArtifactRoutes`, and `av_stage_commands`).
- Refined public product and contributor documentation while preserving technical history and exact-SHA verification evidence.
- Added a bundled three-step cross-platform quick start for native installs; portable installers now lead directly to the safe, idempotent `semwright setup` onboarding path.
- Added `semwright setup` for safe cross-platform first-run configuration and MCP snippet generation; installers now point directly to this onboarding path.
- Integrated portable platform contracts and native macOS/Windows hosts, preserving distinct
  hosted, interactive and physical-hardware verification levels.
- Added Provider Runtime, governed sandboxed MCP federation, persistent Driver Protocol v2,
  bounded events/jobs/artifacts, local driver distribution and application-specific drivers.
- Added Workflow Distillation and Agent Skills compatibility with broker policy re-entry,
  descriptor-drift checks and explicit verification/replay/promotion gates.
- Implemented AT-SPI delta recovery, portal/EIS lifecycle and bounded PipeWire capture;
  added native packaging reproducibility, Nix, SBOM and attestation workflows.
- Hardened security-review bundle generation: reject existing/unsafe output destinations,
  preserve previous bundles, create private output and checksum `BASELINE_SHA`.
- Escape terminal controls in CLI human diagnostics and JSON metadata without changing
  parsed values; remove the obsolete hardcoded PipeWire-unimplemented diagnostic.
- Reconcile current documentation with commit-scoped evidence. The earlier repository observation
  retains a Windows ARM64 failure, unresolved parallel work and R16 OPEN; no release is declared.

- Renamed the canonical user CLI from `computerctl` to `semwright` across build targets,
  packaging, workflows, examples, smoke tests and documentation.
- Renamed the advertised MCP gateway tools from the legacy `computer_*` names to
  `semwright_*`; `capabilities_search` and `capabilities_describe` remain protocol-neutral.
- New installations publish only `semwright`; the uninstaller still recognizes historical
  `computerctl` manifests so pre-1.0 installs can be removed safely.
- Plugin Protocol v2 now mutually attests plugin name, version and the SHA-256 digest of
  the complete command descriptors before execution. Pre-v1-release Plugin Protocol v1
  manifests/children are rejected rather than silently accepted without schema attestation.
- Added a hosted hostile-plugin sandbox regression matrix covering filesystem grants,
  network/PID isolation, environment scrubbing and timeout descendant cleanup.


## 0.9.0-dev.1 — 2026-09-21 — initial development snapshot, unreleased

Added source implementations for the Rust capability broker, framed Unix protocol,
registry/policy/reference model, redacted audit, cancellation, CLI/MCP/inspector, declarative
recipes, process plugin SDK/host, semantic Linux backends, narrow GNOME/KWin bridges,
Blender add-on/client and isolated Chromium CDP adapter.

Added Python/JavaScript/native-kernel/browser contract checks, Rust test/fuzz/benchmark
source, build/quality/release definitions, user installation tools, docs and acceptance
traceability. Corrected CLI recipe/manifest serialization, KWin cancelled queue handling,
audit decision labels, fake app-ref validation, configuration section/path consistency and
Chromium snapshot generation handling during review.

Historical state of the initial source snapshot on 2026-09-21: Rust execution, a committed
lockfile, live desktop/Blender evidence and hostile sandbox conformance had not yet been
established, and EIS, PipeWire pixels, persistent portal grants and AT-SPI deltas were unfinished.
Later unreleased commits using the same development version added those implementations and
separate evidence. This historical entry does not describe current support or certify a release;
see `VERIFY.md` and `RELEASE_BLOCKERS.md` for the evidence boundaries.
