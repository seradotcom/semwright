use semwright_types::{Error, ErrorCode, Result};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};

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
