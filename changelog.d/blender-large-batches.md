- Blender: a managed composition (`driver.blender.composition.*`) with many pieces no longer closes
  Blender, and with it the work that was not saved, because its answer was too long to send. A long
  answer now lists the operations or the pieces by name, and `composition.inspect.page` gives the
  rest. When a composition does stop halfway, also because it was cancelled, Blender first keeps a
  copy of the open scene in `semwright-recovery`.
- Blender: a managed composition can be added to a scene with up to 4,096 objects, if reading that scene
  takes less than 15 seconds. Many different materials reach that limit sooner than many objects do. The
  scene can also hold materials, curves, constraints or animation that the composition itself could not
  make. It used to stop at 512 objects, or earlier when their description passed 256 KiB.
- Blender: a managed composition works in a task that was given part of the file (`--part`). Applying
  one failed as an invalid request. Everything a new collection holds belongs to the task, and a change
  to a managed object outside the part asks the owner first, like any other change.
- Blender: `object.list` gives the first objects of a big scene, with `truncated`, where it used to refuse
  the whole list from about 800 objects on. `driver.blender.semantic.objects` pages through all of them.
