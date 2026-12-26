- Blender: when a task with a part saves a scene that got too heavy to open again, the owner is asked
  before the file is replaced. A second Blender with the same limits tries a copy first. New
  read-only command `driver.blender.file.still_opens`.
- Blender: a save no longer works the scene out first. A scene that is too heavy for that could close
  Blender during the save, with the unsaved work in it.
