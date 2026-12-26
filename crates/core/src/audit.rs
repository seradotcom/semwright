//! Append-only metadata journal with bounded rotation and a SHA-256 hash chain.
//! This detects accidental corruption, not a malicious process with the same Unix UID.
//! Rotation forgets requests that changed nothing; the others are kept apart, see `audit/kept.rs`.
mod kept;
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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
/// The longest record accepted when reading a journal.
const MAX_LINE: usize = 8192;
/// Records held in memory for `audit.tail`, of each kind.
const TAIL: usize = 500;
pub(super) const NATIVE_MUX: &str = "driver.mlt-video.av.mux";
const MLT_PROVIDER: &str = "driver:mlt-video";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeMuxCompletion {
    args_sha256: String,
    result_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifact_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sealed_tools_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    media_inputs: Option<NativeMuxInputs>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeMuxInputs {
    pub video_sha256: String,
    pub audio_sha256: String,
}

fn matched_mux_input(
    request: &serde_json::Value,
    result: &serde_json::Value,
    key: &str,
) -> Option<String> {
    let original = request.get(key)?.as_str()?;
    (original.len() == 64
        && original
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && result.get(key)?.as_str()? == original)
        .then(|| original.to_owned())
}

pub(super) struct VerifiedNativeMux {
    pub descriptor_sha256: String,
    pub completed_unix_ms: u64,
    pub sealed_tools_sha256: Option<String>,
    pub media_inputs: Option<NativeMuxInputs>,
}

fn mux_digest(value: &serde_json::Value) -> Option<String> {
    semwright_project_graph::composition::canonical_digest(value)
        .ok()
        .map(|digest| digest.as_str().to_owned())
}

/// Changes of one kind that a governed plan could not type: the kind of node, what about it
/// differed, and how many such changes the plan held. Node names and values stay out of the
/// journal like every argument; aggregated over time, these entries rank what an adapter should
/// type next.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpaqueTrace {
    pub node_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aspects: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sensitive: bool,
    pub count: u32,
}
/// One approval question as it actually happened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalTrace {
    /// Surfaces the question reached, in order (`client`, `window`, `console`). Empty means
    /// no surface could show it, for example when no approver is configured.
    pub shown: Vec<String>,
    /// `approved_once`, `approved_for_session`,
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
    /// The most the operation could do. A dry run is read-only. Absent when the command is
    /// unknown and in journals written before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<Risk>,
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_request_id: Option<String>,
    pub session_tag: String,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<InvocationProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_mux_completion: Option<NativeMuxCompletion>,
    pub decision: String,
    /// Operator-issued session grant this operation created or ran under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    /// Present only when this operation put an approval question to someone: where it was
    /// actually shown and what came back. Lets a reviewer count real prompts, not decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalTrace>,
    /// Present when the session worked in a project: which policy took part in the decision,
    /// what it said and which remembered rule applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::project_policy::ProjectTrace>,
    /// Present on a governed proposal whose plan has changes it could not type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque: Option<Vec<OpaqueTrace>>,
    pub ok: Option<bool>,
    pub error_code: Option<ErrorCode>,
    pub outcome_known: bool,
    pub duration_ms: u64,
    pub previous: String,
    pub hash: String,
}
impl Record {
    /// Whether something may have changed, or a person was asked. A request that failed with a
    /// known outcome changed nothing, and refused requests cost nothing to send, so keeping
    /// them would let a client fill the space the others need.
    fn matters(&self) -> bool {
        let asked = self
            .approval
            .as_ref()
            .is_some_and(|approval| !approval.shown.is_empty());
        asked
            || (self.risk != Some(Risk::ReadOnly)
                && !(self.ok == Some(false) && self.outcome_known))
    }
}
/// The latest records, oldest first.
#[derive(Default)]
struct Tail(VecDeque<Record>);
impl Tail {
    fn push(&mut self, record: Record) {
        if self.0.len() == TAIL {
            self.0.pop_front();
        }
        self.0.push_back(record);
    }
    fn last(&self, limit: usize) -> Vec<Record> {
        self.0
            .iter()
            .skip(self.0.len().saturating_sub(limit))
            .cloned()
            .collect()
    }
}
struct State {
    file: File,
    bytes: u64,
    sequence: u64,
    previous: String,
    tail: Tail,
    /// Finished operations that [`Record::matters`], which other requests cannot push out.
    changes: Tail,
    kept: kept::Kept,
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
        Self::open_keeping(
            directory,
            max_bytes,
            retention,
            kept::KEEP_BYTES,
            kept::KEEP_FOR,
        )
    }
    fn open_keeping(
        directory: &Path,
        max_bytes: u64,
        retention: usize,
        keep_bytes: u64,
        keep_for: Duration,
    ) -> Result<Arc<Self>> {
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
        let kept = kept::Kept::open(directory, max_bytes, keep_bytes, keep_for)?;
        let mut tail = Tail::default();
        let mut previous = String::new();
        let mut sequence = 0;
        let reader = BufReader::new(file.try_clone()?);
        for line in reader.lines() {
            let line = line?;
            if line.len() > MAX_LINE {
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
            tail.push(record);
        }
        let changes = earlier_changes(&path, retention, &kept)?;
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
                changes,
                kept,
            }),
        }))
    }
    fn append(&self, mut record: Record) -> Result<()> {
        let mut state = self.lock()?;
        if state.bytes >= self.max_bytes {
            state.file.sync_all()?;
            let oldest = self
                .path
                .with_extension(format!("jsonl.{}", self.retention));
            if oldest.exists() {
                state.kept.take_from(&oldest)?;
            }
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
        if record.phase != "start" && record.matters() {
            state.changes.push(record.clone());
        }
        state.tail.push(record);
        Ok(())
    }
    /// The latest `limit` records.
    pub fn tail(&self, limit: usize) -> Result<Vec<Record>> {
        Ok(self.lock()?.tail.last(limit))
    }
    /// The latest `limit` operations that may have changed something or that a person was asked
    /// about, however many other requests came after them.
    pub fn changes(&self, limit: usize) -> Result<Vec<Record>> {
        Ok(self.lock()?.changes.last(limit))
    }
    /// Refuse an operation of this risk when its record could no longer be kept.
    pub fn require_room(&self, risk: Risk) -> Result<()> {
        if risk != Risk::ReadOnly && self.lock()?.kept.full()? {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "The record of past changes is full, so no change is allowed. The owner must move the kept-*.jsonl files out of the audit folder",
            ));
        }
        Ok(())
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Audit lock poisoned"))
    }
    pub(super) fn verified_native_mux(
        &self,
        session: &str,
        request_id: &str,
        args_sha256: &str,
        result_sha256: &str,
        artifact_sha256: &str,
    ) -> Result<Option<VerifiedNativeMux>> {
        if request_id.len() != 32 || !request_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let state = self.lock()?;
        let session_digest = hex::encode(Sha256::digest(session.as_bytes()));
        let session_tag = &session_digest[..16];
        let mut records = state
            .tail
            .0
            .iter()
            .filter(|row| row.session_tag == session_tag && row.request_id == request_id);
        let (Some(start), Some(finish), None) = (records.next(), records.next(), records.next())
        else {
            return Ok(None);
        };
        let proof = finish.native_mux_completion.as_ref().filter(|proof| {
            start.command == NATIVE_MUX
                && start.phase == "start"
                && finish.command == NATIVE_MUX
                && finish.phase == "finish"
                && finish.backend == MLT_PROVIDER
                && finish.outcome_known
                && finish.ok == Some(true)
                && proof.args_sha256 == args_sha256
                && proof.result_sha256 == result_sha256
                && proof.artifact_sha256.as_deref() == Some(artifact_sha256)
                && proof.session_sha256.as_deref() == Some(session_digest.as_str())
        });
        Ok(proof.and_then(|proof| {
            let provenance = finish.provenance.as_ref()?;
            Some(VerifiedNativeMux {
                descriptor_sha256: provenance.descriptor_sha256.clone(),
                completed_unix_ms: finish.unix_ms,
                sealed_tools_sha256: proof.sealed_tools_sha256.clone(),
                media_inputs: proof.media_inputs.clone(),
            })
        }))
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
        self.begin_with_parent_provenance(command, None, id, session, provenance, None)
    }
    pub fn begin_with_parent_provenance(
        self: &Arc<Self>,
        command: &str,
        risk: Option<Risk>,
        id: &str,
        session: &str,
        provenance: Option<InvocationProvenance>,
        parent_request_id: Option<&str>,
    ) -> Result<Scope> {
        let record = Record {
            sequence: 0,
            unix_ms: now(),
            phase: "start".into(),
            command: command.into(),
            risk,
            request_id: safe_id(id),
            parent_request_id: parent_request_id.map(safe_id),
            session_tag: tag(session),
            backend: "unselected".into(),
            provenance,
            native_mux_completion: None,
            decision: "not_evaluated".into(),
            grant: None,
            approval: None,
            project: None,
            opaque: None,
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
            native_mux_session: (command == NATIVE_MUX)
                .then(|| hex::encode(Sha256::digest(session.as_bytes()))),
            native_mux_tools: None,
            finished: false,
        })
    }
}
/// What [`Audit::changes`] shows after a restart: the newest first, until there are enough.
fn earlier_changes(path: &Path, retention: usize, kept: &kept::Kept) -> Result<Tail> {
    let mut found = vec![];
    let mut add = |records: Vec<Record>| {
        found.extend(
            records
                .into_iter()
                .rev()
                .filter(|record| record.phase != "start" && record.matters()),
        );
        found.len() >= TAIL
    };
    let mut enough = add(kept::read(path)?);
    for index in 1..=retention {
        let rotated = path.with_extension(format!("jsonl.{index}"));
        if enough || !rotated.exists() {
            break;
        }
        enough = add(kept::read(&rotated)?);
    }
    if !enough {
        add(kept.newest());
    }
    found.truncate(TAIL);
    Ok(Tail(found.into_iter().rev().collect()))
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
    native_mux_session: Option<String>,
    native_mux_tools: Option<String>,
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
    pub fn project(&mut self, trace: crate::project_policy::ProjectTrace) {
        self.record.project = Some(trace);
    }
    /// The rule the owner kept while answering this operation's question.
    pub fn project_rule(&mut self, rule: &str) {
        if let Some(trace) = self.record.project.as_mut() {
            trace.rule = Some(rule.into());
        }
    }
    pub fn grant(&mut self, grant: &str) {
        self.record.grant = Some(grant.into());
    }
    /// What the plan of a governed proposal could not type; nothing when it typed everything.
    pub fn opaque(&mut self, traces: Vec<OpaqueTrace>) {
        self.record.opaque = (!traces.is_empty()).then_some(traces);
    }
    pub fn grant_id(&self) -> Option<String> {
        self.record.grant.clone()
    }
    pub fn policy_decision(&self) -> &str {
        &self.record.decision
    }
    pub(super) fn observe_native_mux_tools(&mut self, digest: String) {
        self.native_mux_tools = Some(digest);
    }

    pub(super) fn finish_dispatch(
        &mut self,
        request: &ExecuteRequest,
        result: &Result<serde_json::Value>,
    ) -> Result<()> {
        // Qualify only the provider result returned after the Broker's normal
        // policy and output checks. A record of success alone cannot attest
        // which bytes were delivered in that invocation.
        if request.command == NATIVE_MUX
            && self.record.command == NATIVE_MUX
            && !request.dry_run
            && self.record.backend == MLT_PROVIDER
            && self.record.request_id != "invalid-id"
            && matches!(
                self.record.decision.as_str(),
                "allow" | "allow_after_confirmation"
            )
            && self.record.provenance.as_ref().is_some_and(|source| {
                source.source == SourceKind::Driver
                    && source.provider == MLT_PROVIDER
                    && source.execution_provider.as_deref() == Some(MLT_PROVIDER)
                    && source.provider_generation.is_some()
            })
            && let Ok(output) = result
            && let Some(session_sha256) = self.native_mux_session.take()
            && let (Some(args_sha256), Some(result_sha256), Some(artifact_sha256)) = (
                mux_digest(&request.args),
                mux_digest(output),
                output
                    .pointer("/artifact/sha256")
                    .and_then(serde_json::Value::as_str),
            )
            && artifact_sha256.len() == 64
            && artifact_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            let media_inputs = match (
                matched_mux_input(&request.args, output, "video_sha256"),
                matched_mux_input(&request.args, output, "audio_sha256"),
            ) {
                (Some(video_sha256), Some(audio_sha256)) => Some(NativeMuxInputs {
                    video_sha256,
                    audio_sha256,
                }),
                _ => None,
            };
            self.record.native_mux_completion = Some(NativeMuxCompletion {
                args_sha256,
                result_sha256,
                artifact_sha256: Some(artifact_sha256.into()),
                session_sha256: Some(session_sha256),
                sealed_tools_sha256: self.native_mux_tools.take(),
                media_inputs,
            });
        }
        self.finish(result)
    }

    pub fn finish(&mut self, result: &Result<serde_json::Value>) -> Result<()> {
        self.record.phase = "finish".into();
        self.record.unix_ms = now();
        self.record.duration_ms = self.start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.record.ok = Some(result.is_ok());
        self.record.error_code = result.as_ref().err().map(|e| e.code);
        self.record.outcome_known = result.as_ref().err().is_none_or(|e| e.outcome_known);
        let deferred = result
            .as_ref()
            .err()
            .is_some_and(|error| error.deferred.is_some());
        self.record.decision = match self.record.error_code {
            Some(ErrorCode::PolicyDenied | ErrorCode::PermissionDenied) => "deny",
            // Set aside by an unattended run: nobody was asked and nothing ran.
            Some(ErrorCode::ConsentRequired) if deferred => "deferred",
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
            self.record.native_mux_completion = None;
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
        reopen(&dir);
    }

    /// Open a journal again after this test closed it. The tests share one process, and a child
    /// that another test is starting holds a copy of every open file, this lock among them, from
    /// its fork until it runs its program. A broker opens its journal once per process, so it does
    /// not meet this.
    fn reopen(directory: &Path) -> Arc<Audit> {
        reopen_with(|| Audit::open(directory, 65536, 2))
    }
    fn reopen_with(open: impl Fn() -> Result<Arc<Audit>>) -> Arc<Audit> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            match open() {
                Err(error)
                    if error.message.starts_with("Another Semwright broker")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                opened => return opened.unwrap(),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_child_that_is_starting_only_delays_opening_again() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    let _ = std::process::Command::new("true").status();
                }
            });
            for _ in 0..100 {
                drop(reopen(&directory));
            }
            done.store(true, Ordering::SeqCst);
        });
    }
    #[test]
    fn completed_mlts_bind_arguments_and_result_across_audit_reopen() {
        const COMMAND: &str = "driver.mlt-video.av.mux";
        const PROVIDER: &str = "driver:mlt-video";
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("audit");
        let request = ExecuteRequest {
            command: COMMAND.into(),
            args: serde_json::json!({
                "output_path":"private-mux-selector.mp4",
                "video_sha256":"1".repeat(64),
                "audio_sha256":"2".repeat(64)
            }),
            dry_run: false,
            backend: Some(PROVIDER.into()),
        };
        let output = serde_json::json!({
            "artifact":{"path":"private-output.mp4","sha256":"a".repeat(64)},
            "video_sha256":"1".repeat(64),
            "audio_sha256":"2".repeat(64)
        });
        assert!(matched_mux_input(&request.args, &output, "video_sha256").is_some());
        let mut swapped = output.clone();
        swapped["video_sha256"] = serde_json::json!("2".repeat(64));
        assert!(matched_mux_input(&request.args, &swapped, "video_sha256").is_none());
        let provenance = InvocationProvenance {
            provider: PROVIDER.into(),
            source: SourceKind::Driver,
            provider_version: "1".into(),
            capability_version: "1".into(),
            descriptor_sha256: "b".repeat(64),
            untrusted_metadata: true,
            catalog_revision: 1,
            execution_provider: None,
            provider_generation: None,
        };
        let original = unique_id();
        let unknown = unique_id();
        {
            let audit = Audit::open(&directory, 65536, 2).unwrap();
            let start = |id: &str, backend: &str| {
                let mut scope = audit
                    .begin_with_provenance(COMMAND, id, "owner-session", Some(provenance.clone()))
                    .unwrap();
                scope.backend(backend);
                scope.executed_provider(backend, Some(1));
                scope.decision("allow");
                scope
            };
            let mut completed = start(&original, PROVIDER);
            completed.observe_native_mux_tools("e".repeat(64));
            completed
                .finish_dispatch(&request, &Ok(output.clone()))
                .unwrap();
            start(&unknown, PROVIDER)
                .finish_dispatch(
                    &request,
                    &Err(Error::unavailable("Lost native result").uncertain()),
                )
                .unwrap();
            start(&unique_id(), "driver:other")
                .finish_dispatch(&request, &Ok(output.clone()))
                .unwrap();
            start(&unique_id(), PROVIDER)
                .finish_dispatch(
                    &ExecuteRequest {
                        dry_run: true,
                        ..request.clone()
                    },
                    &Ok(output.clone()),
                )
                .unwrap();
        }
        let audit = reopen(&directory);
        let rows = audit.tail(16).unwrap();
        let bound = rows
            .iter()
            .filter_map(|row| row.native_mux_completion.as_ref().map(|proof| (row, proof)))
            .collect::<Vec<_>>();
        assert_eq!(bound.len(), 1);
        let (row, proof) = bound[0];
        assert_eq!(row.request_id, original);
        assert_eq!(row.phase, "finish");
        assert!(row.outcome_known);
        assert_eq!(proof.args_sha256, mux_digest(&request.args).unwrap());
        assert_eq!(proof.result_sha256, mux_digest(&output).unwrap());
        assert_ne!(
            proof.result_sha256,
            mux_digest(&serde_json::json!({
                "artifact":{"path":"private-output.mp4","sha256":"c".repeat(64)}
            }))
            .unwrap()
        );
        let matches = |session: &str, request: &str, args: &str, result: &str, artifact: &str| {
            audit
                .verified_native_mux(session, request, args, result, artifact)
                .unwrap()
                .is_some()
        };
        let artifact = "a".repeat(64);
        let verified = audit
            .verified_native_mux(
                "owner-session",
                &original,
                &proof.args_sha256,
                &proof.result_sha256,
                &artifact,
            )
            .unwrap()
            .unwrap();
        assert_eq!(verified.sealed_tools_sha256, Some("e".repeat(64)));
        let media = verified.media_inputs.unwrap();
        assert_eq!(media.video_sha256, "1".repeat(64));
        assert_eq!(media.audio_sha256, "2".repeat(64));
        let wrong = "f".repeat(64);
        assert!(matches(
            "owner-session",
            &original,
            &proof.args_sha256,
            &proof.result_sha256,
            &artifact
        ));
        assert!(!matches(
            "other-session",
            &original,
            &proof.args_sha256,
            &proof.result_sha256,
            &artifact
        ));
        assert!(!matches(
            "owner-session",
            &unknown,
            &proof.args_sha256,
            &proof.result_sha256,
            &artifact
        ));
        assert!(!matches(
            "owner-session",
            &original,
            &wrong,
            &proof.result_sha256,
            &artifact
        ));
        assert!(!matches(
            "owner-session",
            &original,
            &proof.args_sha256,
            &wrong,
            &artifact
        ));
        assert!(!matches(
            "owner-session",
            &original,
            &proof.args_sha256,
            &proof.result_sha256,
            &wrong
        ));
        let bytes = std::fs::read_to_string(directory.join("audit.jsonl")).unwrap();
        assert!(
            !bytes.contains("private-mux-selector.mp4") && !bytes.contains("private-output.mp4")
        );
        // A later abandoned dispatch cannot be settled by the earlier completion.
        drop(audit.begin(COMMAND, &original, "owner-session").unwrap());
        assert!(!matches(
            "owner-session",
            &original,
            &proof.args_sha256,
            &proof.result_sha256,
            &artifact
        ));
    }
    #[test]
    fn restart_verifies_chain() {
        let d = tempfile::tempdir().unwrap();
        {
            let a = Audit::open(&d.path().join("audit"), 65536, 2).unwrap();
            let mut s = a.begin("doctor", &unique_id(), "s").unwrap();
            s.finish(&Ok(serde_json::json!({}))).unwrap();
        }
        let a = reopen(&d.path().join("audit"));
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
    #[test]
    fn legacy_parentless_row_reopens_and_new_parent_link_is_hash_chained() {
        // Fixed legacy schema bytes, independently hashed without the new optional field.
        const LEGACY: &str = concat!(
            r#"{"sequence":1,"unix_ms":1,"phase":"finish","command":"doctor","request_id":"11111111111111111111111111111111","session_tag":"0123456789abcdef","backend":"unselected","decision":"not_evaluated","ok":true,"error_code":null,"outcome_known":true,"duration_ms":0,"previous":"","hash":"5869866073cad869a451f0124d91a987040ab1cf55c6d2f0466eaf703546d8c5"}"#,
            "\n"
        );
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        private_directory(&directory).unwrap();
        let path = directory.join("audit.jsonl");
        {
            let mut file = open(&path).unwrap();
            file.write_all(LEGACY.as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        {
            let a = Audit::open(&directory, 65536, 2).unwrap();
            let rows = a.tail(8).unwrap();
            assert_eq!(rows.len(), 1);
            assert!(rows[0].parent_request_id.is_none());
            assert_eq!(
                rows[0].hash,
                "5869866073cad869a451f0124d91a987040ab1cf55c6d2f0466eaf703546d8c5"
            );
            let mut scope = a
                .begin_with_parent_provenance(
                    "driver.fixture.ping",
                    None,
                    "22222222222222222222222222222222",
                    "test-session",
                    None,
                    Some("33333333333333333333333333333333"),
                )
                .unwrap();
            scope.finish(&Ok(serde_json::json!({}))).unwrap();
        }
        {
            let a = reopen(&directory);
            let rows = a.tail(8).unwrap();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[1].previous, rows[0].hash);
            assert_eq!(rows[2].previous, rows[1].hash);
            assert_eq!(
                rows[2].parent_request_id.as_deref(),
                Some("33333333333333333333333333333333")
            );
        }
        let bytes = std::fs::read_to_string(&path).unwrap();
        assert!(bytes.starts_with(LEGACY));
        assert_eq!(
            bytes
                .matches("\"parent_request_id\":\"33333333333333333333333333333333\"")
                .count(),
            2
        );
        let tampered = bytes.replace(
            "\"parent_request_id\":\"33333333333333333333333333333333\"",
            "\"parent_request_id\":\"44444444444444444444444444444444\"",
        );
        std::fs::write(&path, tampered).unwrap();
        assert!(matches!(
            Audit::open(&directory, 65536, 2),
            Err(error) if error.code == ErrorCode::Conflict
        ));
    }
    fn restore_audit_test_file(directory: &Path, name: &str, bytes: &[u8]) {
        private_directory(directory).unwrap();
        let path = directory.join(name);
        assert!(
            !path.exists(),
            "restore fixture must never replace an existing file"
        );
        let mut file = open(&path).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    fn canonical_audit_test_segment(directory: &Path, bytes: &[u8]) -> Vec<Record> {
        // Audit::open currently reads only its active filename. This disposable
        // byte-identical copy exercises that same canonical reader for a retained
        // segment; it is not a new reader or an automatic archive validation API.
        restore_audit_test_file(directory, "audit.jsonl", bytes);
        let audit = Audit::open(directory, 65536, 2).unwrap();
        let rows = audit.tail(500).unwrap();
        assert_eq!(
            rows.len(),
            bytes.iter().filter(|byte| **byte == b'\n').count()
        );
        drop(audit);
        assert_eq!(std::fs::read(directory.join("audit.jsonl")).unwrap(), bytes);
        rows
    }

    #[test]
    fn retained_parent_links_survive_real_rotation_restore_and_typed_validation() {
        const PARENT: &str = "11111111111111111111111111111111";
        const ABANDONED: &str = "22222222222222222222222222222222";
        const FINISHED: &str = "33333333333333333333333333333333";
        const APPENDED: &str = "44444444444444444444444444444444";
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("original");
        let audit = Audit::open(&source, 65536, 2).unwrap();
        drop(
            audit
                .begin_with_parent_provenance(
                    "driver.fixture.mutate",
                    None,
                    ABANDONED,
                    "original-session",
                    None,
                    Some(PARENT),
                )
                .unwrap(),
        );
        let mut completed = audit
            .begin_with_parent_provenance(
                "driver.fixture.read",
                None,
                FINISHED,
                "original-session",
                None,
                Some(PARENT),
            )
            .unwrap();
        completed.finish(&Ok(serde_json::json!({}))).unwrap();
        drop(completed);

        // Reach the real minimum rotation budget with real ordinary scopes.
        // Do not edit State.bytes or manually fabricate a rotated filename.
        for number in 0..256_u32 {
            let mut ordinary = audit
                .begin(
                    "doctor",
                    &format!("{:032x}", number + 1000),
                    "original-session",
                )
                .unwrap();
            ordinary.finish(&Ok(serde_json::json!({}))).unwrap();
            drop(ordinary);
            if source.join("audit.jsonl.1").exists() {
                break;
            }
        }
        drop(audit);
        assert!(source.join("audit.jsonl.1").exists());
        assert!(!source.join("audit.jsonl.2").exists());
        let active_bytes = std::fs::read(source.join("audit.jsonl")).unwrap();
        let retained_bytes = std::fs::read(source.join("audit.jsonl.1")).unwrap();
        assert!(retained_bytes.len() >= 65536);
        assert!(!active_bytes.is_empty());
        let retained = canonical_audit_test_segment(
            &temporary.path().join("compatible-retained-reader"),
            &retained_bytes,
        );
        assert_eq!(retained[0].sequence, 1);
        for (index, child, phase, known, ok) in [
            (0, ABANDONED, "start", true, None),
            (1, ABANDONED, "abandoned", false, Some(false)),
            (2, FINISHED, "start", true, None),
            (3, FINISHED, "finish", true, Some(true)),
        ] {
            let row = &retained[index];
            assert_eq!(row.request_id, child);
            assert_eq!(row.parent_request_id.as_deref(), Some(PARENT));
            assert_eq!(row.phase, phase);
            assert_eq!(row.outcome_known, known);
            assert_eq!(row.ok, ok);
        }
        assert_eq!(retained[1].error_code, Some(ErrorCode::Cancelled));

        // Restore the complete retained inventory, not a new-state rollback.
        let restored = temporary.path().join("restored-original-state");
        restore_audit_test_file(&restored, "audit.jsonl.1", &retained_bytes);
        restore_audit_test_file(&restored, "audit.jsonl", &active_bytes);
        let reopened = Audit::open(&restored, 65536, 2).unwrap();
        let active = reopened.tail(500).unwrap();
        assert!(active.iter().all(|row| row.parent_request_id.is_none()));
        assert_eq!(active[0].previous, retained.last().unwrap().hash);
        assert_eq!(active[0].sequence, retained.last().unwrap().sequence + 1);
        let previous = active.last().unwrap().clone();
        let mut appended = reopened
            .begin("doctor", APPENDED, "restored-session")
            .unwrap();
        appended.finish(&Ok(serde_json::json!({}))).unwrap();
        drop(appended);
        drop(reopened);
        let reopened = reopen(&restored);
        let rows = reopened.tail(2).unwrap();
        assert_eq!(rows[0].sequence, previous.sequence + 1);
        assert_eq!(rows[0].previous, previous.hash);
        assert_eq!(rows[1].sequence, rows[0].sequence + 1);
        assert_eq!(rows[1].previous, rows[0].hash);
        assert_eq!(rows[1].request_id, APPENDED);
        assert_eq!(rows[1].phase, "finish");
        drop(reopened);
        assert!(
            std::fs::read(restored.join("audit.jsonl"))
                .unwrap()
                .starts_with(&active_bytes)
        );
        assert_eq!(
            std::fs::read(restored.join("audit.jsonl.1")).unwrap(),
            retained_bytes
        );

        let original_text = std::str::from_utf8(&retained_bytes).unwrap();
        let field = format!(",\"parent_request_id\":\"{PARENT}\"");
        assert_eq!(original_text.matches(field.as_str()).count(), 4);
        for (case, replacement) in [
            (
                "changed-parent",
                ",\"parent_request_id\":\"55555555555555555555555555555555\"",
            ),
            ("removed-parent", ""),
        ] {
            // Only the parent field changes. The original stored hashes, sequence
            // and previous fields are deliberately retained, never repaired.
            let tampered = original_text.replacen(field.as_str(), replacement, 1);
            assert!(tampered.contains(format!("\"hash\":\"{}\"", retained[0].hash).as_str()));
            let case_directory = temporary.path().join(case);
            restore_audit_test_file(&case_directory, "audit.jsonl.1", tampered.as_bytes());
            restore_audit_test_file(&case_directory, "audit.jsonl", &active_bytes);

            // Opening only the active file does not validate retained history.
            drop(Audit::open(&case_directory, 65536, 2).unwrap());
            let checked_segment = case_directory.join("retained-segment-reader");
            restore_audit_test_file(&checked_segment, "audit.jsonl", tampered.as_bytes());
            assert!(matches!(
                Audit::open(&checked_segment, 65536, 2),
                Err(error) if error.code == ErrorCode::Conflict
            ));
            assert_eq!(
                std::fs::read(checked_segment.join("audit.jsonl")).unwrap(),
                tampered.as_bytes()
            );
            assert_eq!(
                std::fs::read(case_directory.join("audit.jsonl.1")).unwrap(),
                tampered.as_bytes()
            );
        }
        assert_eq!(
            std::fs::read(source.join("audit.jsonl")).unwrap(),
            active_bytes
        );
        assert_eq!(
            std::fs::read(source.join("audit.jsonl.1")).unwrap(),
            retained_bytes
        );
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

    /// A journal small enough to rotate every few hundred requests.
    fn small(directory: &Path, keep_bytes: u64, keep_for: Duration) -> Arc<Audit> {
        reopen_with(|| Audit::open_keeping(directory, 65536, 2, keep_bytes, keep_for))
    }
    fn request(audit: &Arc<Audit>, risk: Risk, result: Result<serde_json::Value>) -> String {
        let id = unique_id();
        audit
            .begin_with_parent_provenance("fixture.run", Some(risk), &id, "s", None, None)
            .unwrap()
            .finish(&result)
            .unwrap();
        id
    }
    /// More harmless requests than the whole journal can hold.
    fn flood(audit: &Arc<Audit>) {
        for index in 0..600 {
            if index % 2 == 0 {
                request(audit, Risk::ReadOnly, Ok(serde_json::json!({})));
            } else {
                let refused = Err(Error::new(ErrorCode::PolicyDenied, "no"));
                request(audit, Risk::Destructive, refused);
            }
        }
    }
    fn kept(directory: &Path) -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with("kept-")
            })
            .collect();
        files.sort();
        files
    }

    #[test]
    fn a_flood_of_requests_cannot_push_a_change_or_a_question_out() {
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let audit = small(&directory, kept::KEEP_BYTES, kept::KEEP_FOR);
        let changed = request(&audit, Risk::Mutating, Ok(serde_json::json!({})));
        let uncertain = request(
            &audit,
            Risk::Mutating,
            Err(Error::unavailable("lost").uncertain()),
        );
        let asked = unique_id();
        let mut scope = audit
            .begin_with_parent_provenance(
                "fixture.delete",
                Some(Risk::Destructive),
                &asked,
                "s",
                None,
                None,
            )
            .unwrap();
        scope.approval(ApprovalTrace {
            shown: vec!["window".into()],
            answer: "declined".into(),
        });
        scope
            .finish(&Err(Error::new(ErrorCode::PolicyDenied, "declined")))
            .unwrap();
        drop(scope);
        // Still running while the journal turns over several times.
        let running = unique_id();
        let mut unfinished = audit
            .begin_with_parent_provenance(
                "fixture.long",
                Some(Risk::Mutating),
                &running,
                "s",
                None,
                None,
            )
            .unwrap();
        flood(&audit);

        assert!(
            !["", ".1", ".2"].iter().any(|suffix| {
                std::fs::read_to_string(directory.join(format!("audit.jsonl{suffix}")))
                    .unwrap()
                    .contains(&changed)
            }),
            "the flood should have rotated the journal past the change"
        );
        let files = kept(&directory);
        assert_eq!(files.len(), 1);
        let rows = kept::read(&files[0]).unwrap();
        let (first, rest) = rows.split_at(4);
        assert_eq!(
            first
                .iter()
                .map(|row| (row.request_id.as_str(), row.phase.as_str()))
                .collect::<Vec<_>>(),
            [
                (changed.as_str(), "finish"),
                (uncertain.as_str(), "finish"),
                (asked.as_str(), "finish"),
                (running.as_str(), "start"),
            ]
        );
        // Of the flood, only a request cut in two by a rotation can be here.
        assert!(rest.len() < 10 && rest.iter().all(|row| row.phase == "start"));
        for row in &rows {
            assert_eq!(hash(row).unwrap(), row.hash);
        }
        let ids = |audit: &Arc<Audit>| {
            audit
                .changes(10)
                .unwrap()
                .into_iter()
                .map(|row| row.request_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&audit), [&*changed, &*uncertain, &*asked]);
        assert!(
            audit
                .tail(500)
                .unwrap()
                .iter()
                .all(|row| row.request_id != changed)
        );
        unfinished.finish(&Ok(serde_json::json!({}))).unwrap();
        drop(unfinished);
        drop(audit);
        // The owner still sees them after a restart.
        let audit = small(&directory, kept::KEEP_BYTES, kept::KEEP_FOR);
        assert_eq!(ids(&audit), [&*changed, &*uncertain, &*asked, &*running]);
    }

    #[test]
    fn repeating_an_interrupted_copy_keeps_each_record_once() {
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let audit = small(&directory, kept::KEEP_BYTES, kept::KEEP_FOR);
        for _ in 0..3 {
            request(&audit, Risk::Mutating, Ok(serde_json::json!({})));
        }
        drop(audit);
        let journal = directory.join("audit.jsonl");
        let mut store =
            kept::Kept::open(&directory, 65536, kept::KEEP_BYTES, kept::KEEP_FOR).unwrap();
        store.take_from(&journal).unwrap();
        store.take_from(&journal).unwrap();
        assert_eq!(store.newest().len(), 3);
        assert_eq!(kept(&directory).len(), 1);
        // Stopped in the middle of a line: the next copy starts on a new one.
        let path = kept(&directory).remove(0);
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() - 40]).unwrap();
        assert_eq!(store.newest().len(), 2);
        store.take_from(&journal).unwrap();
        assert_eq!(store.newest().len(), 3);
    }

    #[test]
    fn a_damaged_line_is_kept_as_it_is_and_stops_nothing() {
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let audit = small(&directory, kept::KEEP_BYTES, kept::KEEP_FOR);
        let changed = request(&audit, Risk::Mutating, Ok(serde_json::json!({})));
        // A disk fault or another program leaves bytes that are not text in a rotated file.
        let damaged = b"{\"sequence\":\xff\xfe\x00}\n";
        OpenOptions::new()
            .append(true)
            .open(directory.join("audit.jsonl"))
            .unwrap()
            .write_all(damaged)
            .unwrap();
        flood(&audit);
        let files = kept(&directory);
        let bytes = std::fs::read(&files[0]).unwrap();
        assert!(bytes.windows(damaged.len()).any(|part| part == damaged));
        assert!(
            kept::read(&files[0])
                .unwrap()
                .iter()
                .any(|row| row.request_id == changed)
        );
        assert!(audit.require_room(Risk::Mutating).is_ok());
        drop(audit);
        // Nor does one in a rotated file that a new broker reads.
        OpenOptions::new()
            .append(true)
            .open(directory.join("audit.jsonl.1"))
            .unwrap()
            .write_all(damaged)
            .unwrap();
        let audit = small(&directory, kept::KEEP_BYTES, kept::KEEP_FOR);
        assert!(
            audit
                .changes(10)
                .unwrap()
                .iter()
                .any(|row| row.request_id == changed)
        );
    }

    #[test]
    fn a_full_record_of_changes_stops_changes_until_the_owner_makes_room() {
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let audit = small(&directory, 1, kept::KEEP_FOR);
        assert!(audit.require_room(Risk::Destructive).is_ok());
        request(&audit, Risk::Mutating, Ok(serde_json::json!({})));
        flood(&audit);
        let refused = audit.require_room(Risk::MutatingReversible).unwrap_err();
        assert_eq!(refused.code, ErrorCode::ResourceExhausted);
        assert!(refused.outcome_known);
        assert!(audit.require_room(Risk::ReadOnly).is_ok());
        for path in kept(&directory) {
            std::fs::rename(&path, d.path().join(path.file_name().unwrap())).unwrap();
        }
        assert!(audit.require_room(Risk::MutatingReversible).is_ok());
    }

    #[test]
    fn kept_records_expire_only_after_their_time() {
        let d = tempfile::tempdir().unwrap();
        let directory = d.path().join("audit");
        let audit = small(&directory, kept::KEEP_BYTES, Duration::ZERO);
        request(&audit, Risk::Mutating, Ok(serde_json::json!({})));
        flood(&audit);
        assert!(kept(&directory).is_empty());
    }
}
