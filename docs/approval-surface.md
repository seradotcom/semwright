# Approval card on macOS and Linux

`crates/approval-surface` draws Semwright's approval card on macOS and Linux with the same
layout and rules as the card on Windows, and colors and buttons like each system's own dialogs. **The broker does not use it yet**: until it
does, macOS and Linux keep the approval window described in
[permissions](permissions.md).

On every system the card never takes the keyboard focus, offers no button another program could
press through the accessibility interface, waits 0.7 seconds before its buttons work, and counts
an answer only when press and release are on the same button. It can be dragged, and the next
card opens where the person left the last one. On Linux it reads the installed fonts through
`libfontconfig`, which desktops include; without fonts there is no card.

A question that nobody answers in time counts as declined, so the time left is shown on the button
that declines. Without a time limit the button just has its name.

## What each system lets the card guarantee

| | Tells a person's click from a program's | Stop shortcut | Notices a person at the computer |
| --- | --- | --- | --- |
| Linux, X11 | Yes, for which device made the click: clicks sent through the X test interface or posted to the window are refused. A virtual device created with system privileges still looks real | Yes | Yes |
| Linux, Wayland with layer shell (Sway, KDE Plasma and others) | No: Wayland does not say where a click came from | Yes, once the person accepts it, where the desktop has the global shortcuts portal | Yes, where the desktop has idle notifications |
| Linux, GNOME on Wayland (card shown through XWayland) | No | Yes, once the person accepts it, from GNOME 48 | Yes |
| macOS | Clicks other programs post are refused, by a record macOS keeps in each event. Apple does not promise that the record cannot be changed | Yes | Yes |

`Desktop::click_proof` reports which case applies. Where the system does not tell clicks apart, a
different program that already controls the pointer could press a button.

On Wayland the desktop owns the shortcuts: it asks the person, who can choose other keys, and
`Desktop::shortcut` returns the ones they chose. It returns nothing once the desktop ends the
shortcut, and the broker can then ask again. Recent desktops only ask for programs they know by
name, so Semwright's packages have to install a `io.github.seradotcom.Semwright.desktop` file
before this works there. They do not yet.

On GNOME `Desktop::reports_person_input` turns false while GNOME's service does not answer, and the
surface keeps trying.

## Status icon

A menu bar icon on macOS, and a panel icon on Linux, shows whether Semwright is idle, working,
paused or waiting for an answer. Its menu pauses, resumes and stops agent work.

- **Linux:** KDE Plasma and most panels show it. GNOME needs an extension for such icons, which
  Ubuntu includes. `Desktop::status_icon_placed` reports whether a panel took it.
- **A choice in the menu is not proof of a person.** On Linux any program in the session can send
  one, and on macOS any program with the accessibility permission. Pausing and stopping this way
  only make Semwright do less. The broker has to allow for it before "Resume" undoes a pause, and
  pausing and resuming have to become separate events first: today both arrive as one toggle.

## Limits

These hold even where clicks can be told apart:

- **Semwright's own pointer must stay still on every system while a card is open.** Moving the
  pointer under a person's click needs no forged click. The broker has to ensure this before it
  uses the card.
- **X11 does not isolate programs.** Any program in the session can move the card, draw over it, or
  move the pointer as the person clicks.
- **Something can cover the card and let clicks through.** On X11 a window that ignores the mouse
  can do this. macOS probably does not report such a window to the card either; step 11 below
  checks it.

## What has been tested

- **X11:** automated tests on a real X server, with real and forged clicks.
- **Wayland:** automated tests on Sway without a screen. KDE Plasma: not tested.
- **GNOME:** automated tests on GNOME's own compositor (Mutter) without a screen: the card's
  clicks, focus and dark mode, and noticing a person. The shortcut and the status icon's menu are
  tested against a stand-in for the desktop's side, not against GNOME's own windows.
- **X11 inside Wayland:** automated tests that the card claims no proof there.
- **macOS:** compiled and tested in CI on Apple silicon and Intel, where the card opens and closes
  without taking the focus. **Not yet tested by a person at a real Mac.** Use the steps below
  before relying on it.

## Checking it by hand

This needs the source and Rust, and takes about five minutes:

```sh
cargo run -p semwright-approval-surface --example card_check
```

It prints what the system can guarantee, shows three cards in a row, and prints every answer.
Open a text editor first and leave the cursor in it.

1. Type while the first card appears. Every letter must stay in the editor.
2. Press a button the moment a card appears. Nothing must happen.
3. Drag the card by its top. The next one must open in the same place.
4. Press a button, move off it and let go. Nothing must happen.
5. Press **Control+Alt+Shift+S** (Control+Option+Shift+S on a Mac). It must print
   `stop pressed`. On Wayland the desktop may first ask about it, and the program prints the
   keys it gave.
6. Open **Details** on the second card, and scroll them on the third.
7. Look at the text and edges. They must be sharp, also on a second screen with another scale,
   and follow light and dark mode.
8. Open the status icon's menu. **Pause agent** must print `paused`, change the icon and turn into
   **Resume agent**, and **Stop all agent work** must print `stop pressed`.

On a Mac, also check:

9. A program in full screen, and another Space: the card must appear over both.
10. Forged clicks: run it again with `-- --forge`, allow the terminal under **System Settings >
   Privacy & Security > Accessibility**, start it again, and rest the pointer on a button. Every
   three seconds it prints `forged click`; the card must not answer. Then click for real: it must.
11. A cover that ignores the mouse: open a program that draws over the whole screen and lets clicks
    through, such as a screen annotation tool, draw over a button, and click it. Record whether the
    card answers.
12. No Dock icon, and nothing new in the menu bar but the status icon, while a card is open.
13. The shadow must follow the rounded corners, also after **Details** opens and closes.

Record the system version, the processor, the screens and their scale, and the result of each step.
