//! Which running app a permission is about.
//!
//! A permission granted for an app must not carry over to another program that happens to reuse
//! its process id, nor to a later run the person did not approve. `AppIdentity` names one running
//! process precisely (executable, package, process id and start time), and `app_key` names the
//! app across runs, for rules that outlive one process.
use serde::{Deserialize, Serialize};

/// One running app process, as the operating system reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppIdentity {
    /// Absolute path of the process image.
    pub executable: String,
    /// Windows package family name for packaged (UWP/MSIX) apps. Unpackaged apps, Electron
    /// apps included, have none and are known by their executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    pub pid: u32,
    /// The operating system's start marker for the process: a FILETIME on Windows, clock ticks
    /// since boot (`/proc/<pid>/stat` field 22) on Linux. Only compared for equality.
    pub started: u64,
}

impl AppIdentity {
    /// The app across runs: its package if it has one, else its executable path. Paths are
    /// compared case-insensitively where the file system is (Windows, macOS).
    ///
    /// The key depends on nothing but the package family name or the executable path, so it is
    /// the same text for the same install across restarts, and other files changing does not
    /// affect it. Whether an update keeps it depends on how the app installs:
    /// - Packaged Windows apps (UWP/MSIX) keep it. The family name has no version in it.
    /// - Apps updated in place keep it, because the executable stays at the same path.
    /// - Apps whose installer puts each version in its own folder change it. Squirrel-based
    ///   Electron apps such as `...\app-4.41.0\slack.exe` do this, as do side-by-side installs such
    ///   as `Blender 5.3\blender.exe` next to `Blender 5.2`. A new version then has a new key.
    pub fn app_key(&self) -> String {
        match &self.package {
            Some(package) => format!("package:{}", package.to_lowercase()),
            None => format!("exe:{}", normalize_executable(&self.executable)),
        }
    }

    /// Whether both name the same running process: same app, same process id and the same
    /// start time, so a reused process id never matches.
    pub fn same_process(&self, other: &AppIdentity) -> bool {
        self.pid == other.pid && self.started == other.started && self.app_key() == other.app_key()
    }
}

fn normalize_executable(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        let path = if cfg!(windows) {
            path.replace('/', "\\")
        } else {
            path.to_owned()
        };
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(executable: &str, package: Option<&str>, pid: u32, started: u64) -> AppIdentity {
        AppIdentity {
            executable: executable.into(),
            package: package.map(str::to_owned),
            pid,
            started,
        }
    }

    #[test]
    fn a_reused_process_id_is_not_the_same_process() {
        let first = app("/usr/bin/blender", None, 42, 1000);
        let later = app("/usr/bin/blender", None, 42, 2000);
        assert!(first.same_process(&first.clone()));
        assert!(!first.same_process(&later));
        assert_eq!(first.app_key(), later.app_key());
        assert!(!first.same_process(&app("/usr/bin/godot", None, 42, 1000)));
    }

    #[test]
    fn a_packaged_app_is_known_by_its_package() {
        let calculator = app(
            r"C:\Program Files\WindowsApps\Microsoft.WindowsCalculator_11.0_x64__8wekyb3d8bbwe\CalculatorApp.exe",
            Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe"),
            7,
            1,
        );
        assert_eq!(
            calculator.app_key(),
            "package:microsoft.windowscalculator_8wekyb3d8bbwe"
        );
        let slack = app("/opt/Slack/slack", None, 1, 1).app_key();
        if cfg!(windows) {
            assert_eq!(slack, r"exe:\opt\slack\slack");
        } else if cfg!(target_os = "macos") {
            assert_eq!(slack, "exe:/opt/slack/slack");
        } else {
            assert_eq!(slack, "exe:/opt/Slack/slack");
        }
    }

    #[test]
    fn identities_round_trip_and_reject_unknown_fields() {
        let identity = app("/usr/bin/blender", None, 42, 1000);
        let value = serde_json::to_value(&identity).unwrap();
        assert!(value.get("package").is_none());
        assert_eq!(
            serde_json::from_value::<AppIdentity>(value).unwrap(),
            identity
        );
        assert!(
            serde_json::from_value::<AppIdentity>(serde_json::json!({
                "executable": "/usr/bin/blender", "pid": 1, "started": 1, "extra": true
            }))
            .is_err()
        );
    }
}
