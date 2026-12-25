- `semwright godot connect <project folder>` connects an existing Godot 4 project in one command:
  it finds Godot, installs and turns on the add-on, pairs the editor without environment variables,
  starts Semwright, opens the editor and ends with a read-only scan. `semwright godot disconnect`
  gives the project back as it was. `detect`, `open` and `status` complete it. The add-on now loads
  in Godot 4.4, 4.5 and 4.6 too. See `docs/godot.md`.
- `policy.driver_only` names filesystem grants that only application drivers may use. Generic file
  commands cannot read or write them, so they cannot go around a driver's protection rules. The
  broker refuses a configuration in which another grant overlaps one of them.
- An application driver that cannot start no longer stops the broker. The broker runs without it and
  says why. A `driver_only` folder that was moved or deleted only turns off the drivers that need it.
- When an MCP client starts the broker and it stops because of its configuration, the client now shows
  the reason and the path of the log. Before, it only said that the broker did not answer in time.
