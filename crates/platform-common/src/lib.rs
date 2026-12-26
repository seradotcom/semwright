//! Shared fixture, configuration and scoped-filesystem Backend; no desktop framework.
pub mod artifact;
pub mod fake;
pub mod filesystem;
pub mod keys;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod launch;
mod publish;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Owner-selected digest-pinned executable plus fixed argv. Not an agent-supplied command channel.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Application {
    pub executable: PathBuf,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Start a Chromium or Electron application (Chrome, Edge, Figma desktop, VS Code,
    /// Slack, ...) with its web accessibility tree already built, the way it would be
    /// for a screen reader. Without it these apps expose only an empty window until an
    /// assistive technology is detected.
    #[serde(default)]
    pub chromium_accessibility: bool,
}

/// Chromium switch that builds the renderer accessibility tree from startup.
pub const CHROMIUM_ACCESSIBILITY_SWITCH: &str = "--force-renderer-accessibility";

impl Application {
    /// The owner-configured arguments plus the accessibility switch when requested.
    pub fn launch_args(&self) -> Vec<String> {
        let mut args = self.args.clone();
        if self.chromium_accessibility
            && !args
                .iter()
                .any(|arg| arg.split('=').next() == Some(CHROMIUM_ACCESSIBILITY_SWITCH))
        {
            args.push(CHROMIUM_ACCESSIBILITY_SWITCH.to_owned());
        }
        args
    }
}

/// Shells, script hosts and privilege helpers are never application-launch targets: with
/// fixed arguments they would still turn a launch key into a general command channel.
pub fn is_command_host(executable: &std::path::Path) -> bool {
    let Some(name) = executable.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    let name = name.to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    matches!(
        stem,
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "env"
            | "sudo"
            | "doas"
            | "pkexec"
            | "su"
            | "osascript"
            | "open"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "wscript"
            | "cscript"
            | "mshta"
            | "rundll32"
            | "regsvr32"
            | "conhost"
            | "wsl"
            | "runas"
            | "explorer"
    )
}

/// Owner configuration for `screen.read_elements`. Only Linux runs an external recognizer;
/// Windows and macOS use the system OCR and need nothing here.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextRecognition {
    /// Digest-pinned Tesseract executable. Without it, Linux text recognition stays unavailable;
    /// the broker never searches `PATH` for it. `args` and `cwd` must be left empty.
    pub tesseract: Option<Application>,
}

#[cfg(test)]
fn fixture_root(path: &std::path::Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        // Windows confinement accepts ordinary absolute drive paths; canonicalize
        // returns device syntax that the production boundary deliberately refuses.
        assert!(path.is_absolute());
        path.to_path_buf()
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.canonicalize().unwrap()
    }
}

#[cfg(test)]
mod application_tests {
    use super::*;

    fn app(args: &[&str], chromium_accessibility: bool) -> Application {
        Application {
            executable: PathBuf::from("/opt/app/app"),
            sha256: "0".repeat(64),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            cwd: None,
            chromium_accessibility,
        }
    }

    #[test]
    fn chromium_accessibility_adds_the_switch_once() {
        assert_eq!(app(&["--x"], false).launch_args(), vec!["--x"]);
        assert_eq!(
            app(&["--x"], true).launch_args(),
            vec!["--x", CHROMIUM_ACCESSIBILITY_SWITCH]
        );
        assert_eq!(
            app(&["--force-renderer-accessibility=complete"], true).launch_args(),
            vec!["--force-renderer-accessibility=complete"]
        );
    }

    #[test]
    fn configuration_without_the_field_still_parses() {
        let parsed: Application =
            serde_json::from_str(r#"{"executable":"/opt/app/app","sha256":"","cwd":null}"#)
                .unwrap();
        assert!(!parsed.chromium_accessibility);
    }

    #[test]
    fn command_hosts_are_recognised_on_every_platform_spelling() {
        for path in [
            "/bin/sh",
            "/usr/bin/osascript",
            "/usr/bin/open",
            r"C:\Windows\System32\cmd.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.EXE",
            "rundll32.exe",
        ] {
            let path = path.replace('\\', "/");
            assert!(is_command_host(std::path::Path::new(&path)), "{path}");
        }
        for path in [
            "/Applications/Figma.app/Contents/MacOS/Figma",
            "Figma.exe",
            "/usr/bin/blender",
        ] {
            assert!(!is_command_host(std::path::Path::new(path)), "{path}");
        }
    }
}
