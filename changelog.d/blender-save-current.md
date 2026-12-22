- Blender: new command `blender.file.save_current` saves the scene to the file it came from, and
  refuses when somebody else changed that file. Nobody else's work is at stake, so a permission for
  the task covers it. Its later saves leave the version from before the session in `.blend1`.
  `driver.blender.file.open` is an ordinary change too: the Blender of the
  driver belongs to one session, so opening a file replaces nothing of anybody else. Before, a task
  asked every time it opened or saved its file. `blender.file.save`, and `blender.file.open` in the
  Blender of the user, still ask every time. The question for a save with `replace: true`
  now says that anything others saved in the file will be lost.
