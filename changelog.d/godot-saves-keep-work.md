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
