//! Whether somebody could be using the user's desktop right now.
//!
//! Two states take it away, and neither implies the other:
//!
//! - The session is locked. The lock screen itself (clock and picture) is drawn on the user's
//!   own `Default` desktop, so the input desktop alone does not show it. Windows reports the
//!   lock as a session flag.
//! - Input goes to the Winlogon desktop: a password or PIN prompt, or a secure prompt (UAC)
//!   over an unlocked session.
//!
//! Input sent from the user's session then goes nowhere and window captures come back blank,
//! so callers that would act on the desktop should wait.
use windows::{
    Win32::System::RemoteDesktop::{
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOEXW,
        WTSQuerySessionInformationW, WTSSessionInfoEx,
    },
    core::PWSTR,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, GetLastError},
    System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
    },
};

/// `WTS_SESSIONSTATE_LOCK` and `WTS_SESSIONSTATE_UNLOCK`; any other value is "unknown".
const SESSION_LOCKED: i32 = 0;
const SESSION_UNLOCKED: i32 = 1;

/// `Some(true)` when the session is locked or input goes to a secure desktop, `Some(false)`
/// when the user's desktop is available, `None` when Windows does not say.
pub fn input_desktop_locked() -> Option<bool> {
    either_locked(session_locked(), secure_input_desktop())
}

/// One sign of a lock is enough; "available" needs at least one answer and no sign of a lock.
fn either_locked(session: Option<bool>, desktop: Option<bool>) -> Option<bool> {
    match (session, desktop) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, None) => None,
        _ => Some(false),
    }
}

fn session_state(flags: i32) -> Option<bool> {
    match flags {
        SESSION_LOCKED => Some(true),
        SESSION_UNLOCKED => Some(false),
        _ => None,
    }
}

fn session_locked() -> Option<bool> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: on success Windows allocates `buffer` and reports its size. It is read only when
    // it holds a whole WTSINFOEXW of level 1, and is freed exactly once.
    unsafe {
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
        .ok()?;
        if buffer.is_null() {
            return None;
        }
        let state = (bytes as usize >= std::mem::size_of::<WTSINFOEXW>())
            .then(|| std::ptr::read_unaligned(buffer.0.cast::<WTSINFOEXW>()))
            .filter(|info| info.Level == 1)
            .and_then(|info| session_state(info.Data.WTSInfoExLevel1.SessionFlags));
        WTSFreeMemory(buffer.0.cast());
        state
    }
}

/// `Some(true)` when input currently goes to a desktop other than the user's `Default` one,
/// `Some(false)` when it goes to the user's desktop, `None` when Windows does not say.
fn secure_input_desktop() -> Option<bool> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_screen_counts_while_input_stays_on_the_user_desktop() {
        // The clock screen: session locked, input desktop still `Default`.
        assert_eq!(either_locked(Some(true), Some(false)), Some(true));
        // A UAC prompt: session unlocked, input on the secure desktop.
        assert_eq!(either_locked(Some(false), Some(true)), Some(true));
        assert_eq!(either_locked(None, Some(true)), Some(true));
        assert_eq!(either_locked(Some(false), Some(false)), Some(false));
        assert_eq!(either_locked(None, Some(false)), Some(false));
        assert_eq!(either_locked(None, None), None);
    }

    #[test]
    fn only_documented_session_flags_are_an_answer() {
        assert_eq!(session_state(0), Some(true));
        assert_eq!(session_state(1), Some(false));
        assert_eq!(session_state(-1), None);
    }

    #[test]
    fn asking_windows_twice_is_safe() {
        let _ = input_desktop_locked();
        let _ = input_desktop_locked();
    }
}
