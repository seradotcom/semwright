//! Apps Semwright never exposes to an agent: password managers, Windows credential and
//! sign-in prompts, and Semwright itself. Covers window listing, every command that takes a
//! window reference, and the UI Automation tree (`ui.*`).
use semwright_platform_windows_sys::window;
use semwright_types::{Error, ErrorCode};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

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

/// Web browsers. Their windows and controls host pages from any origin in one process, so an
/// app permission is never offered for them. Compared like [`PROTECTED_EXECUTABLES`].
pub(crate) const BROWSER_EXECUTABLES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "msedgewebview2.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "vivaldi.exe",
    "arc.exe",
    "chromium.exe",
    "iexplore.exe",
    "waterfox.exe",
    "librewolf.exe",
    "zen.exe",
];

/// System processes that own windows of other programs: one process id there does not stand for
/// one application.
const SHARED_HOSTS: &[&str] = &["applicationframehost.exe", "dllhost.exe", "rundll32.exe"];

/// Programs that run what is typed into them: terminals, and the shell with its Run box and
/// address bar.
const INPUT_RUNNERS: &[&str] = &[
    "windowsterminal.exe",
    "openconsole.exe",
    "conhost.exe",
    "cmd.exe",
    "powershell.exe",
    "powershell_ise.exe",
    "pwsh.exe",
    "wsl.exe",
    "bash.exe",
    "mintty.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "kitty.exe",
    "putty.exe",
    "explorer.exe",
    "taskmgr.exe",
    "mmc.exe",
    "regedit.exe",
];

fn listed(list: &[&str], image: &Path) -> bool {
    image
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| list.contains(&name.to_ascii_lowercase().as_str()))
}

/// Whether one process hosts content of several origins or programs, judged by its executable.
pub(crate) fn shared_process(image: &Path) -> bool {
    listed(BROWSER_EXECUTABLES, image) || listed(SHARED_HOSTS, image)
}

/// Whether text typed into this program can run.
pub(crate) fn runs_input(image: &Path) -> bool {
    listed(INPUT_RUNNERS, image)
}

/// UI Automation framework ids of web content: Chromium (browsers, Electron, WebView2) and
/// Gecko (Firefox).
const WEB_FRAMEWORKS: &[&str] = &["chrome", "gecko"];

/// Whether a control is web content or belongs to a web browser.
pub(crate) fn web_content(framework: &str, image: Option<&Path>) -> bool {
    WEB_FRAMEWORKS.contains(&framework.to_ascii_lowercase().as_str())
        || image
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| BROWSER_EXECUTABLES.contains(&name.to_ascii_lowercase().as_str()))
}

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

/// Whether a process is protected, from its executable image if it could be read.
fn classify(image: Option<&Path>, unidentified_allowed: bool) -> bool {
    match image {
        Some(image) => protected_image(Some(image)),
        None => !unidentified_allowed,
    }
}

/// Remembers which processes are protected, keyed by process id and start time so a reused
/// process id is looked up again.
///
/// A process whose executable cannot be read counts as protected: the check fails closed.
/// The one exception is a process named with `allow_unidentified`, which the UI Automation
/// actor uses for the owner of the desktop root (`csrss.exe`, which refuses every query) so the
/// desktop itself stays walkable; its children are checked on their own.
#[derive(Default)]
pub(crate) struct ProtectedProcesses {
    known: BTreeMap<u32, (u64, bool)>,
    unidentified_allowed: BTreeSet<u32>,
}

/// Processes remembered at once; the cache is cleared when it grows past this.
const MAX_REMEMBERED: usize = 4096;

impl ProtectedProcesses {
    /// Let one process that cannot be identified through (see the type's documentation).
    pub(crate) fn allow_unidentified(&mut self, pid: u32) {
        self.unidentified_allowed.insert(pid);
    }

    pub(crate) fn is_protected(&mut self, pid: u32) -> bool {
        // A process that refuses even a query handle has no readable start time. Its answer is
        // never cached, so a later process that reuses the id is looked up again.
        let start = window::process_creation_time(pid).ok();
        if let Some(start) = start
            && let Some((known, protected)) = self.known.get(&pid)
            && *known == start
        {
            return *protected;
        }
        let protected = classify(
            window::process_image(pid).as_deref(),
            self.unidentified_allowed.contains(&pid),
        );
        if let Some(start) = start {
            if self.known.len() >= MAX_REMEMBERED {
                self.known.clear();
            }
            self.known.insert(pid, (start, protected));
        }
        protected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_of_other_content_and_programs_that_run_input_are_known() {
        let shared = |name: &str| shared_process(Path::new(name));
        assert!(shared(r"C:\Windows\System32\ApplicationFrameHost.exe"));
        assert!(shared(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        ));
        assert!(!shared(r"C:\Windows\notepad.exe"));
        assert!(runs_input(Path::new(r"C:\Windows\System32\cmd.exe")));
        assert!(runs_input(Path::new(r"C:\Windows\Explorer.EXE")));
        assert!(!runs_input(Path::new(r"C:\Windows\notepad.exe")));
    }

    #[test]
    fn web_content_and_browsers_never_get_an_app_permission() {
        let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
        let code = Path::new(r"C:\Users\user\AppData\Local\Programs\Microsoft VS Code\Code.exe");
        // Pages in Chromium (browsers, Electron, WebView2) and Firefox, whatever the process.
        assert!(web_content("Chrome", Some(code)));
        assert!(web_content("chrome", Some(notepad)));
        assert!(web_content("Gecko", None));
        // Every control of a browser, including its own toolbar.
        for image in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Mozilla Firefox\firefox.exe",
        ] {
            assert!(web_content("Win32", Some(Path::new(image))), "{image}");
        }
        // Native controls of other apps.
        assert!(!web_content("Win32", Some(notepad)));
        assert!(!web_content("WinUI", Some(code)));
        assert!(!web_content("", None));
    }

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
        assert_eq!(known.known.len(), 1);
    }

    #[test]
    fn a_process_that_cannot_be_identified_is_protected_unless_allowed() {
        assert!(classify(None, false));
        assert!(!classify(None, true));
        // An allowed process is still judged by its image when the image can be read.
        assert!(classify(
            Some(Path::new(r"C:\Program Files\KeePassXC\KeePassXC.exe")),
            true
        ));
        assert!(!classify(Some(Path::new(r"C:\Windows\notepad.exe")), false));
    }

    #[test]
    fn a_process_that_does_not_exist_fails_closed_and_is_not_remembered() {
        let mut known = ProtectedProcesses::default();
        assert!(known.is_protected(u32::MAX - 2));
        assert!(known.known.is_empty());
    }
}
