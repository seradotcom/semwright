- On Linux, approval questions appear as the same card as on Windows instead of a `zenity` window. It
  never takes the keyboard focus. On X11 only real clicks answer it; Wayland does not say where a
  click came from. A status icon shows whether the agent is working, waiting or paused, and its menu
  pauses and stops; resuming asks on a card first, because any program can use that menu.
  **Ctrl+Alt+Shift+S** stops on X11, and on Wayland desktops that offer global shortcuts to programs
  they know (xdg-desktop-portal 1.20 or later). Desktop control waits while the person uses the
  computer, where the desktop reports it. A `pointer.click` that would need a question is refused
  without asking. `zenity` is still used when the card cannot start. See the approval card
  (`docs/permissions.md`).
