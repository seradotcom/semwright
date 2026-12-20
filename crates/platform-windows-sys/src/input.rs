use semwright_types::{Error, ErrorCode, Result};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

fn send(inputs: &[INPUT]) -> Result<()> {
    // SAFETY: all INPUT values are initialized, have the correct discriminant and live for call.
    let written = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if written != inputs.len() {
        // SendInput deliberately does not expose a distinct UIPI error. Treat refusal as a
        // permission/unavailability boundary and never attempt an elevation bypass.
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows refused synthetic input (UIPI/focus/integrity boundary or input failure)",
        ));
    }
    Ok(())
}

fn unicode(unit: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: KEYEVENTF_UNICODE
                    | if key_up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// A virtual key plus whether it lives in the extended (navigation) block, where the
/// scan code alone is ambiguous with the numeric keypad.
#[derive(Clone, Copy, Debug)]
pub struct VirtualKey {
    pub code: u16,
    pub extended: bool,
}

/// Modifiers a character needs on the active keyboard layout (VkKeyScanW shift state).
#[derive(Clone, Copy, Debug, Default)]
pub struct LayoutShift {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// Look up the key that produces `unit` on the foreground window's keyboard layout (the
/// window that will receive the input, which may use another layout than the broker).
pub fn layout_key(unit: u16) -> Option<(VirtualKey, LayoutShift)> {
    // SAFETY: plain value calls; a null foreground window yields thread 0, whose layout
    // query returns the active layout of the calling thread.
    let scanned = unsafe {
        let foreground = GetForegroundWindow();
        let thread = GetWindowThreadProcessId(foreground, None);
        VkKeyScanExW(unit, GetKeyboardLayout(thread))
    };
    if scanned == -1 {
        return None;
    }
    let [code, state] = (scanned as u16).to_le_bytes();
    if state & !0x07 != 0 {
        // Hankaku and other layout-specific shift states have no portable modifier.
        return None;
    }
    Some((
        VirtualKey {
            code: u16::from(code),
            extended: false,
        },
        LayoutShift {
            shift: state & 0x01 != 0,
            ctrl: state & 0x02 != 0,
            alt: state & 0x04 != 0,
        },
    ))
}

fn virtual_key(key: VirtualKey, key_up: bool) -> INPUT {
    // SAFETY: plain value call with no pointers.
    let scan = unsafe { MapVirtualKeyW(u32::from(key.code), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = Default::default();
    if key.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key.code),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Press `modifiers` in order, tap `key`, release everything in reverse order, as one
/// SendInput batch so no other input interleaves. If Windows accepts only part of the
/// batch, every key is released again so no modifier is left held.
pub fn key_chord(modifiers: &[VirtualKey], key: VirtualKey) -> Result<()> {
    if modifiers.len() > 4 {
        return Err(Error::invalid("Too many modifiers"));
    }
    let mut batch = Vec::with_capacity(modifiers.len() * 2 + 2);
    batch.extend(modifiers.iter().map(|m| virtual_key(*m, false)));
    batch.push(virtual_key(key, false));
    batch.push(virtual_key(key, true));
    batch.extend(modifiers.iter().rev().map(|m| virtual_key(*m, true)));
    let result = send(&batch);
    if result.is_err() {
        let release: Vec<INPUT> = std::iter::once(key)
            .chain(modifiers.iter().rev().copied())
            .map(|k| virtual_key(k, true))
            .collect();
        // SAFETY: as in send(); best effort, the original error is reported.
        let _ = unsafe { SendInput(&release, std::mem::size_of::<INPUT>() as i32) };
    }
    result
}

pub fn type_unicode(text: &str) -> Result<()> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > 16_384 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Synthetic text exceeds UTF-16 budget",
        ));
    }
    let mut batch = Vec::with_capacity(units.len() * 2);
    for unit in units {
        batch.push(unicode(unit, false));
        batch.push(unicode(unit, true));
    }
    send(&batch)
}

pub fn mouse_move_relative(dx: i32, dy: i32) -> Result<()> {
    if !(-10_000..=10_000).contains(&dx) || !(-10_000..=10_000).contains(&dy) {
        return Err(Error::invalid(
            "Relative mouse delta exceeds contract bounds",
        ));
    }
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send(&[input])
}

pub fn click(button: &str) -> Result<()> {
    let (down, up) = match button {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        _ => return Err(Error::invalid("Unsupported mouse button")),
    };
    let make = |flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send(&[make(down), make(up)])
}

pub fn scroll(dx: i32, dy: i32) -> Result<()> {
    if !(-1_000..=1_000).contains(&dx) || !(-1_000..=1_000).contains(&dy) {
        return Err(Error::invalid("Scroll delta exceeds contract bounds"));
    }
    let mut inputs = Vec::with_capacity(2);
    let make = |delta: i32, flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    if dx != 0 {
        inputs.push(make(dx, MOUSEEVENTF_HWHEEL));
    }
    if dy != 0 {
        inputs.push(make(dy, MOUSEEVENTF_WHEEL));
    }
    if inputs.is_empty() {
        return Ok(());
    }
    send(&inputs)
}

fn button_flags(
    button: &str,
) -> Result<(
    windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
)> {
    match button {
        "left" => Ok((MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)),
        "middle" => Ok((MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP)),
        "right" => Ok((MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)),
        _ => Err(Error::invalid("Unsupported mouse button")),
    }
}

fn button_event(flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Put the cursor on an exact physical virtual-desktop point and confirm it arrived.
/// Call inside a `window::PhysicalPixelScope` so the point is not DPI-virtualized.
pub fn place_cursor(x: i32, y: i32) -> Result<()> {
    use windows::Win32::{
        Foundation::POINT,
        UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos},
    };
    // SAFETY: SetCursorPos/GetCursorPos take plain values / a local POINT.
    unsafe { SetCursorPos(x, y) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Windows refused to move the pointer (secure desktop or input boundary)",
        )
    })?;
    let mut actual = POINT::default();
    // SAFETY: as above.
    unsafe { GetCursorPos(&mut actual) }
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "Pointer position unavailable"))?;
    if actual.x != x || actual.y != y {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Pointer did not reach the requested point (clipped or moved by another input)",
        ));
    }
    Ok(())
}

/// The cursor's current physical virtual-desktop point. Call inside a
/// `window::PhysicalPixelScope`, like [`place_cursor`].
pub fn cursor_position() -> Result<(i32, i32)> {
    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes a local POINT.
    unsafe { GetCursorPos(&mut point) }
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "Pointer position unavailable"))?;
    Ok((point.x, point.y))
}

/// How long a click or drag gets to reach its window before the cursor goes back.
/// Windows queues injected button events, and moving the cursor before they are
/// processed would move where they land.
const RESTORE_SETTLE: std::time::Duration = std::time::Duration::from_millis(60);

/// Put the cursor back where the person left it after Semwright clicked or dragged at
/// `left_at`. If the cursor is no longer at `left_at`, the person has taken the mouse
/// back, so it is left alone. Returns whether the cursor was moved back.
pub fn restore_cursor(saved: (i32, i32), left_at: (i32, i32)) -> Result<bool> {
    if saved == left_at {
        return Ok(true);
    }
    std::thread::sleep(RESTORE_SETTLE);
    if cursor_position()? != left_at {
        return Ok(false);
    }
    place_cursor(saved.0, saved.1).map(|()| true)
}

/// Click `count` times (1 or 2) at the current cursor position in one atomic input batch,
/// so a double click falls within the system double-click time.
pub fn click_count(button: &str, count: u8) -> Result<()> {
    if !(1..=2).contains(&count) {
        return Err(Error::invalid("Click count must be 1 or 2"));
    }
    let (down, up) = button_flags(button)?;
    let mut batch = Vec::with_capacity(usize::from(count) * 2);
    for _ in 0..count {
        batch.push(button_event(down));
        batch.push(button_event(up));
    }
    send(&batch)
}

fn escape_key() -> [INPUT; 2] {
    let key = |key_up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    [key(false), key(true)]
}

/// Press `button`, travel through `path` (physical points), then run `before_release`. When the
/// travel and the check succeed, release at the last point. Otherwise press Escape first, which
/// cancels a drag in standard Windows drag loops, and then release. The button is always
/// released.
pub fn drag_through(
    button: &str,
    path: &[(i32, i32)],
    before_release: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let (down, up) = button_flags(button)?;
    send(&[button_event(down)])?;
    let travel = (|| {
        for (x, y) in path {
            place_cursor(*x, *y)?;
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        before_release()
    })();
    if travel.is_err() {
        let _ = send(&escape_key());
    }
    let release = send(&[button_event(up)]);
    travel.and(release)
}
