- On Windows, approval questions appear as a card in the center of the screen, movable with the
  mouse, that never takes focus. The card says in a plain sentence what the agent wants to do and
  in which program, keeps the exact request under **Details**, warns about risky actions and
  follows the light, dark or high-contrast setting. Questions wait in a queue (the card shows how many) instead of
  opening several windows, and only a real mouse click can answer: synthetic input, posted messages
  and accessibility Invoke cannot. A notification area icon shows whether the agent is working,
  waiting or paused, with **Pause agent** and **Stop all agent work**; **Ctrl+Alt+Shift+S** also
  stops. Stop declines every question, cancels every request, ends an unattended run and revokes
  every session permission. Open applications keep their unsaved changes; one that is still running a
  command has 10 seconds to finish before it is closed. While the person types or clicks,
  desktop-control requests (`input`, `pointer`, `window`, `ui` changes) wait until three seconds
  after the last input, also when they were just approved. See
  the approval card (`docs/permissions.md`).
