//! How owner tools on this machine find, stop and start the broker.
//!
//! The broker describes itself in a small file inside its private runtime folder. An owner tool
//! that changed the configuration leaves a stop request beside it, and the broker shuts down the
//! ordinary way. The runtime folder can never be granted to an agent, so no command an agent
//! sends reaches these files.
use crate::runtime_directory;
use semwright_types::{Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Stdio,
};

const RECORD_FILE: &str = "broker.json";
const STOP_FILE: &str = "broker-stop.json";
const LOG_FILE: &str = "broker-autostart.log";
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// A driver the owner configured that this broker is running without.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverOff {
    pub id: String,
    pub reason: String,
}

/// What the running broker says about itself. Only the broker on the default endpoint writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerRecord {
    pub version: u32,
    pub pid: u32,
    pub config: Option<PathBuf>,
    /// Started exactly as [`spawn`] starts it, so stopping it and spawning it again brings back
    /// the same broker. False for a broker in a terminal or a service.
    pub respawnable: bool,
    /// [`now_ms`] just before it read its configuration. A later change needs a restart.
    pub started_ms: u64,
    #[serde(default)]
    pub drivers_off: Vec<DriverOff>,
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopRequest {
    pid: u32,
}

fn write_private(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let result = (|| -> Result<()> {
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        drop(file);
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn read_private<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// Broker side: publish this process and forget stop requests left for an earlier one.
pub fn publish(runtime: &Path, record: &BrokerRecord) -> Result<()> {
    remove(&runtime.join(STOP_FILE))?;
    write_private(&runtime.join(RECORD_FILE), record)
}

/// Broker side: remove this process's record on shutdown.
pub fn retract(runtime: &Path, pid: u32) -> Result<()> {
    match published(runtime)? {
        Some(record) if record.pid == pid => remove(&runtime.join(RECORD_FILE)),
        _ => Ok(()),
    }
}

/// Broker side: true once, when an owner tool asked this process to stop.
pub fn take_stop_request(runtime: &Path, pid: u32) -> bool {
    let path = runtime.join(STOP_FILE);
    match read_private::<StopRequest>(&path) {
        Ok(Some(request)) if request.pid == pid => remove(&path).is_ok(),
        _ => false,
    }
}

/// Owner side: the record of the broker that last published one. It may have crashed since.
pub fn published(runtime: &Path) -> Result<Option<BrokerRecord>> {
    read_private(&runtime.join(RECORD_FILE))
}

/// Owner side: ask the broker with this process ID to finish and exit.
pub fn request_stop(runtime: &Path, pid: u32) -> Result<()> {
    write_private(&runtime.join(STOP_FILE), &StopRequest { pid })
}

/// Start `program` as a detached broker that asks for approvals in its own desktop window. The
/// child is not awaited: it outlives the caller like a user service.
pub fn spawn(program: &Path, config: &Path) -> Result<std::process::Child> {
    let mut command = std::process::Command::new(program);
    command
        .arg("--config")
        .arg(config)
        .arg("--approval-dialog")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log_file()?);
    detach(&mut command);
    Ok(command.spawn()?)
}

/// Remove a socket left behind by a broker that crashed, and only that.
///
/// Returns `true` when the endpoint was proven dead and removed: the socket and
/// its parent directory are owned by this user, the parent is private (0700),
/// and connecting is refused because nothing listens on it. Anything else is
/// left untouched and reported by the caller.
#[cfg(unix)]
pub fn remove_dead_socket(socket: &Path) -> Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let uid = crate::current_uid();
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

/// Where a broker started by [`spawn`] writes its diagnostics.
pub fn log_path() -> Result<PathBuf> {
    Ok(runtime_directory()?.join(LOG_FILE))
}

/// The last line of a broker's log, which says why it exited.
pub fn last_words(log: &Path) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(4096)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    let line = tail.lines().rfind(|line| !line.trim().is_empty())?;
    Some(
        line.trim()
            .trim_end_matches('.')
            .chars()
            .take(600)
            .collect(),
    )
}

/// Why the broker that [`spawn`] started is not running, in the words of its log.
pub fn did_not_start() -> Error {
    let log = match log_path() {
        Ok(log) => log,
        Err(error) => return error,
    };
    Error::unavailable(format!(
        "The broker did not start: {}. See {}",
        last_words(&log).unwrap_or_else(|| "it gave no reason".into()),
        log.display()
    ))
}

/// Broker diagnostics go to an owner-only log beside the broker endpoint.
fn log_file() -> Result<Stdio> {
    let path = log_path()?;
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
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
    // Own process group: closing the parent does not signal the broker.
    command.process_group(0);
}
#[cfg(target_os = "windows")]
fn detach(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // The broker outlives this process, so it must not hold the output its caller is reading.
    semwright_platform_services::keep_standard_streams();
    command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}
#[cfg(not(any(unix, target_os = "windows")))]
fn detach(_command: &mut std::process::Command) {}

/// The error for an endpoint that is present but belongs to nothing that answers.
pub fn unanswered_endpoint() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "Broker endpoint exists but is not answering. Stop the old broker or inspect the stale socket before retrying",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(pid: u32) -> BrokerRecord {
        BrokerRecord {
            version: 1,
            pid,
            config: Some(PathBuf::from("/config/daemon.toml")),
            respawnable: true,
            started_ms: 1,
            drivers_off: vec![],
        }
    }

    #[test]
    fn a_stop_request_reaches_only_the_broker_it_names_and_only_once() {
        let runtime = tempfile::tempdir().unwrap();
        publish(runtime.path(), &record(41)).unwrap();
        request_stop(runtime.path(), 41).unwrap();
        assert!(!take_stop_request(runtime.path(), 42));
        assert!(take_stop_request(runtime.path(), 41));
        assert!(!take_stop_request(runtime.path(), 41));
    }

    #[test]
    fn a_new_broker_ignores_requests_left_for_an_earlier_one() {
        let runtime = tempfile::tempdir().unwrap();
        request_stop(runtime.path(), 41).unwrap();
        publish(runtime.path(), &record(41)).unwrap();
        assert!(!take_stop_request(runtime.path(), 41));
    }

    #[test]
    fn a_broker_retracts_only_its_own_record() {
        let runtime = tempfile::tempdir().unwrap();
        assert_eq!(published(runtime.path()).unwrap(), None);
        publish(runtime.path(), &record(41)).unwrap();
        retract(runtime.path(), 40).unwrap();
        assert_eq!(published(runtime.path()).unwrap(), Some(record(41)));
        retract(runtime.path(), 41).unwrap();
        assert_eq!(published(runtime.path()).unwrap(), None);
    }
}
