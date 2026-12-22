//! Reach, start and restart the broker on this computer.
use semwright_protocol::{
    self as ipc,
    broker_control::{self, BrokerRecord},
};
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A broker loads every configured application before it answers.
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// It finishes what it is doing before it stops.
const STOP_TIMEOUT: Duration = Duration::from_secs(20);
const START_ATTEMPTS: u32 = 5;
const POLL: Duration = Duration::from_millis(250);

pub async fn connect() -> Result<ipc::Client> {
    let socket = ipc::default_socket()?;
    let ticket = ipc::default_session_ticket(&socket)?;
    ipc::connect_persistent(&socket, &ticket).await
}

/// One read-only command. Its answer is the command's own data.
pub async fn ask(client: &mut ipc::Client, command: &str, args: Value) -> Result<Value> {
    let envelope = client
        .execute(
            unique_id(),
            ExecuteRequest {
                command: command.into(),
                args,
                dry_run: false,
                backend: None,
            },
        )
        .await?;
    match envelope {
        Envelope { ok: true, data, .. } => Ok(data.unwrap_or(Value::Null)),
        Envelope { error, .. } => Err(error.unwrap_or_else(|| {
            Error::new(
                ErrorCode::Internal,
                "The broker reported a failure without an error",
            )
        })),
    }
}

/// The broker as this command finds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    Stopped,
    /// Started by an MCP client or by this command, with this configuration.
    Ours(BrokerRecord),
    /// Running in a terminal, as a service, with another configuration, or an older version.
    Foreign {
        /// What the owner has to do to restart it.
        how: String,
        /// When it read this configuration, or 0 when it reads another one.
        started_ms: u64,
    },
}

impl Found {
    /// It runs, but it read the configuration before `changed_ms`.
    pub fn is_stale(&self, changed_ms: u64) -> bool {
        match self {
            Self::Stopped => false,
            Self::Ours(record) => record.started_ms <= changed_ms,
            Self::Foreign { started_ms, .. } => *started_ms <= changed_ms,
        }
    }
}

pub async fn find(config: &Path) -> Result<Found> {
    if connect().await.is_err() {
        return Ok(Found::Stopped);
    }
    let runtime = ipc::runtime_directory()?;
    let record = broker_control::published(&runtime).unwrap_or_default();
    Ok(match record {
        Some(record) if record.config.as_deref() == Some(config) => {
            if record.respawnable {
                Found::Ours(record)
            } else {
                Found::Foreign {
                    how: format!(
                        "The broker (process {}) was started by hand or by a service. Restart it the same way",
                        record.pid
                    ),
                    started_ms: record.started_ms,
                }
            }
        }
        Some(record) => Found::Foreign {
            how: format!(
                "The running broker (process {}) uses another configuration: {}. Start one with `semwrightd --config {}`",
                record.pid,
                record
                    .config
                    .map_or_else(|| "none".into(), |path| path.display().to_string()),
                config.display()
            ),
            started_ms: 0,
        },
        None => Found::Foreign {
            how: "The running broker is from an earlier version. Close it, or your MCP client, and start it again"
                .into(),
            started_ms: 0,
        },
    })
}

/// Why the running broker left the Godot driver off, if it did.
pub fn driver_problem(record: &BrokerRecord) -> Option<String> {
    record
        .drivers_off
        .iter()
        .find(|driver| driver.id == super::registration::DRIVER_ID)
        .map(|driver| driver.reason.clone())
}

pub async fn stop(record: &BrokerRecord) -> Result<()> {
    let runtime = ipc::runtime_directory()?;
    broker_control::request_stop(&runtime, record.pid)?;
    let started = Instant::now();
    loop {
        // Gone, or already replaced by one that an MCP client started.
        let current = broker_control::published(&runtime).unwrap_or_default();
        if current.is_none_or(|current| current.pid != record.pid) {
            return Ok(());
        }
        if started.elapsed() > STOP_TIMEOUT {
            return Err(Error::new(
                ErrorCode::Timeout,
                format!(
                    "The broker (process {}) did not stop. Close it and run this command again",
                    record.pid
                ),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Start the broker beside this program and wait until it answers.
pub async fn start(daemon: &Path, config: &Path) -> Result<ipc::Client> {
    if let Ok(client) = connect().await {
        return Ok(client);
    }
    #[cfg(unix)]
    {
        let socket = ipc::default_socket()?;
        if std::fs::symlink_metadata(&socket).is_ok()
            && !broker_control::remove_dead_socket(&socket)?
        {
            return Err(broker_control::unanswered_endpoint());
        }
    }
    let started = Instant::now();
    let mut child = broker_control::spawn(daemon, config)?;
    let mut attempts = 1;
    loop {
        if let Ok(client) = connect().await {
            return Ok(client);
        }
        // Ours exits when an MCP client started one first, which then answers, and when the
        // previous broker still holds its files, which another attempt settles.
        if child.try_wait()?.is_some() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if attempts < START_ATTEMPTS && connect().await.is_err() {
                child = broker_control::spawn(daemon, config)?;
                attempts += 1;
                continue;
            }
            if attempts < START_ATTEMPTS {
                continue;
            }
        } else if started.elapsed() < START_TIMEOUT {
            tokio::time::sleep(POLL).await;
            continue;
        }
        let log = broker_control::log_path()?;
        return Err(Error::unavailable(format!(
            "The broker did not start: {}. See {}",
            last_words(&log).unwrap_or_else(|| "it gave no reason".into()),
            log.display()
        )));
    }
}

/// Editor of `project` that is connected to the broker now.
pub async fn paired_editor(client: &mut ipc::Client, project: &str) -> Option<Value> {
    let answer = ask(client, "driver.godot.session.list", json!({}))
        .await
        .ok()?;
    answer["sessions"]
        .as_array()?
        .iter()
        .find(|session| session["project"] == project)
        .cloned()
}

pub fn sibling(name: &str) -> Result<PathBuf> {
    let current = std::env::current_exe()?;
    let folder = current
        .parent()
        .ok_or_else(|| Error::unavailable("Cannot locate the Semwright programs folder"))?;
    Ok(folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

/// Where the platform code expects the sandbox helper; its name has no `.exe` in that contract.
pub fn sandbox_helper() -> Result<PathBuf> {
    Ok(sibling("semwright-sandbox")?.with_extension(""))
}

/// The last line of a broker's log, which says why it exited.
fn last_words(log: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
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
            .take(300)
            .collect(),
    )
}
