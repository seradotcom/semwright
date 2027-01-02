# Blender

There are two ways to let agents work in Blender:

| | [Connect a folder](#connect-a-folder) | [Your open Blender](#your-open-blender-first-task) |
| --- | --- | --- |
| Agents work on | the `.blend` files of a folder, each task in a Blender of its own without a window | the scene in the Blender window you have open |
| Without asking you | agents change and save the files of the folder; deleting things asks first | agents change the open scene, render and save new files; deleting objects, opening another file and saving over one ask first |
| Limits | a task can be kept to its collections with `--part`; data that others share is protected; unsaved work is copied when a task ends | the workspace folder |
| Systems | Linux and Windows | Linux, Windows and macOS |
| Starts with | `semwright blender connect <folder>` | `semwright blender install-addon` |

Choose the first for work you hand over, the second to work together on what you see. You can use
both, with different folders.

## Connect a folder

```sh
semwright blender connect <folder with .blend files>
```

It finds Blender, copies it to a private folder, gives the Blender driver access to the folder,
starts Semwright and starts a real Blender once, to see that it works. If it does not work, everything
is put back as it was. `--dry-run` shows what would change without changing anything, and `--json`
prints a machine-readable result.

| Command | What it does |
| --- | --- |
| `semwright blender detect` | Lists the Blender versions on this computer. |
| `semwright blender connect <folder>` | Connects a folder. Running it again updates the connection. |
| `semwright blender status` | Shows the connected folder and whether Semwright can use it. |
| `semwright blender disconnect` | Undoes the connection. Your files stay as they are. |

**Agents can change and save the `.blend` files of this folder without asking you each time.** Deleting
things, such as an object or a modifier, and saving over another file ask first. The command shows
this and changes nothing before you say yes. Without a terminal, or with `--json`, it stops and needs
`--yes`. Connecting the same folder again allows nothing new, so it does not ask. The question is
there so that you know what you allow; a program that can run commands as you can also pass `--yes`.
You can narrow it:

- Give each task its part of the file, for example with `semwright-mcp --part blender=Attic`. A change
  that reaches anything else asks you first.
- To be asked before every change, set `confirm_mutations = true` under `[policy]` in `daemon.toml`
  and restart Semwright. That applies to every application, not only to Blender.

Keep a copy of files you cannot replace, or connect a folder that holds copies. See
[Giving a task part of a document](permissions.md#giving-a-task-part-of-a-document) and, for what
agents can do, the [Blender driver](../crates/driver-blender/README.md).

- **One folder at a time.** Connecting another folder takes the place of the first one, and the
  command says so. Folders inside the connected one are part of it.
- **The folder is reserved for the Blender driver.** Generic file commands cannot read or write it.
  `--allow-file-access` lifts that. If the broker configuration already grants the folder, one above
  it or one inside it, the command stops before it changes anything and names the grant.
- **Which Blender.** The newest certified one, or the one you name with `--blender <file>`. The
  sandbox needs a complete release in one folder, which is what blender.org, Steam and Snap give you.
  The packages of Linux distributions and Flatpak spread Blender over the system, so the command
  refuses them and says what to install.
- **The copy.** It takes about 1 GB, so the command first checks that the disk keeps 2 GB free. An
  update of your Blender does not change it; run `connect` again to use the new version. If the copy
  is damaged and Blender no longer starts, `disconnect` and connect again to replace it. Your own
  Blender, its settings and its add-ons are not touched, and agents do not get them.
- **macOS.** The command stops before changing anything, because the sandbox that drivers need does
  not exist there yet. The add-on below works.

`disconnect` removes the copy, the driver's programs and the entries in `daemon.toml`. They are kept
in `~/.local/share/semwright-blender` (or `$XDG_DATA_HOME/semwright-blender`) on Linux and in
`%LOCALAPPDATA%\Semwright\blender-driver` on Windows.

If you already configured the Blender driver by hand, `connect` does not replace it: it names the
entry to remove first.

# Your open Blender: first task

Semwright drives the Blender you already have, on Windows, macOS or Linux. A small add-on runs
inside your Blender, in your normal window, and accepts only typed, allowlisted commands from the
local Semwright broker. No Blender build or install location is pinned. **Blender 5.3** and
**Blender 4.5 LTS** are certified: CI runs the full first task on both, on all three systems. Any
other Blender **4.2 or newer** also works, and `detect` marks it as not certified.

The whole flow is six commands:

```sh
semwright blender detect
semwright blender install-addon
semwright blender setup --workspace <project folder>
# restart the broker so it reads the new policy
semwright blender launch
semwright blender first-task
```

Every command accepts the global `--json` flag for one machine-readable result. Commands that
write anything also accept `--dry-run`, which reports what would happen and changes nothing.

## Before you start

1. Install Semwright and run `semwright setup` ([quick start](quickstart.md)).
2. Install Blender 5.3 (recommended), Blender 4.5 LTS or any Blender 4.2 or newer from
   [blender.org](https://www.blender.org/download/), Steam or your package manager.

## 1. Find Blender

```sh
semwright blender detect
```

Detection looks in the usual places and on `PATH`, runs `blender --version` (with a timeout) on
each candidate and lists everything it found. It selects the newest certified version (5.3 or 4.5),
or the newest supported one when no certified version is installed:

| OS | Searched |
| --- | --- |
| Windows | `Program Files\Blender Foundation\*`, Steam's `steamapps\common\Blender`, `PATH` |
| macOS | `/Applications/Blender*.app`, `~/Applications/Blender*.app`, Steam, `PATH` |
| Linux | `/snap/bin/blender`, Flatpak `org.blender.Blender`, `/opt/blender*`, Steam, `PATH` |

Blender somewhere else, such as an extracted portable archive? Pass it explicitly; it is still
version-checked:

```sh
semwright blender detect --blender /path/to/blender
```

You can also set `SEMWRIGHT_BLENDER` to that path once. `install-addon` and `launch` accept the
same `--blender` option. The Windows registry is not searched.

## 2. Install the add-on

```sh
semwright blender install-addon
```

The add-on is built into the `semwright` binary, so nothing is downloaded. It is copied to
Blender's user add-on folder for the selected version:

| OS | Folder |
| --- | --- |
| Windows | `%APPDATA%\Blender Foundation\Blender\<version>\scripts\addons\semwright_blender` |
| macOS | `~/Library/Application Support/Blender/<version>/scripts/addons/semwright_blender` |
| Linux | `~/.config/blender/<version>/scripts/addons/semwright_blender` (or `$XDG_CONFIG_HOME/blender/...`) |

If `BLENDER_USER_SCRIPTS` is set, `$BLENDER_USER_SCRIPTS/addons` is used instead, as Blender does.

- Running it again is safe: an identical installation is reported as `unchanged`.
- A *different* `semwright_blender` folder is never overwritten. Rerun with `--force` to move it
  aside (next to the `addons` folder, as `semwright_blender.semwright-backup-<time>`) and install
  this version.
- `--blender-version 4.5` targets a version without running detection.
- Blender preferences are never changed. The add-on is enabled per session by `launch`.

To uninstall: `semwright blender install-addon --remove`. An unmodified installation is deleted;
a modified one needs `--force` and is moved aside, not deleted.

## 3. Choose a workspace

```sh
semwright blender setup --workspace ~/blender-projects/semwright
```

Pick a dedicated project folder. Blender may read and write only inside it; paths outside it are
refused by the add-on. Setup refuses a drive root, your home folder itself, or any folder that
overlaps Semwright's own configuration or state. It also refuses a folder that is, contains or lies
inside a project connected with `semwright godot connect`, because generic file commands could then
reach that project; keep the workspace beside it.

Setup does three things, and each is idempotent:

1. Creates the workspace folder if it does not exist.
2. Writes `addon.json` next to the add-on's bridge endpoint file, so Blender finds the workspace
   even when it is not started by Semwright:

   | OS | `addon.json` |
   | --- | --- |
   | Windows | `%LOCALAPPDATA%\Semwright\blender\addon.json` |
   | macOS | `~/Library/Application Support/Semwright/blender/addon.json` |
   | Linux | `${XDG_STATE_HOME:-~/.local/state}/semwright/blender/addon.json` |

   ```json
   {"version":1,"workspace":"/home/user/blender-projects/semwright"}
   ```

3. Applies the `blender-first-task` preset to the broker's owner configuration (`daemon.toml`,
   the file `semwright setup` created), keeping every other setting:

   ```toml
   [policy]
   profile = "observe"
   allow = ["blender.observe", "blender.modify"]

   [[policy.filesystem]]
   name = "blender-workspace"
   path = "/home/user/blender-projects/semwright"
   read = true
   write = true
   ```

   The previous file is kept as `daemon.toml.semwright-backup-<time>`. Only the leading comment
   block of the file is carried over; other comments remain in the backup. Running setup again
   with the same workspace changes nothing; a new workspace replaces only the
   `blender-workspace` grant.

Saving also checks the file itself. If somebody else, or another program, saved it after this
session opened it, `blender.file.save` refuses, writes nothing and says so: save under a new name,
open the file again and repeat the change, or pass `replace: true` to lose what is on disk. Files
opened or saved from Blender's own menus count as seen. The same goes for a file that is not the one
open now: a scene never replaces a file it did not come from. The check compares the file's size and
write time.

`blender.file.save_current` saves the scene back to its own file with the same check and no `replace`,
so nobody else's work is at stake. In the Blender you have open it is approved each time, like
`blender.file.save`, because the scene can hold edits of yours that you have not saved.
`driver.blender.file.save_current` does the same in the driver's own Blender, which belongs to one
session. There it is an ordinary change, and a permission for the task covers it.

Because it can run many times without a question, it always keeps the version from before the work,
also when Blender's **Save Versions** preference is 0: `.blend1` has what was there when the session
first saved, and the session's own versions do not push it out.

#### What a save reports

Two things can differ from what the agent thinks it saved, and Blender says nothing about either. Every
save answers with them, when there are any:

- `dropped`: data that is open and is not in the saved file. Blender leaves out what nothing uses, such
  as a new material that no object has yet.
- `external_changed`: files outside the `.blend`, such as pictures, that are not what this session first
  saw (`replaced`, `missing` or `appeared`). The document shows what they hold now. `blender.file.open`
  reports them too, and takes them as they are from then on. Of an image sequence or a tiled image, only
  the file that the document names is looked at.

Each has the full `count` and up to 64 `items`. `dropped_unknown` says that the two could not be compared;
the file is saved all the same.

The preset does not relax confirmations. Opening a `.blend` over the current scene, saving over an
existing file and deleting objects stay destructive, and Semwright asks you to approve
them in its own window, or on the broker's terminal with `--approval-console`.
The exceptions are `driver.blender.file.open` and `driver.blender.file.save_current`, in the driver's own Blender. The first task needs none of them: it
only adds to the scene, saves a new copy that never replaces a file, and reads that copy back without
opening it. Restart the broker so it reads the new policy:

```sh
semwrightd --config <path to daemon.toml> --approval-dialog
```

`semwright setup` prints the exact path. Without `--approval-dialog` or `--approval-console`, a broker you
start yourself has nowhere to ask and refuses those actions. A broker started by your AI app already uses
the window.

## 4. Start Blender

```sh
semwright blender launch
semwright blender launch --file scenes/shot.blend   # a .blend inside the workspace
```

This starts the selected Blender with `--addons semwright_blender`, which enables the add-on for
that session only, and with `SEMWRIGHT_BLENDER_WORKSPACE` set to your workspace. The command
returns immediately; Blender keeps running. It warns when the add-on is missing or outdated for
that Blender version.

Prefer to start Blender yourself? Enable *Semwright semantic bridge* in Blender's add-on
preferences; it reads the workspace from `addon.json`.

### How the broker reaches Blender

When the add-on starts it listens on `127.0.0.1` only, on a port the system picks, and writes
`bridge.json` next to `addon.json`. That file holds the port and a fresh random token, and only
your user can read it. Before any command, the broker and the add-on each prove that they hold the
token (HMAC-SHA256 over random nonces), so another program on the machine cannot drive Blender or
pose as it. The add-on removes `bridge.json` when it stops. On Linux, when `XDG_RUNTIME_DIR` is
set, the add-on also serves a private Unix socket checked by user id, and the broker prefers it.

A connection that has not proven the token within two seconds is closed, and unauthenticated
connections have their own small budget, so a program that connects and stays silent cannot hold
up commands. On Windows, keep `bridge.json` inside your user profile (by default
`%LOCALAPPDATA%\Semwright\blender`). If `SEMWRIGHT_BLENDER_ENDPOINT_DIR` points elsewhere, the
add-on prints a warning in Blender's console, because the broker refuses an endpoint file that
other users can read or change.

## 5. Run the first task

Wait until the Blender window is open, then:

```sh
semwright blender first-task
```

The task goes through the broker, one typed command at a time, and prints each step:

1. `blender.status`: the add-on answers.
2. Creates a cube named `SemwrightCube` (reused if it already exists).
3. Moves, rotates and scales it. You see the change in the Blender window.
4. Creates the orange material `SemwrightMaterial` (reused if it exists with the same color) and
   assigns it.
5. Saves a copy as `semwright-first-task.blend` with `blender.file.save_new`. If that name is taken
   it uses `semwright-first-task-2.blend` and so on; an existing file is never replaced.
6. Reads the cube and the material back from Blender, and reads the saved file with
   `blender.file.inspect`, which lists what the file contains without opening it.

It succeeds only when Blender reports the expected name, location, rotation, scale, material color
and material slot, and the saved file exists, has the hash returned by the save, and contains the
cube and the material. `--json` returns a summary with every step and every
check (`expected`, `actual`, `ok`). `--dry-run` prints the plan without contacting the broker.

The first task adds a cube and a material to the scene that is open in Blender. Nothing is opened
over that scene and no approval is needed.

### When it stops

The summary names the step that stopped and what to do:

| Message | What to do |
| --- | --- |
| The Semwright broker is not running | Start `semwrightd --config <daemon.toml> --approval-dialog` in a terminal. |
| The Blender add-on is not reachable | `install-addon`, then `launch`; wait for the Blender window. |
| The broker policy does not allow this Blender command | Run `blender setup --workspace ...` and restart the broker. |
| This action needs your approval | Your policy asks for confirmations (`confirm_mutations`); start the broker with `--approval-dialog` to answer in Semwright's window, or with `--approval-console` to answer in its terminal. |
| A material named `SemwrightMaterial` already exists with a different color | Rename or delete it in Blender. |
| The disk has less than 2 GB left | Free some space. New files are refused until then, so that open work can still be saved. |
| The outcome of a command is unknown | Look at Blender before rerunning. Semwright never retries a change whose result it could not confirm. |

## Unsaved work

The Blender in your window is yours: it stays open when a session ends. The separate Blender that the
[deep driver](../crates/driver-blender/README.md) opens for a session keeps a
[copy of unsaved work](../crates/driver-blender/README.md#copies-of-unsaved-work) when that session ends.

## Limits

- Flatpak Blender is detected, but its sandbox does not receive Semwright's environment or state
  folder. Use the blender.org, Steam, Snap or distribution build for the bridge.
- The add-on runs with your user's privileges inside your Blender. It is not a sandbox for
  untrusted `.blend` files; opening files disables their auto-run scripts.
- `blender.file.inspect` reads names from the saved file. Transforms and colors are checked in the
  live scene that was saved, not by reloading the file.
