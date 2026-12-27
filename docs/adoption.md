# Adopting an existing project

Teams rarely start a project inside Semwright. They arrive with a Godot game or a Blender file
that has years of scenes, scripts, add-ons and conventions. Adoption lets Semwright work on that
project as it is, and it is built on one rule: **Semwright never changes what it does not
understand, so an adopted project never ends up worse.**

The first step is a scan. It only reads, and it returns a coverage map with four levels.

| Coverage | Meaning | How it changes |
| --- | --- | --- |
| `semantic` | Data Semwright understands. | Typed operations, each checked and approved. |
| `partial` | Understood data or code with a typed public face, plus parts Semwright cannot verify. | Typed controls for the public face; the rest is preserved. |
| `code` | Source with no typed face. | Governed code edits verified by their effect. |
| `opaque` | Content Semwright does not understand. | Never. It is preserved as is. |

Every entry also says whether it is `protected`. Semwright refuses to write or delete protected
entries, whatever an agent asks.

Entries are sorted so that what needs a human's attention comes first: opaque, then partial,
then code, then semantic. Each entry lists the typed operations that apply to it (`ops`) and its
typed controls (`controls`). Controls are the parameters a professional already exposes on
purpose, which makes them the natural handles for an agent.

A large project comes in pages. `summary` always counts the whole project, `next_offset` says where
the next page starts, and passing it back as `offset` continues the scan.

## Godot

`semwright godot connect <project folder>` connects a project you already have and runs this scan; see
[Godot](godot.md).

`driver.godot.adoption.scan` takes the paired project's logical name and reads the project
folder directly. The editor does not need to be open.

```json
{"project": "harbor", "offset": 0, "max_entries": 128}
```

| What it finds | Coverage | Notes |
| --- | --- | --- |
| `project.godot` | semantic, protected | Edited only through project, input and autoload operations. |
| Scenes made of engine nodes (`.tscn`, `.scn`) | semantic | Lists node types and the domain operations that apply (physics, camera, animation...). |
| Scenes with scripted nodes or unknown node classes | partial | Unknown classes, usually from a GDExtension, are listed as `protected_nodes`. |
| Engine resources (`.tres`, `.res`) | semantic | Theme, TileSet, Environment, materials and others map to their own operations. |
| Custom resources | partial | Their script's exported fields are typed controls. |
| GDScript with `@export` variables or signals | partial | Each export becomes a control with its type, default, hint and group. |
| GDScript without an exported surface | code | Changes go through `script.write`, then `script.validate` and `project.run_test`. |
| `@tool` scripts and C# | partial or code, protected | Read for their public face; Semwright does not rewrite them yet. |
| Shaders | partial or code | Each `uniform` becomes a control with its type, hint and default. |
| Imported assets | semantic | Import settings are typed; the source file is never rewritten. |
| Add-ons (`res://addons/*`) | code or opaque, protected | Third-party code stays with its author. |
| GDExtension and native libraries | opaque, protected | |
| Unknown files, links, `.gdignore` folders | opaque, protected | |

The class table used to recognize engine classes comes from Godot's own extension API and is
regenerated with `scripts/godot/gen_adoption_classes.py`.

### Protection in Godot

- Mutating commands that write a file refuse protected paths before the request reaches the
  editor: anything under `res://addons/`, `res://.godot/`, `project.godot`, native libraries and
  packs, and `.import`/`.uid` sidecars. Paths are compared after resolving `.` and empty segments,
  backslashes, letter case and the trailing dots and spaces Windows ignores; a path that climbs
  out with `..` is refused. Reading or referencing those files still works, for example
  instancing an add-on's scene or duplicating an add-on's resource into the project.
- While a protected scene, such as an add-on's, is open in the editor, the plugin refuses every
  change to it, including saving. Opening another scene, project settings and file operations
  that name their own target keep working.
- The editor plugin refuses `node.patch` on a node whose class comes from a GDExtension, and
  `node.remove` on any subtree that contains one. A contract test loads a real GDExtension to
  prove it (`integrations/godot/tests/adoption_contract.gd`).

### Instanced, inherited and shared data in Godot

A Godot editor accepts some changes that it then leaves out of the saved scene. Semwright checks
for them before the change, so an operation that reports success is one that survives a save.

- **Opening a scene.** If Godot cannot open it, `scene.open` fails and names the missing files, or
  says that the project needs the .NET edition of Godot. The scene that was open stays open.
- **Nodes inside an instanced scene** are refused unless a person turned on Editable Children for
  that instance. The refusal names the scene to open instead. The instance itself can be changed,
  moved or removed. With Editable Children on, properties can change but nodes can only be
  removed, renamed or moved in their own scene.
- **Nodes inherited from a base scene** can change their properties. They are removed, renamed or
  moved in the base scene.
- **Paths to a node.** `node.rename` and `node.reparent` update the animation tracks and node paths
  stored in the scene, and list the nodes they updated in `affected`. Paths written in a script, or
  in an animation kept in another file, are not rewritten: the operation is refused and names them.
  Once `script.write` has put the new path in the script, the same operation goes through. A node
  named through another one is found too, as in `box.get_node("Title")` when `box` is set to a node.
  `node.remove` is refused while something in the scene still points at the node.
- **Resources kept in their own file**, such as an animation library or a navigation mesh, are
  written to that file as part of the change, which affects every scene that uses it. Resources
  that belong to an add-on or to an imported model are refused.
- **`scene.save`** lists in `affected` every other file Godot wrote with the scene. It fails when Godot
  could not write the scene, for example because the file is locked. Godot itself says so only to
  the person at the editor.
- **Settings for nodes that are gone.** A scene can change nodes of a scene or model it inherits or
  instances. When that file changes and a node is gone, for example after a model is exported again
  with other settings, Godot erases what the scene had changed on it the next time it saves the
  scene. `scene.save` is refused instead, and so is `editor.run.start`, because Godot saves the open
  scenes before it runs the project. The refusal names the nodes and the file that no longer has
  them, and the scene file keeps its settings. `scene.open`, `scene.reload`, `asset.reimport` and
  `asset.reimport_batch` report the same in `lost_settings`. Bring the nodes back to keep the settings, or lose them with
  `scene.save.drop_lost`, which takes the `count` that was reported and always needs approval. It
  counts entries: a node that is gone is one, however many settings the scene has for it, and so is
  a property that is gone from a node that is still there. Godot follows a renamed node by its id,
  so a scene saved since Godot 4.6 loses nothing then. A save that a person makes in the editor is
  not checked.

Large scenes are read in pages too: `scene.inspect` reports `total` and `next_offset`, and
`properties: false` lists only paths, classes and groups. A single node with more values than a page
holds comes alone, with `truncated: true`. The stamp an edit carries covers the stored properties of
every node, so an edit planned before a person changed one of them, or added, moved or removed a
node, is refused. A resource counts by its class and path only: a change inside one, such as the
colour of a material stored in the scene, does not end the stamp.

`integrations/godot/tests/persistence_contract.gd` and `lost_settings_contract.gd` test these rules in
the real engine.

## Blender

`driver.blender.adoption.scan` maps the `.blend` file open in the driver session. Open the
project with `driver.blender.file.open` first.

| What it finds | Coverage | Notes |
| --- | --- | --- |
| Datablocks Semwright edits (objects, meshes, materials, node groups, scenes...) | semantic | Custom properties, node-group inputs and Geometry Nodes modifier inputs are typed controls with their defaults and limits. |
| Datablocks that also hold third-party add-on data, scripted drivers or OSL script nodes | partial, protected | The typed part stays editable; the datablock is never deleted. Add-ons bundled with Blender, such as Cycles, count as understood. |
| Python text datablocks | code | Changes go through `governed.propose` with the `blender` profile on a shadow copy and are reviewed by their effect. Registered scripts that run on load are protected. |
| Linked library data and libraries | opaque, protected | Edit them in their source file. |

### Protection in Blender

- No typed operation changes data linked from another `.blend` file. Blender lets Python change
  linked data in memory, so Semwright checks the target of every typed change and of the curated
  object, material and collection commands before running it.
- `driver.blender.semantic.datablock.remove`, `driver.blender.object.delete` and
  `driver.blender.object.join` (which removes its source Objects) refuse datablocks that are linked
  from another file or that hold third-party add-on data. Their typed settings stay editable.

## What adoption does not do yet

- It does not create a project manifest or record the map in the Project Graph.
- C# and `@tool` GDScript edits are not verified, so those files are protected.
- Godot node protection depends on the class registry of the running editor; the offline scan
  can only infer GDExtension classes by name.
- Node paths that a script builds at run time, that are inside a dictionary or a nested resource, or
  that other scenes store to a node of the open scene, are not found when that node is renamed,
  moved or removed.
- Protection covers the scene open in the editor and the files a command names. Changes that a
  scene's own scripts make at run time are outside Semwright's control.
- Blender modifier inputs report the modifier's name as their group, not the node group's panel.
