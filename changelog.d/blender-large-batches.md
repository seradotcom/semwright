- Blender: a managed composition (`driver.blender.composition.*`) with many pieces no longer closes
  Blender, and with it the work that was not saved, because its answer was too long to send. A long
  answer now lists the operations or the pieces by name, and `composition.inspect.page` gives the
  rest. When a composition does stop halfway, Blender first keeps a copy of the open scene in
  `semwright-recovery`.
