- Godot: `scene.save` with `save_external_resources: false` saves through the editor. Before, Godot
  took the file for changed by another program and offered to reload the scene, which drops all work
  not saved yet.
