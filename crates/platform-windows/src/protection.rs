//! Apps Semwright never exposes to an agent: password managers, Windows credential and
//! sign-in prompts, and Semwright itself. Covers window listing, every command that takes a
//! window reference, and the UI Automation tree (`ui.*`).
use semwright_platform_windows_sys::window;
use semwright_types::{Error, ErrorCode};
use std::{collections::BTreeMap, path::Path};

/// Executables whose windows Semwright never lists, captures, reads or sends input to:
/// password managers, Windows credential and sign-in prompts, and Semwright itself (its
/// approval window must never be clickable by an agent). Compared case-insensitively with the
/// file name of the window's process image.
pub(crate) const PROTECTED_EXECUTABLES: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "keepass.exe",
    "keepassxc.exe",
    "dashlane.exe",
    "lastpass.exe",
    "enpass.exe",
    "nordpass.exe",
    "roboform.exe",
    "keeperpasswordmanager.exe",
    "proton pass.exe",
    "protonpass.exe",
    "credentialuibroker.exe",
    "consent.exe",
    "logonui.exe",
    "semwrightd.exe",
    "semwright-mcp.exe",
    "semwright.exe",
    "semwright-sandbox.exe",
];

pub(crate) fn protected_image(image: Option<&Path>) -> bool {
    image
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            PROTECTED_EXECUTABLES.contains(&name.as_str())
        })
}

/// Whether a window belongs to a protected process. The broker's own windows (its approval
/// window) are covered by its executable name; matching by process id instead would also hide
/// windows of any program that embeds the backend, such as a test fixture.
pub(crate) fn protected_window(w: &window::NativeWindow) -> bool {
    protected_image(w.image.as_deref())
}

pub(crate) fn protected_error() -> Error {
    Error::new(
        ErrorCode::PermissionDenied,
        "This window belongs to a password manager, a credential prompt or Semwright itself; Semwright never reads or controls it",
    )
}

/// Remembers which processes are protected, keyed by process id and start time so a reused
/// process id is looked up again.
#[derive(Default)]
pub(crate) struct ProtectedProcesses(BTreeMap<u32, (u64, bool)>);

/// Processes remembered at once; the cache is cleared when it grows past this.
const MAX_REMEMBERED: usize = 4096;

impl ProtectedProcesses {
    pub(crate) fn is_protected(&mut self, pid: u32) -> bool {
        // A process that refuses even a query handle (csrss.exe and other system processes)
        // reports generation 0; its image is looked up the same way.
        let start = window::process_creation_time(pid).unwrap_or(0);
        if let Some((known, protected)) = self.0.get(&pid)
            && *known == start
        {
            return *protected;
        }
        let protected = protected_image(window::process_image(pid).as_deref());
        if self.0.len() >= MAX_REMEMBERED {
            self.0.clear();
        }
        self.0.insert(pid, (start, protected));
        protected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_managers_and_semwright_windows_are_protected() {
        for image in [
            r"C:\Users\user\AppData\Local\1Password\app\8\1Password.exe",
            r"C:\Program Files\KeePassXC\KeePassXC.exe",
            r"C:\Windows\System32\CredentialUIBroker.exe",
            r"C:\Users\user\AppData\Local\Semwright\bin\semwrightd.exe",
        ] {
            assert!(protected_image(Some(Path::new(image))), "{image}");
        }
        for image in [
            r"C:\Windows\notepad.exe",
            r"C:\Program Files\Blender\blender.exe",
        ] {
            assert!(!protected_image(Some(Path::new(image))), "{image}");
        }
        assert!(!protected_image(None));
    }

    #[test]
    fn the_current_process_is_looked_up_once_per_generation() {
        let mut known = ProtectedProcesses::default();
        let pid = std::process::id();
        // A test binary is not protected, and asking again answers from the cache.
        assert!(!known.is_protected(pid));
        assert!(!known.is_protected(pid));
        assert_eq!(known.0.len(), 1);
    }
}
