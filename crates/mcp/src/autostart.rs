//! Opt-in broker auto-start for one-step onboarding (`semwright-mcp --start-broker`).
//!
//! The MCP frontend never chooses or broadens policy. When the broker is not
//! reachable it asks the sibling `semwright setup` (idempotent, never overwrites,
//! observe-only when it has to create a config) for the exact broker command,
//! verifies that the command is the sibling `semwrightd`, and starts it detached.
//! An existing owner configuration is used unchanged. No approval console is
//! attached, so sensitive actions keep failing with `ConsentRequired`.
use semwright_types::{Error, ErrorCode, Result};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Do not respawn more often than this when a broker keeps failing to start.
const RETRY_INTERVAL: Duration = Duration::from_secs(20);

#[cfg(target_os = "windows")]
fn sibling(bin_dir: &Path, name: &str) -> PathBuf {
    bin_dir.join(format!("{name}.exe"))
}
#[cfg(not(target_os = "windows"))]
fn sibling(bin_dir: &Path, name: &str) -> PathBuf {
    bin_dir.join(name)
}

pub struct Autostart {
    bin_dir: PathBuf,
    last_attempt: Mutex<Option<Instant>>,
}

/// The broker command that `semwright setup` reports, accepted only when it is
/// the sibling daemon started with `--config <path>` and nothing else.
pub fn broker_command(setup: &Value, bin_dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let parts = setup
        .pointer("/next/broker")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::unavailable("Setup did not report a broker command"))?;
    let text = |index: usize| parts.get(index).and_then(Value::as_str);
    let (Some(program), Some("--config"), Some(config), 3) =
        (text(0), text(1), text(2), parts.len())
    else {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Setup reported an unexpected broker command; refusing to start it",
        ));
    };
    let program = PathBuf::from(program);
    let config = PathBuf::from(config);
    if program != sibling(bin_dir, "semwrightd") || !config.is_absolute() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Broker command must be the sibling semwrightd with an absolute config",
        ));
    }
    Ok((program, config))
}

impl Autostart {
    pub fn new(bin_dir: PathBuf) -> Self {
        Self {
            bin_dir,
            last_attempt: Mutex::new(None),
        }
    }

    pub fn from_current_exe() -> Result<Self> {
        let current = std::env::current_exe()?;
        let bin_dir = current
            .parent()
            .ok_or_else(|| Error::unavailable("Cannot locate the Semwright binary directory"))?;
        Ok(Self::new(bin_dir.to_path_buf()))
    }

    /// Start the broker once per retry interval. Returns `true` when a new
    /// broker process was launched and the caller should wait for its endpoint.
    pub async fn ensure_started(&self, socket: &Path) -> Result<bool> {
        let mut last = self.last_attempt.lock().await;
        if last.is_some_and(|at| at.elapsed() < RETRY_INTERVAL) {
            return Ok(false);
        }
        #[cfg(unix)]
        if std::fs::symlink_metadata(socket).is_ok() && !remove_dead_socket(socket)? {
            // A live endpoint, or one we cannot prove dead and ours. The broker
            // never replaces it, and neither do we.
            return Err(Error::new(
                ErrorCode::Unavailable,
                "Broker endpoint exists but is not answering. Stop the old broker or inspect the stale socket before retrying",
            ));
        }
        #[cfg(not(unix))]
        let _ = socket;
        *last = Some(Instant::now());
        let setup = tokio::process::Command::new(sibling(&self.bin_dir, "semwright"))
            .args(["--json", "setup"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output();
        let setup = tokio::time::timeout(Duration::from_secs(15), setup)
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "semwright setup timed out"))??;
        if !setup.status.success() {
            return Err(Error::unavailable(
                "semwright setup failed; run it in a terminal to see why",
            ));
        }
        let report: Value = serde_json::from_slice(&setup.stdout)?;
        let (program, config) = broker_command(&report, &self.bin_dir)?;
        let mut command = std::process::Command::new(&program);
        // A broker started for an MCP client has no terminal; approvals go to its own desktop
        // window, which the client cannot answer.
        command
            .arg("--config")
            .arg(&config)
            .arg("--approval-dialog")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log_file()?);
        detach(&mut command);
        // The child is intentionally not awaited: it outlives this MCP session
        // like a user service and is reused by every later client.
        let child = command.spawn()?;
        // Bind this session's connections to the broker it started. If the handle
        // cannot be retained, connections still get the same-user, same-session check.
        #[cfg(target_os = "windows")]
        let _ = semwright_protocol::retain_spawned_broker(&child);
        drop(child);
        Ok(true)
    }
}

/// Remove a socket left behind by a broker that crashed, and only that.
///
/// Returns `true` when the endpoint was proven dead and removed: the socket and
/// its parent directory are owned by this user, the parent is private (0700),
/// and connecting is refused because nothing listens on it. Anything else is
/// left untouched and reported by the caller.
#[cfg(unix)]
fn remove_dead_socket(socket: &Path) -> Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let uid = semwright_protocol::current_uid();
    let Some(parent) = socket.parent() else {
        return Ok(false);
    };
    let directory = std::fs::symlink_metadata(parent)?;
    let file = std::fs::symlink_metadata(socket)?;
    let private = directory.is_dir()
        && directory.uid() == uid
        && directory.permissions().mode() & 0o077 == 0
        && file.file_type().is_socket()
        && file.uid() == uid;
    if !private {
        return Ok(false);
    }
    match std::os::unix::net::UnixStream::connect(socket) {
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
            // Re-check that the same inode is still there before removing it.
            let again = std::fs::symlink_metadata(socket)?;
            if again.ino() != file.ino() || again.dev() != file.dev() {
                return Ok(false);
            }
            std::fs::remove_file(socket)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Broker diagnostics go to an owner-only log beside the broker endpoint.
fn log_file() -> Result<Stdio> {
    let dir = semwright_protocol::runtime_directory()?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("broker-autostart.log");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    // Keep the log bounded: restart it once it grows past 1 MiB.
    if file.metadata()?.len() > 1024 * 1024 {
        file.set_len(0)?;
    }
    Ok(Stdio::from(file))
}

#[cfg(unix)]
fn detach(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    // Own process group: closing the MCP client does not signal the broker.
    command.process_group(0);
}
#[cfg(target_os = "windows")]
fn detach(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}
#[cfg(not(any(unix, target_os = "windows")))]
fn detach(_command: &mut std::process::Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_only_sibling_daemon_with_config() {
        let bin = PathBuf::from("/opt/semwright/bin");
        let ok = json!({"next":{"broker":[sibling(&bin,"semwrightd"),"--config","/opt/semwright/config/daemon.toml"]}});
        let (program, config) = broker_command(&ok, &bin).unwrap();
        assert_eq!(program, sibling(&bin, "semwrightd"));
        assert!(config.ends_with("daemon.toml"));

        for bad in [
            json!({"next":{"broker":["/tmp/evil","--config","/c.toml"]}}),
            json!({"next":{"broker":[sibling(&bin,"semwrightd"),"--config","/c.toml","--approval-console"]}}),
            json!({"next":{"broker":[sibling(&bin,"semwrightd"),"--fake","/c.toml"]}}),
            json!({"next":{"broker":[sibling(&bin,"semwrightd"),"--config","relative.toml"]}}),
            json!({"next":{}}),
        ] {
            assert!(broker_command(&bad, &bin).is_err(), "{bad}");
        }
    }
}
