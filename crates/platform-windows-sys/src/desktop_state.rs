//! Whether the interactive input desktop is the user's own desktop.
//!
//! When the screen is locked, or a secure prompt (UAC, sign-in) is showing, Windows switches
//! input to the Winlogon desktop. Input sent from the user's session then goes nowhere and
//! window captures come back blank, so callers that would act on the desktop should wait.
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, GetLastError},
    System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    },
};

/// `Some(true)` when input currently goes to a desktop other than the user's `Default` one,
/// `Some(false)` when it goes to the user's desktop, `None` when Windows does not say.
pub fn input_desktop_locked() -> Option<bool> {
    // SAFETY: plain Win32 calls; the handle is closed on every path and the buffer outlives
    // the call that fills it.
    unsafe {
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            // The Winlogon desktop refuses ordinary processes.
            return (GetLastError() == ERROR_ACCESS_DENIED).then_some(true);
        }
        let mut name = [0u16; 64];
        let mut needed = 0u32;
        let read = GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * 2) as u32,
            &mut needed,
        );
        CloseDesktop(desktop);
        if read == 0 {
            return None;
        }
        let length = name
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(name.len());
        Some(!String::from_utf16_lossy(&name[..length]).eq_ignore_ascii_case("Default"))
    }
}
