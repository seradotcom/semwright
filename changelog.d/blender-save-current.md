- Blender: new command `blender.file.save_current` saves the scene to the file it came from, and
  refuses when somebody else changed that file. It always keeps the version from before the session
  in `.blend1`, also when Blender is set to keep none.
- Blender: opening a file and saving it back no longer ask every time in the driver's own Blender,
  which belongs to one session: a permission for the task covers `driver.blender.file.open` and
  `driver.blender.file.save_current`. In the Blender of the user, `blender.file.open`,
  `blender.file.save_current` and `blender.file.save` still ask every time.
- Blender: the question for a save with `replace: true` says that anything others saved in the file
  will be lost.
