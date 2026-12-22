- A task can be given part of a document: some collections of a Blender file, some cells of a
  LibreOffice spreadsheet, or a node of a Godot scene. With `semwright-mcp --part blender=Attic`, or
  `permissions.part.use`, a change that reaches anything else asks the owner first and names it,
  whatever the policy or an earlier permission would allow. New read-only command
  `driver.blender.semantic.outside`. See `docs/permissions.md`.
