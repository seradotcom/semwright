//! Append-only metadata journal with bounded rotation and a SHA-256 hash chain.
//! This detects accidental corruption, not a malicious process with the same Unix UID.
#[cfg(unix)]
use semwright_protocol::current_uid;
use semwright_protocol::private_directory;
use semwright_types::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
/// One approval question as it actually happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalTrace {
    /// Surfaces the question reached, in order (`client`, `window`, `console`). Empty means
    /// no surface could show it, for example when no approver is configured.
    pub shown: Vec<String>,
    /// `approved_once`, `approved_in_client` (older clients only), `approved_for_session`,
    /// `declined`, `expired`, `cancelled`, `failed`, or `not_shown` when no surface could show
    /// the question.
    pub answer: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub sequence: u64,
    pub unix_ms: u64,
    pub phase: String,
    pub command: String,
    pub request_id: String,
    pub session_tag: String,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<InvocationProvenance>,
    pub decision: String,
    /// Operator-issued session grant this operation created or ran under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// Present only when this operation put an approval question to someone: where it was
    /// actually shown and what came back. Lets a reviewer count real prompts, not decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalTrace>,
    pub ok: Option<bool>,
    pub error_code: Option<ErrorCode>,
    pub outcome_known: bool,
    pub duration_ms: u64,
    pub previous: String,
    pub hash: String,
}
struct State {
    file: File,
    bytes: u64,
    sequence: u64,
    previous: String,
    tail: VecDeque<Record>,
}
pub struct Audit {
    /// Exclusive OS lock held for the journal's lifetime. Two brokers that share a
    /// state directory (for example on different sockets) would otherwise append
    /// with independent sequence counters and fork the hash chain.
    _writer_lock: File,
    path: PathBuf,
    max_bytes: u64,
    retention: usize,
    state: Mutex<State>,
}
#[cfg(unix)]
fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .append(true)
        .read(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != current_uid()
        || meta.mode() & 0o777 != 0o600
        || meta.nlink() != 1
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Audit must be a single-link user-owned regular file with mode 0600",
        ));
    }
    Ok(file)
}
#[cfg(target_os = "windows")]
fn open(path: &Path) -> Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Audit path requires a parent directory"))?;
    semwright_protocol::private_directory(parent)?;
    let file = OpenOptions::new()
        .append(true)
        .read(true)
        .create(true)
        .open(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows audit must be a regular non-link file inside the private state directory",
        ));
    }
    Ok(file)
}
// The single-writer lock below is implemented for Unix (flock) and Windows
// (LockFileEx). Any other target must add one before the broker can build.
#[cfg(not(any(unix, target_os = "windows")))]
compile_error!("audit writer lock is not implemented for this target");
/// Take the single-writer lock for `directory`, or fail without touching the journal.
fn writer_lock(directory: &Path) -> Result<File> {
    let path = directory.join("audit.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let file = options.open(&path)?;
    #[cfg(unix)]
    let locked = {
        use std::os::fd::AsRawFd;
        // SAFETY: flock only operates on this live owned descriptor. Closing releases it.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    };
    #[cfg(target_os = "windows")]
    let locked = semwright_platform_services::try_lock_session_file(&file)?;
    if !locked {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Another Semwright broker is already writing this audit journal. Stop it, or give this broker its own state directory",
        ));
    }
    Ok(file)
}
fn hash(record: &Record) -> Result<String> {
    let mut unsigned = record.clone();
    unsigned.hash.clear();
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(&unsigned)?)))
}
fn safe_id(text: &str) -> String {
    if text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        text.into()
    } else {
        "invalid-id".into()
    }
}
fn tag(session: &str) -> String {
    hex::encode(Sha256::digest(session.as_bytes()))[..16].into()
}
impl Audit {
    pub fn open(directory: &Path, max_bytes: u64, retention: usize) -> Result<Arc<Self>> {
        private_directory(directory)?;
        if !(65536..=67_108_864).contains(&max_bytes) || !(1..=16).contains(&retention) {
            return Err(Error::invalid("Audit rotation limits are out of range"));
        }
        let writer_lock = writer_lock(directory)?;
        let path = directory.join("audit.jsonl");
        let file = open(&path)?;
        let meta = file.metadata()?;
        if meta.len() > max_bytes + 8192 {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Audit file exceeds the configured bound; inspect it offline",
            ));
        }
        let mut tail = VecDeque::new();
        let mut previous = String::new();
        let mut sequence = 0;
        let reader = BufReader::new(file.try_clone()?);
        for line in reader.lines() {
            let line = line?;
            if line.len() > 8192 {
                return Err(Error::new(ErrorCode::Conflict, "Audit line exceeds budget"));
            }
            let record: Record = serde_json::from_str(&line).map_err(|_| {
                Error::new(
                    ErrorCode::Conflict,
                    "Audit is corrupt; refusing to overwrite evidence",
                )
            })?;
            if hash(&record)? != record.hash
                || (sequence > 0
                    && (record.sequence != sequence + 1 || record.previous != previous))
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Audit chain is corrupt; inspect before restarting",
                ));
            }
            sequence = record.sequence;
            previous = record.hash.clone();
            if tail.len() == 500 {
                tail.pop_front();
            }
            tail.push_back(record);
        }
        Ok(Arc::new(Self {
            _writer_lock: writer_lock,
            path,
            max_bytes,
            retention,
            state: Mutex::new(State {
                file,
                bytes: meta.len(),
                sequence,
                previous,
                tail,
            }),
        }))
    }
    fn append(&self, mut record: Record) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Audit lock poisoned"))?;
        if state.bytes >= self.max_bytes {
            state.file.sync_all()?;
            for index in (1..self.retention).rev() {
                let old = self.path.with_extension(format!("jsonl.{index}"));
                let new = self.path.with_extension(format!("jsonl.{}", index + 1));
                if old.exists() {
                    std::fs::rename(old, new)?;
                }
            }
            std::fs::rename(&self.path, self.path.with_extension("jsonl.1"))?;
            state.file = open(&self.path)?;
            state.bytes = 0;
        }
        record.sequence = state.sequence + 1;
        record.previous = state.previous.clone();
        record.hash = hash(&record)?;
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        state.file.write_all(&line)?;
        state.file.sync_data()?;
        state.bytes += line.len() as u64;
        state.sequence = record.sequence;
        state.previous = record.hash.clone();
        if state.tail.len() == 500 {
            state.tail.pop_front();
        }
        state.tail.push_back(record);
        Ok(())
    }
    pub fn tail(&self, limit: usize) -> Result<Vec<Record>> {
        let state = self
            .state
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Audit lock poisoned"))?;
        Ok(state
            .tail
            .iter()
            .skip(state.tail.len().saturating_sub(limit.min(500)))
            .cloned()
            .collect())
    }
    pub fn begin(self: &Arc<Self>, command: &str, id: &str, session: &str) -> Result<Scope> {
        self.begin_with_provenance(command, id, session, None)
    }
    pub fn begin_with_provenance(
        self: &Arc<Self>,
        command: &str,
        id: &str,
        session: &str,
        provenance: Option<InvocationProvenance>,
    ) -> Result<Scope> {
        let record = Record {
            sequence: 0,
            unix_ms: now(),
            phase: "start".into(),
            command: command.into(),
            request_id: safe_id(id),
            session_tag: tag(session),
            backend: "unselected".into(),
            provenance,
            decision: "not_evaluated".into(),
            grant: None,
            approval: None,
            ok: None,
            error_code: None,
            outcome_known: true,
            duration_ms: 0,
            previous: String::new(),
            hash: String::new(),
        };
        self.append(record.clone())?;
        Ok(Scope {
            audit: self.clone(),
            record,
            start: Instant::now(),
            finished: false,
        })
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
pub struct Scope {
    audit: Arc<Audit>,
    record: Record,
    start: Instant,
    finished: bool,
}
impl Scope {
    pub fn executed_provider(&mut self, provider: &str, generation: Option<u64>) {
        if let Some(provenance) = self.record.provenance.as_mut() {
            provenance.execution_provider = Some(provider.into());
            provenance.provider_generation = generation;
        }
    }
    pub fn provenance(&self) -> Option<InvocationProvenance> {
        self.record.provenance.clone()
    }
    pub fn backend(&mut self, backend: &str) {
        self.record.backend = backend.into();
    }
    pub fn decision(&mut self, decision: &str) {
        self.record.decision = decision.into();
    }
    pub fn approval(&mut self, trace: ApprovalTrace) {
        self.record.approval = Some(trace);
    }
    pub fn grant(&mut self, grant: &str) {
        self.record.grant = Some(grant.into());
    }
    pub fn grant_id(&self) -> Option<String> {
        self.record.grant.clone()
    }
    pub fn policy_decision(&self) -> &str {
        &self.record.decision
    }
    pub fn finish(&mut self, result: &Result<serde_json::Value>) -> Result<()> {
        self.record.phase = "finish".into();
        self.record.unix_ms = now();
        self.record.duration_ms = self.start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.record.ok = Some(result.is_ok());
        self.record.error_code = result.as_ref().err().map(|e| e.code);
        self.record.outcome_known = result.as_ref().err().is_none_or(|e| e.outcome_known);
        self.record.decision = match self.record.error_code {
            Some(ErrorCode::PolicyDenied | ErrorCode::PermissionDenied) => "deny",
            Some(ErrorCode::ConsentRequired) => "require_confirmation",
            _ => self.record.decision.as_str(),
        }
        .into();
        self.audit.append(self.record.clone())?;
        self.finished = true;
        Ok(())
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        if !self.finished {
            self.record.phase = "abandoned".into();
            self.record.ok = Some(false);
            self.record.error_code = Some(ErrorCode::Cancelled);
            self.record.outcome_known = false;
            self.record.unix_ms = now();
            self.record.duration_ms = self.start.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let _ = self.audit.append(self.record.clone());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn journal_contains_no_arguments() {
        let d = tempfile::tempdir().unwrap();
        let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
        let mut s = a.begin("clipboard.write", &unique_id(), "session").unwrap();
        s.finish(&Ok(serde_json::json!({"text":"SECRET-TEST"})))
            .unwrap();
        let text = std::fs::read_to_string(d.path().join("audit/audit.jsonl")).unwrap();
        assert!(!text.contains("SECRET-TEST"));
        assert_eq!(a.tail(9).unwrap().len(), 2);
    }
    #[test]
    fn second_writer_is_refused_until_the_first_closes() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("audit");
        let first = Audit::open(&dir, 65536, 2).unwrap();
        assert!(
            matches!(Audit::open(&dir, 65536, 2), Err(error) if error.code == ErrorCode::Conflict)
        );
        drop(first);
        assert!(Audit::open(&dir, 65536, 2).is_ok());
    }
    #[test]
    fn restart_verifies_chain() {
        let d = tempfile::tempdir().unwrap();
        {
            let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
            let mut s = a.begin("doctor", &unique_id(), "s").unwrap();
            s.finish(&Ok(serde_json::json!({}))).unwrap();
        }
        let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
        assert_eq!(a.tail(1).unwrap()[0].sequence, 2);
    }
    #[test]
    fn abandoned_requests_are_recorded() {
        let d = tempfile::tempdir().unwrap();
        let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
        drop(a.begin("ui.invoke", &unique_id(), "s").unwrap());
        assert_eq!(a.tail(1).unwrap()[0].phase, "abandoned");
    }
    #[test]
    fn tampering_fails_closed() {
        let d = tempfile::tempdir().unwrap();
        {
            let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
            drop(a.begin("doctor", &unique_id(), "s").unwrap());
        }
        let p = d.path().join("audit/audit.jsonl");
        let s = std::fs::read_to_string(&p)
            .unwrap()
            .replace("doctor", "edited");
        std::fs::write(p, s).unwrap();
        assert!(Audit::open(&d.path().join("audit"), 65536, 2).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn shared_existing_directory_is_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(Audit::open(directory.path(), 65536, 2), Err(error) if error.code == ErrorCode::PermissionDenied)
        );
    }
}
