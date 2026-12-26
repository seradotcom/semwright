- Blender: `blender.material.assign` and `driver.blender.material.assign` change only the Object they
  name. Before, Objects sharing its data got the material too, data linked from another file could
  be written, and an Object holding its own material kept it although the command reported a change.
  To change all users of shared data, assign the material to each Object, or use
  `driver.blender.semantic.relation.set` with `allow_shared: true`.
