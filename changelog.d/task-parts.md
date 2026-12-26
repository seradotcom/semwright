- A task can be given part of a document: some collections of a Blender file, some cells of a
  LibreOffice spreadsheet, or a node of a Godot scene. With `semwright-mcp --part blender=Attic`, or
  `permissions.part.use`, a change that reaches anything else asks the owner first and names it,
  whatever the policy or an earlier permission would allow. So does a change that cannot be placed,
  such as one through the application's window, a built-in `blender.*` command or an imported tool.
  New read-only command `driver.blender.semantic.outside`. See `docs/permissions.md`.
