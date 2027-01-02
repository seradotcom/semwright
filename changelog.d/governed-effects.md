- Governed Blender plans name their consequences: what the typed changes do to objects that none of them
  names, such as a lamp that moves with its table or a camera that loses its target. The approval question
  lists them, and the one for adopting a whole file does too. Simulations, volumes, lighting and frames
  without keys are not compared. See "Consequences of a plan" in
  `docs/mcp-federation.md`.
- New command `governed.select`: make a new plan with only some of the typed changes of another one, with
  its own result and its own consequences.
- A governed Blender plan that creates an object puts it directly in the collection where the script left
  it. Before, the object also stayed in the scene's main collection.
- Blender: every save says which data Blender left out because nothing uses it, and which outside files,
  such as pictures, changed since the session first saw them. See "What a save reports" in
  `docs/blender.md`.
