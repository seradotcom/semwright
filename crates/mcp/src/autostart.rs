//! Opt-in broker auto-start for one-step onboarding (`semwright-mcp --start-broker`).
//!
//! The MCP frontend never chooses or broadens policy. When the broker is not
//! reachable it asks the sibling `semwright setup` (idempotent, never overwrites,
//! observe-only when it has to create a config) for the exact broker command,
//! verifies that the command is the sibling `semwrightd`, and starts it detached.
//! An existing owner configuration is used unchanged. The broker asks for approvals in
//! its own window (`--approval-dialog`); without one, sensitive actions are refused.
use semwright_protocol::broker_control;
use semwright_types::{Error, ErrorCode, Result};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::{Child, Stdio},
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
    last_attempt: Mutex<Option<Attempt>>,
}

struct Attempt {
    at: Instant,
    /// Kept to learn whether it exited. Dropping it leaves the broker running.
    broker: Option<Child>,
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
        if last
            .as_ref()
            .is_some_and(|attempt| attempt.at.elapsed() < RETRY_INTERVAL)
        {
            return Ok(false);
        }
        #[cfg(unix)]
        if std::fs::symlink_metadata(socket).is_ok() && !broker_control::remove_dead_socket(socket)?
        {
            // A live endpoint, or one we cannot prove dead and ours. The broker
            // never replaces it, and neither do we.
            return Err(broker_control::unanswered_endpoint());
        }
        #[cfg(not(unix))]
        let _ = socket;
        let attempt = last.insert(Attempt {
            at: Instant::now(),
            broker: None,
        });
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
        // A broker started for an MCP client has no terminal; approvals go to its own desktop
        // window, which the client cannot answer. The child is intentionally not awaited: it
        // outlives this MCP session like a user service and is reused by every later client.
        let child = broker_control::spawn(&program, &config)?;
        // Bind this session's connections to the broker it started. If the handle
        // cannot be retained, connections still get the same-user, same-session check.
        #[cfg(target_os = "windows")]
        let _ = semwright_protocol::retain_spawned_broker(&child);
        attempt.broker = Some(child);
        Ok(true)
    }

    /// Why the broker of the last attempt is not running, if it exited. It also exits when another
    /// client started one first, so this only tells something while no broker answers.
    pub async fn stopped(&self) -> Option<Error> {
        let mut last = self.last_attempt.lock().await;
        let broker = last.as_mut()?.broker.as_mut()?;
        matches!(broker.try_wait(), Ok(Some(_))).then(broker_control::did_not_start)
    }
}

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
