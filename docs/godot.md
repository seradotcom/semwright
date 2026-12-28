# Godot

One command connects a Godot 4 project you already have:

```sh
semwright godot connect <project folder>
```

It finds Godot, installs the Semwright add-on in the project, pairs the editor, starts Semwright,
opens the editor and finishes with a scan that only reads. The scan says how much of the project
Semwright understands; see [Adopting an existing project](adoption.md).

`--dry-run` shows what would change without changing anything, and `--json` prints a
machine-readable result.

| Command | What it does |
| --- | --- |
| `semwright godot detect` | Lists the Godot editors on this computer. |
| `semwright godot connect <project>` | Connects a project. Running it again updates or repairs the connection. |
| `semwright godot open <project>` | Opens the editor of a connected project. |
| `semwright godot status` | Lists the connected projects and whether their editors answer. |
| `semwright godot disconnect <project>` | Undoes the connection. |

Up to eight projects can be connected at once. The command is certified on Linux. It is available on
Windows, where Godot is not certified yet. On macOS it stops before changing anything, because the
sandbox that drivers need does not exist there yet.

## What changes in the project

- The folder `addons/semwright` appears.
- `project.godot` gains one entry in `[editor_plugins]`, which turns the add-on on.

Nothing else is written, and no secret is stored in the project, so both changes can be committed.
A teammate without Semwright can open the project; the add-on then does nothing.

`semwright godot disconnect` removes both. If `project.godot` has not changed since, it gets back
the exact file from before; otherwise only the entry of the add-on is removed and later changes stay.
An add-on folder that somebody edited is moved to a backup, never deleted, and one that the project
already had, for example from a shared repository, stays. Files that Godot itself
writes when it opens any project, such as `.godot/` and `.uid` files, are Godot's and stay.

## Which Godot is used

The command looks in `PATH`, Steam, Flatpak, the usual program folders and your downloads folder, or
takes the one you name with `--godot <file>`. An editor found only in a downloads folder is not
started before you agree.

- Godot 4.4 or newer is needed. 4.7.2 and 4.8 are certified on Linux. Other versions work, but a few
  commands answer that they need a newer Godot.
- The editor of the project's own series is preferred. If there is none, the command stops, because
  opening a project with another version converts its files. `--accept-upgrade` allows that.
- C# projects need the .NET edition of Godot.

If the project is already open in Godot, choose **Project > Reload Current Project** once to load
the add-on.

## What agents can do

**Agents can change and save this project without asking you each time**: scenes, nodes, resources
and project settings. Removing things from a scene, writing scripts, and running or exporting the
project ask first. Changing a shader, or removing an input action or an autoload, does not. The
command shows this and changes nothing before you say yes. Without a terminal, or with `--json`, it
stops and needs `--yes`. Connecting the same project again allows nothing new, so it does not ask.
The question is there so that you know what you allow; a program that can run commands as you can
also pass `--yes`. You can narrow it:

- Give each task its part, for example with `semwright-mcp --part "godot=res://main.tscn#Shelf"`; see
  [Giving a task part of a document](permissions.md#giving-a-task-part-of-a-document).
- To be asked before every change, set `confirm_mutations = true` under `[policy]` in `daemon.toml`
  and restart Semwright. That applies to every application, not only to Godot.

Agents work through the Godot commands, which know what is protected. The project folder is reserved
for the Godot driver: generic file commands cannot read or write it. `--allow-file-access` lifts that
for one project.

If the broker configuration already grants the project folder, a folder above it or one inside it,
those commands could reach the project through that grant. The command then stops before it changes
anything and names the grant. Narrow or remove it, or use `--allow-file-access`. If you add such a
grant later, Semwright does not start until you do one of these; `semwright godot status` says which
grant it is.

The driver also checks, tests and exports the project with a private copy of Godot, so that an update
of Godot never runs without your knowledge. Those commands run the project's code and ask for
approval. The copy uses about 150 MB of disk and of the broker's memory; `--no-checks` leaves it out.
It is also left out for the .NET and Flatpak editions, while the connected projects use different
Godot series, and on Windows when the signature of Godot cannot be verified. The first verification
there needs the internet, because Windows fetches the certificate that Godot's own file leaves out.

Opening a project in Godot runs its `@tool` scripts and add-ons, with or without Semwright. Connect
only projects you trust.

## Where things are kept

Outside the project, in a folder only you can read:

| System | Folder |
| --- | --- |
| Linux | `~/.local/share/semwright-godot`, or `$XDG_DATA_HOME/semwright-godot` |
| Windows | `%LOCALAPPDATA%\Semwright\godot` |

It holds the pairing secret of each project, the private copies of the driver and Godot, and the
backups. The broker configuration gains the driver, its authority `driver:godot` and grants named
`godot-config` and `godot-connect-*`. The previous configuration is kept beside it as a backup, and
disconnecting the last project removes all of it. If the configuration already loads a Godot driver
you set up by hand, the command stops and changes nothing.

Semwright reads its configuration when it starts, so a running broker has to restart. The command asks
first; `--yes` answers that too. A broker you started in a terminal or as a service is left alone, and
the command says so.

If you move or delete a connected project, Semwright keeps running with your other applications and
leaves the Godot driver off until you open or connect a project again. Connect a moved project in its
new folder: it keeps what `disconnect` needs to restore it.
