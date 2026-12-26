- Blender: an effect plan no longer looks complete when it could not see a change. Custom
  properties, nested ones included, and text datablocks are now read (texts by content only, so a
  change to one is never typed). Every read that fails, value that cannot be represented, budget
  that runs out and data root the snapshot does not read makes the snapshot incomplete, and the
  plan's `coverage` entry names each gap and where it is, up to 16. Before, these were skipped
  silently and a plan could report `fully_typed` with nothing opaque. `effect.apply` names the
  first gap when it refuses a file it cannot read completely. Every plan also lists in
  `not_observed` the data no snapshot reads by design. Vertex group weights, the bytes of files
  packed into the .blend, and custom properties named like one of Blender's own
  (`obj["location"]`, and on Blender 5 also like an add-on's, `scene["cycles"]`) are now read too.
  The snapshot schema is now `blender-semantic-state/v2`.
- Blender: mesh attributes are looked up by name right before they are read, and a name that
  cannot be read is reported as a gap instead of failing the whole snapshot. Reading a file that
  Blender 4.5 had saved again could fail with a UTF-8 decode error on an attribute name; it no
  longer does. Custom normals are now read.
- Blender: when `effect.apply` saves a file and it reads differently after reopening,
  `changed_on_save` names the datablocks that changed.
