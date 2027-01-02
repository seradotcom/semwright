//! The single authorization and execution authority used by every frontend.
pub mod audit;
mod catalog;
mod declines;
mod desktop_hold;
mod effect_summary;
pub mod governed;
mod jobs;
mod project_graph;
pub mod project_policy;
pub use desktop_hold::{DesktopHold, waits_for_person};
pub use parts::{PART_OUTSIDE, PART_UNKNOWN, SAVE_NOT_TRIED, SAVE_TOO_HEAVY};
pub use project_graph::RebuildCatalogSnapshot;
mod native_reads;
mod operation_permits;
#[cfg(all(test, target_os = "linux"))]
mod owner_operation_process_tests;
mod parts;
mod permissions;
mod provider_mounts;
mod providers;
mod remembered_devices;
mod route_intents;
mod routes;
mod unattended;
use provider_mounts::BoundProvider;
mod workflows;
use async_trait::async_trait;
use providers::{Invocation, ProviderCatalog, ProviderLease};
use semwright_backend_api::{Backend, Context};
use semwright_plugin_host::Host;
use semwright_plugin_sdk::Manifest;
use semwright_policy::{
    AppAuthorization, AppOffer, AppRequest, Authorization, Decision, GrantRequest, GrantStore,
    MAX_APPROVAL_SUMMARY_CHARS, Policy, WINDOW_CAPTURE, app_access, argument_items,
    confirmation_summary, control_caution, displayed_summary_len, is_ui_action, is_window_view,
    reject_reserved_arguments,
};
pub use semwright_policy::{AppOffer as ApplicationOffer, ApprovedAccess, GrantOffer, GrantScope};
use semwright_recipes::{Executor, Recipe};
use semwright_registry::Registry;
use semwright_types::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock},
    time::{Duration, Instant},
};
use tokio::sync::{RwLock, broadcast};
use tokio_util::sync::CancellationToken;

/// The most first-run questions about new projects one session can raise.
pub const MAX_FIRST_RUN_QUESTIONS: usize = 3;

/// Where an approval question was actually put in front of someone. Each approver marks the
/// surface right before it shows the question, so the audit can tell a real prompt from a
/// decision that never reached a person.
#[derive(Clone, Debug, Default)]
pub struct ApprovalShown(Arc<StdMutex<Vec<&'static str>>>);
impl ApprovalShown {
    /// Record that the question is being shown on `surface` (`client`, `window`, `console`).
    pub fn mark(&self, surface: &'static str) {
        if let Ok(mut shown) = self.0.lock() {
            shown.push(surface);
        }
    }
    /// Surfaces marked so far, in order.
    pub fn surfaces(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|shown| shown.iter().map(|surface| (*surface).to_owned()).collect())
            .unwrap_or_default()
    }
    fn trace(&self, answer: &Result<ApprovalAnswer>) -> audit::ApprovalTrace {
        let shown = self.surfaces();
        let answer = match answer {
            Ok(ApprovalAnswer::Once) => "approved_once",
            Ok(ApprovalAnswer::Session(_)) => "approved_for_session",
            Ok(ApprovalAnswer::Task) => "approved_for_task",
            Ok(ApprovalAnswer::Remember) => "approved_and_remembered",
            Ok(ApprovalAnswer::Application(ApprovedAccess::Work)) => "approved_for_application",
            Ok(ApprovalAnswer::Application(ApprovedAccess::Look)) => "approved_look_only",
            Ok(ApprovalAnswer::Declined) => "declined",
            Err(_) if shown.is_empty() => "not_shown",
            Err(error) if error.code == ErrorCode::ConsentRequired => "expired",
            Err(error) if error.code == ErrorCode::Cancelled => "cancelled",
            Err(_) => "failed",
        };
        audit::ApprovalTrace {
            shown,
            answer: answer.into(),
        }
    }
}
/// Why a change is refused in an application the owner only lets the session look at.
const LOOK_ONLY: &str = "The owner lets this session only look at this application until it closes or the session ends; do not ask again";

/// The running application behind an operation; see [`Broker::app_scope`].
struct AppScope {
    process: String,
    needs: ApprovedAccess,
    caution: Option<&'static str>,
    typing_asks: bool,
}
/// A window capture hands its image to the agent unless the caller opts out; text recognition
/// never does.
fn discloses_image(request: &ExecuteRequest) -> bool {
    request.command == WINDOW_CAPTURE
        && request.args.get("include_image").and_then(Value::as_bool) != Some(false)
}
/// The file name of an executable without its folder or the `.exe` ending.
fn program_name(executable: &str) -> String {
    let file = executable
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(executable);
    match file.len().checked_sub(4).map(|end| (end, file.get(end..))) {
        Some((end, Some(ending))) if end > 0 && ending.eq_ignore_ascii_case(".exe") => &file[..end],
        _ => file,
    }
    .to_string()
}
/// What an operation acts on, as the broker found it. Nothing here comes from the client's
/// arguments, so an agent cannot make a question name another program. The strings still come
/// from other programs: show them quoted, cleaned and shortened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalSubject {
    /// Short name of the program: the application a driver was installed for, or the name of
    /// the executable that owns the window or control.
    pub program: Option<String>,
    /// Full path of that executable, only to show its icon.
    pub executable: Option<PathBuf>,
    /// Accessible name of the control a `ui.*` operation acts on.
    pub control: Option<String>,
}
#[derive(Clone)]
pub struct Approval {
    /// The broker session and request this question belongs to.
    pub session: String,
    pub request_id: String,
    pub command: String,
    pub summary: String,
    pub backend: String,
    pub risk: Risk,
    /// Present only when policy allows this approval to be extended to a session grant.
    pub grant_offer: Option<GrantOffer>,
    /// Why an operation that a session grant would otherwise cover is being asked about.
    pub escalation: Option<&'static str>,
    /// Present when a plugin asks to connect rather than an agent asking to run a command.
    /// Such a question goes only to the person at the desktop.
    pub pairing: Option<PairingPrompt>,
    /// Present when the owner may keep this answer for the task or remember it for the
    /// project. The rule shown is the rule that would be kept.
    pub remember: Option<project_policy::RememberOffer>,
    /// Present when one answer can cover working in this application for the session.
    pub application: Option<AppOffer>,
    /// The program and control the operation acts on. `None` when the broker cannot tell.
    pub subject: Option<ApprovalSubject>,
    /// Filled by the approver with the surfaces it showed the question on.
    pub shown: ApprovalShown,
}
/// Opens the question about a write that would replace a file the agent did not write.
pub const REPLACE_NOTICE: &str =
    "This replaces a file that already exists. Its current contents will be lost.";
/// Follows [`REPLACE_NOTICE`] when nothing can tell whether the file changes meanwhile.
pub const UNSEEN_NOTICE: &str = "Semwright may not read this folder, so changes saved there before you answer will be lost too.";
/// Builtin commands that can only stop something or give up authority. They run also when the
/// record of changes is full: refusing them would leave more going on, not less.
const STOPPING_COMMANDS: [&str; 8] = [
    "browser.page.stop",
    "permissions.revoke",
    "portal.restore.clear",
    "portal.stop",
    "providers.release_bound",
    "run.stop",
    "screen.stream.stop",
    "workflow.record.stop",
];
/// Lets one exact file copy replace its destination while it is held.
struct ApprovedHandoff<'a> {
    broker: &'a Broker,
    entry: (String, Value),
}
impl<'a> ApprovedHandoff<'a> {
    fn new(broker: &'a Broker, session: &str, args: Value) -> Result<Self> {
        let entry = (session.to_owned(), args);
        broker
            .approved_handoffs
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Approved handoff lock poisoned"))?
            .push(entry.clone());
        Ok(Self { broker, entry })
    }
}
impl Drop for ApprovedHandoff<'_> {
    fn drop(&mut self) {
        if let Ok(mut approved) = self.broker.approved_handoffs.lock()
            && let Some(index) = approved.iter().position(|entry| *entry == self.entry)
        {
            approved.remove(index);
        }
    }
}
/// The name under which plugin pairing questions are asked and audited. It is not a command
/// in any catalog, so no agent can invoke or answer it.
pub const PAIRING_COMMAND: &str = "provider.pairing";
/// At most this many pairing questions wait for the person at once; further requests are declined.
const MAX_PAIRING_QUESTIONS: usize = 2;
/// The trusted operator's answer to one approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalAnswer {
    Declined,
    /// This operation only.
    Once,
    /// This operation, plus a bounded session grant of the given scope. Ignored unless
    /// the request carried a grant offer.
    Session(GrantScope),
    /// This operation, plus the offered project rule for the rest of this session, unsaved.
    /// Counts as once unless the request carried a remember offer that allows it.
    Task,
    /// This operation, plus the offered rule saved in the project's policy. Only a Semwright
    /// surface the owner acts on may answer this. Counts as once unless the request carried
    /// a remember offer.
    Remember,
    /// Work in this application, or only look at it, until it closes or the session ends. With
    /// [`ApprovedAccess::Look`], an operation that changes something is refused, and so are later
    /// ones in that application. Counts as declined unless the request carried an application
    /// offer.
    Application(ApprovedAccess),
}
impl From<bool> for ApprovalAnswer {
    fn from(approved: bool) -> Self {
        if approved { Self::Once } else { Self::Declined }
    }
}
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(
        &self,
        approval: Approval,
        cancellation: CancellationToken,
    ) -> Result<ApprovalAnswer>;
}
/// Interpret one line typed on a trusted approval console. Anything other than an exact
/// response bound to this request's challenge declines.
pub fn parse_approval_answer(answer: &str, challenge: &str, offered: bool) -> ApprovalAnswer {
    let Some((word, code)) = answer.split_once(' ') else {
        return ApprovalAnswer::Declined;
    };
    if challenge.is_empty() || code != challenge {
        return ApprovalAnswer::Declined;
    }
    match word {
        "approve" => ApprovalAnswer::Once,
        "session-command" if offered => ApprovalAnswer::Session(GrantScope::Command),
        "session-provider" if offered => ApprovalAnswer::Session(GrantScope::Provider),
        _ => ApprovalAnswer::Declined,
    }
}
/// What a window permission lets Semwright do, in the words every approval surface uses.
/// "Whatever it shows" matters: an app can show other content in the same window (another
/// tab or document), and the permission follows the window, not the content.
pub fn window_permission_scope(offer: &GrantOffer) -> &'static str {
    if offer.discloses_image {
        "look at this same window again and send its image to the agent, whatever it shows next,"
    } else {
        "look at this same window again (capture it and read its text, whatever it shows next) while keeping the images inside Semwright,"
    }
}
/// What an app permission lets Semwright do, in the words every approval surface uses. It
/// follows one run of the app: closing or restarting the app ends it.
pub const APP_PERMISSION_SCOPE: &str =
    "press, toggle, expand, select and set values on the controls of this app until it closes";
/// Which controls still ask under an app permission.
pub const APP_PERMISSION_CAUTION: &str = "Typing text, other apps, web pages, controls without a name, and controls whose English or Spanish names suggest deleting, overwriting, sending, paying, running code or changing an account still ask.";
/// Operator instructions for one approval request, one entry per console line. Every
/// interpolated value is broker-owned or escaped here.
pub fn approval_instructions(challenge: &str, offer: Option<&GrantOffer>) -> Vec<String> {
    let mut lines = vec![format!("Type exactly: approve {challenge}")];
    if let Some(offer) = offer {
        let escape = |text: &str| {
            text.chars()
                .flat_map(char::escape_default)
                .collect::<String>()
        };
        let app = offer
            .app
            .as_deref()
            .map(|app| format!(" in application {}", escape(app)))
            .unwrap_or_default();
        if offer.window_capture {
            lines.push(format!(
                "To let Semwright {} in this session without asking, type instead:",
                window_permission_scope(offer)
            ));
            lines.push(format!("  session-command {challenge}"));
            lines.push(format!(
                "That permission ends after {} uses, {} minutes, {} minutes without use or the end of the session. Other windows and other actions still ask.",
                offer.max_operations,
                offer.ttl_seconds.div_ceil(60),
                offer.idle_seconds.div_ceil(60),
            ));
            return lines;
        }
        if offer.app_actions {
            lines.push(format!(
                "To let Semwright {APP_PERMISSION_SCOPE} in this session without asking, type instead:"
            ));
            lines.push(format!("  session-command {challenge}"));
            lines.push(format!(
                "That permission ends after {} uses, {} minutes, {} minutes without use, more than {} uses in a minute, repeated failures or the end of the session. {APP_PERMISSION_CAUTION}",
                offer.max_operations,
                offer.ttl_seconds.div_ceil(60),
                offer.idle_seconds.div_ceil(60),
                offer.max_operations_per_minute,
            ));
            return lines;
        }
        lines.push("To stop being asked for similar changes in this session, type instead:".into());
        lines.push(format!(
            "  session-command {challenge}   (this command only)"
        ));
        lines.push(format!(
            "  session-provider {challenge}  (any command of {}{app} at risk {:?} or lower)",
            escape(&offer.provider),
            offer.risk
        ));
        lines.push(format!(
            "A session permission ends after {} operations, {} minutes, more than {} operations in a minute, repeated failures, an uncertain outcome or the end of the session.",
            offer.max_operations,
            offer.ttl_seconds.div_ceil(60),
            offer.max_operations_per_minute
        ));
        lines.push(format!(
            "An operation that changes more than {} items at once still asks.",
            offer.max_items_per_operation
        ));
        lines.push(
            "Destructive, secret, code-execution and privilege-sensitive actions always ask."
                .into(),
        );
    }
    lines
}
/// A project denial explains itself; a global one keeps its own reason.
fn denied_by_rules(decision: &project_policy::ProjectDecision, reason: &str) -> Error {
    let message = match (&decision.global, &decision.project) {
        (Decision::Deny(_), _) | (_, None) => reason.to_string(),
        (_, Some(outcome)) => outcome.reason.clone(),
    };
    Error::new(ErrorCode::PolicyDenied, message)
}
/// Whether an operation that already passed its rules may still run under the rules as they are
/// now. `asked` says that the earlier rules already asked about it, for the same program. A
/// refusal is audited with the rule that caused it, not the earlier one.
fn still_allowed(
    audit: &mut audit::Scope,
    decision: &project_policy::ProjectDecision,
    asked: bool,
) -> Result<()> {
    let refusal = match &decision.combined {
        Decision::Deny(reason) => denied_by_rules(decision, reason),
        Decision::RequireConfirmation if !asked => Error::new(
            ErrorCode::ConsentRequired,
            "The program this is about, or its rule, changed while this waited; nothing ran. Ask again",
        ),
        _ => return Ok(()),
    };
    audit.decision("deny");
    if let Some(trace) = decision.trace() {
        audit.project(trace);
    }
    Err(refusal)
}
pub struct NoApprover;
#[async_trait]
impl Approver for NoApprover {
    async fn approve(&self, _: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        Err(Error::new(
            ErrorCode::ConsentRequired,
            "This action needs a person's approval, but this broker was started without an approval window or could not open one. The person can start it with --approval-dialog, or with --approval-console in a terminal",
        ))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub event: EventEnvelope,
    /// Internal delivery scope. Never serialized into the event payload.
    pub audience: Option<String>,
}
struct Events {
    sequence: u64,
    history: VecDeque<Event>,
}

// Client request IDs are fenced per session while the session lives, not in a durable
// journal. Only the newest window is kept, so one session cannot exhaust the fence for others
// and a long-lived session never reaches a hard capacity.
const MAX_RECORDED_REQUEST_IDS_PER_SESSION: usize = 4_096;

#[derive(Default)]
struct SessionRequestIds {
    order: VecDeque<[u8; 32]>,
    seen: BTreeSet<[u8; 32]>,
}

impl SessionRequestIds {
    fn record(&mut self, fingerprint: [u8; 32]) {
        if self.order.len() >= MAX_RECORDED_REQUEST_IDS_PER_SESSION
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(fingerprint);
        self.seen.insert(fingerprint);
    }
}

#[derive(Default)]
struct ActiveCallRegistry {
    calls: BTreeMap<String, BTreeMap<String, CancellationToken>>,
    request_ids: BTreeMap<String, SessionRequestIds>,
}

fn request_fingerprint(session: &str, request_id: &str) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update((session.len() as u64).to_le_bytes());
    digest.update(session.as_bytes());
    digest.update(request_id.as_bytes());
    digest.finalize().into()
}

struct ActiveCall {
    broker: Arc<Broker>,
    session: String,
    key: String,
}

impl Drop for ActiveCall {
    fn drop(&mut self) {
        if let Ok(mut active) = self.broker.active_calls.lock()
            && let Some(calls) = active.calls.get_mut(&self.session)
        {
            calls.remove(&self.key);
            if calls.is_empty() {
                active.calls.remove(&self.session);
            }
        }
    }
}

/// Answers whether the interactive input desktop is locked right now; `None` when the host
/// cannot tell.
pub type DesktopProbe = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// A held place in the execution gate, given up when dropped.
#[allow(dead_code)]
enum ExecutionPass<'a> {
    Alone(tokio::sync::RwLockWriteGuard<'a, ()>),
    Shared(tokio::sync::RwLockReadGuard<'a, ()>),
}

pub struct Broker {
    registry: StdRwLock<ProviderCatalog>,
    policy: Policy,
    references: StdMutex<RefStore>,
    active_calls: StdMutex<ActiveCallRegistry>,
    #[cfg(all(test, target_os = "linux"))]
    native_read_completion_pause: StdMutex<Option<Arc<native_reads::ReadCompletionPause>>>,
    #[cfg(all(test, target_os = "linux"))]
    native_bound_read_completion_pause: StdMutex<Option<Arc<native_reads::ReadCompletionPause>>>,
    audit: Arc<audit::Audit>,
    approver: Arc<dyn Approver>,
    grants: StdMutex<GrantStore>,
    /// How often the owner has just said no to each session.
    declines: StdMutex<declines::Declines>,
    plugins: Option<Arc<Host>>,
    execution_gate: RwLock<()>,
    pairing_questions: Arc<tokio::sync::Semaphore>,
    remembered_devices: StdMutex<Option<remembered_devices::RememberedDevices>>,
    features: RwLock<Option<(u64, Instant, Vec<Feature>)>>,
    runtime_stop: CancellationToken,
    provider_tasks: tokio_util::task::TaskTracker,
    job_tasks: tokio_util::task::TaskTracker,
    jobs: StdMutex<jobs::JobStore>,
    workflows: StdMutex<semwright_workflow::WorkflowManager>,
    project_graphs: StdMutex<Option<project_graph::ProjectGraphs>>,
    project_policies: StdRwLock<Option<Arc<project_policy::ProjectPolicies>>>,
    project_setup: StdRwLock<Option<Arc<dyn project_policy::ProjectSetup>>>,
    /// How many first-run questions each session has caused, so a client cannot keep asking
    /// the owner about new projects.
    first_run_questions: StdMutex<BTreeMap<String, usize>>,
    /// The part of an application's document each session was given.
    parts: StdMutex<parts::Parts>,
    governed_profiles: StdRwLock<Option<Arc<governed::GovernedController>>>,
    /// The exact file copies the owner approved by adopting a governed plan, by session.
    approved_handoffs: StdMutex<Vec<(String, Value)>>,
    unattended: StdMutex<unattended::Unattended>,
    /// Reports whether the interactive input desktop is locked; `None` where unknown.
    desktop_locked: StdRwLock<Option<DesktopProbe>>,
    desktop_hold: StdRwLock<Option<Arc<dyn DesktopHold>>>,
    events: StdMutex<Events>,
    broadcast: broadcast::Sender<Event>,
    environment: Value,
    fake: bool,
    started: Instant,
}
impl Broker {
    pub fn new(
        policy: Policy,
        backends: Vec<Arc<dyn Backend>>,
        audit: Arc<audit::Audit>,
        approver: Arc<dyn Approver>,
        plugins: Option<Arc<Host>>,
        environment: Value,
        fake: bool,
    ) -> Result<Arc<Self>> {
        let mut map = BTreeMap::new();
        for backend in backends {
            if map.insert(backend.name().to_owned(), backend).is_some() {
                return Err(Error::invalid("Duplicate backend identity"));
            }
        }
        if !fake && map.contains_key("fake") {
            return Err(Error::invalid(
                "Fake backend cannot be mixed into a real broker",
            ));
        }
        if fake
            && map
                .keys()
                .any(|name| name != "fake" && name != "filesystem" && name != "artifacts")
        {
            return Err(Error::invalid(
                "Fake mode cannot instantiate live desktop/application backends",
            ));
        }
        let (sender, _) = broadcast::channel(256);
        let runtime_stop = CancellationToken::new();
        let catalog = ProviderCatalog::bootstrap(Registry::builtin()?, map, &runtime_stop);
        let grants = StdMutex::new(GrantStore::new(policy.config().session_grants.clone()));
        let broker = Arc::new(Self {
            registry: StdRwLock::new(catalog),
            policy,
            grants,
            declines: StdMutex::default(),
            references: StdMutex::new(RefStore::new(Duration::from_secs(60), 65536)),
            active_calls: StdMutex::new(ActiveCallRegistry::default()),
            #[cfg(all(test, target_os = "linux"))]
            native_read_completion_pause: StdMutex::new(None),
            #[cfg(all(test, target_os = "linux"))]
            native_bound_read_completion_pause: StdMutex::new(None),
            audit,
            approver,
            plugins,
            execution_gate: RwLock::new(()),
            pairing_questions: Arc::new(tokio::sync::Semaphore::new(MAX_PAIRING_QUESTIONS)),
            remembered_devices: StdMutex::new(None),
            features: RwLock::new(None),
            runtime_stop,
            provider_tasks: tokio_util::task::TaskTracker::new(),
            job_tasks: tokio_util::task::TaskTracker::new(),
            jobs: StdMutex::new(jobs::JobStore::default()),
            workflows: StdMutex::new(semwright_workflow::WorkflowManager::default()),
            project_graphs: StdMutex::new(None),
            project_policies: StdRwLock::new(None),
            project_setup: StdRwLock::new(None),
            first_run_questions: StdMutex::new(BTreeMap::new()),
            parts: StdMutex::new(parts::Parts::default()),
            governed_profiles: StdRwLock::new(None),
            approved_handoffs: StdMutex::default(),
            unattended: StdMutex::new(unattended::Unattended::default()),
            desktop_locked: StdRwLock::new(None),
            desktop_hold: StdRwLock::new(None),
            events: StdMutex::new(Events {
                sequence: 0,
                history: VecDeque::new(),
            }),
            broadcast: sender,
            environment,
            fake,
            started: Instant::now(),
        });
        broker.start_builtin_provider_watchers()?;
        Ok(broker)
    }
    pub fn describe(&self, command: &str) -> Result<CommandDescriptor> {
        Ok(self
            .registry
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Command registry lock poisoned"))?
            .describe(command)?
            .clone())
    }
    /// Whether the session owns queued or running jobs. A poisoned lock reports live work so
    /// callers never revoke a session they could not inspect.
    pub fn session_has_live_jobs(&self, session: &str) -> bool {
        match self.jobs.lock() {
            Ok(jobs) => jobs.has_live(session),
            Err(_) => true,
        }
    }
    /// Whether an application, such as Blender with an open file, stays open for `session`.
    pub fn session_has_open_application(&self, session: &str) -> bool {
        match self.registry.read() {
            Ok(catalog) => catalog.providers.values().any(|lease| {
                lease
                    .host_driver
                    .as_ref()
                    .is_some_and(|driver| driver.has_open_application(session))
            }),
            Err(_) => true,
        }
    }
    /// `session` asked for nothing for a long time, although its client is still there. Rules the
    /// owner allowed for the task end, and so does the answer for one application; its open
    /// applications and its project stay.
    pub fn end_session_task(&self, session: &str) {
        if let Some(projects) = self.projects() {
            projects.end_task(session);
        }
        if let Ok(mut grants) = self.grants.lock() {
            grants.end_task(session);
        }
    }
    /// Trusted host initialization: keep project permission policies in `directory`, which
    /// must be outside every folder granted to applications.
    pub fn configure_project_policies(&self, directory: &std::path::Path) -> Result<()> {
        for grant in &self.policy.config().filesystem {
            let overlaps = |left: &std::path::Path, right: &std::path::Path| {
                left.starts_with(right) || right.starts_with(left)
            };
            let resolved = std::fs::canonicalize(&grant.path).ok();
            let resolved_directory = std::fs::canonicalize(directory).ok();
            if overlaps(directory, &grant.path)
                || matches!((&resolved, &resolved_directory), (Some(grant), Some(directory)) if overlaps(directory, grant))
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Project permission policies overlap an application filesystem grant",
                ));
            }
        }
        let mut projects = self
            .project_policies
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Project policy lock poisoned"))?;
        *projects = Some(Arc::new(project_policy::ProjectPolicies::new(directory)));
        Ok(())
    }
    /// Project permission policies, when the host configured them.
    pub fn projects(&self) -> Option<Arc<project_policy::ProjectPolicies>> {
        self.project_policies.read().ok()?.clone()
    }
    /// Decide one operation under the global policy and the project the session works in.
    /// It records nothing and changes nothing, so asking what would happen and executing
    /// take the same path.
    pub fn decide(
        &self,
        session: &str,
        descriptor: &CommandDescriptor,
        metadata: &semwright_registry::Metadata,
        args: &Value,
        application: Option<&str>,
        provider: Option<&str>,
    ) -> project_policy::ProjectDecision {
        self.decide_as(
            session,
            descriptor,
            metadata,
            args,
            application,
            None,
            provider,
        )
    }
    /// [`Broker::decide`] for an operation on a program without a driver. The global policy
    /// keeps `application`; the project policy looks the program up under `program`, the name
    /// [`Broker::project_application`] gave it.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_as(
        &self,
        session: &str,
        descriptor: &CommandDescriptor,
        metadata: &semwright_registry::Metadata,
        args: &Value,
        application: Option<&str>,
        program: Option<&str>,
        provider: Option<&str>,
    ) -> project_policy::ProjectDecision {
        let global = self.policy.check(descriptor, args, application);
        match self.projects() {
            Some(projects) => projects.decide(
                global,
                session,
                descriptor,
                metadata,
                args,
                program.or(application),
                provider.or(Some(metadata.provider.as_str())),
                &self.policy.config().filesystem,
            ),
            None => project_policy::ProjectDecision {
                combined: global.clone(),
                global,
                project: None,
                resolved: None,
                active: None,
                under_task: false,
                remember: None,
            },
        }
    }
    /// The name a project policy uses for the program behind a window or UI reference, when
    /// that program has no driver: its package or executable path, read by the platform
    /// backend from the running process. `None` when the session works in no project, the
    /// command belongs to a driver, or the backend cannot name the program; the operation
    /// then falls under the row for applications that are not listed. A read without a
    /// reference that names one application in its arguments is about that program too.
    pub async fn project_application(
        &self,
        session: &str,
        metadata: &semwright_registry::Metadata,
        request: &ExecuteRequest,
        reference: Option<&Reference>,
    ) -> Option<String> {
        if metadata.source != SourceKind::Builtin
            || metadata.untrusted_metadata
            || metadata.app.is_some()
        {
            return None;
        }
        let projects = self.projects()?;
        projects.active(session)?;
        let Some(reference) = reference else {
            return self
                .named_identity(request, self.application(request, None, metadata)?)
                .await
                .and_then(|identity| projects.program_app(&identity));
        };
        let backend = self.provider(&reference.backend)?;
        let generation = backend.generation;
        if let Some(app) = projects.named_target(&reference.backend, generation, &reference.target)
        {
            return Some(app);
        }
        let identity = tokio::time::timeout(
            Duration::from_secs(3),
            backend.app_identity(&reference.target),
        )
        .await
        .ok()?
        .ok()??;
        let app = projects.program_app(&identity)?;
        projects.name_target(&reference.backend, generation, &reference.target, &app);
        Some(app)
    }
    /// The backends that may run a UI read that names its application instead of a reference.
    fn ui_read_backends(&self, request: &ExecuteRequest) -> Vec<(String, Arc<ProviderLease>)> {
        if !matches!(request.command.as_str(), "ui.snapshot" | "ui.find") {
            return Vec::new();
        }
        let names = match &request.backend {
            Some(backend) => vec![backend.clone()],
            None if self.fake => vec!["fake".into()],
            None => self
                .describe("ui.snapshot")
                .map(|descriptor| descriptor.backends)
                .unwrap_or_default(),
        };
        names
            .into_iter()
            .filter_map(|name| self.provider(&name).map(|backend| (name, backend)))
            .collect()
    }
    /// The program an `app` argument of a UI read stands for on the backend that runs it. It is
    /// read every time: unlike a reference, a process id can pass to another program.
    async fn named_identity(
        &self,
        request: &ExecuteRequest,
        app: &str,
    ) -> Option<semwright_types::AppIdentity> {
        for (_, backend) in self.ui_read_backends(request) {
            if let Ok(Ok(Some(identity))) =
                tokio::time::timeout(Duration::from_secs(3), backend.app_named(app)).await
            {
                return Some(identity);
            }
        }
        None
    }
    /// Check a project's confirmed policy against the folder and the integrations present now,
    /// before a session starts working under it. A moved folder puts the policy on hold and
    /// an updated integration sends its rules to review; both only remove authority.
    fn revalidate_project(&self, projects: &project_policy::ProjectPolicies, project: &str) {
        let policy = match projects.store().load(project) {
            Ok(semwright_policy::Loaded::Confirmed(policy))
            | Ok(semwright_policy::Loaded::Pending {
                active: Some(policy),
                ..
            }) => policy,
            _ => return,
        };
        let root = std::fs::canonicalize(&policy.root)
            .ok()
            .filter(|path| path.is_dir())
            .and_then(|path| path.to_str().map(str::to_string))
            .unwrap_or_default();
        let conditions = semwright_policy::Conditions {
            root,
            executables: projects.running_programs(),
            provider_versions: self
                .providers()
                .into_iter()
                .map(|lease| (lease.identity.id.clone(), lease.identity.version.clone()))
                .collect(),
        };
        let was_held = policy.held.is_some();
        match projects.revalidate(project, &conditions) {
            Ok(stopped) => {
                let now_held = !was_held && conditions.root != policy.root;
                if now_held || !stopped.is_empty() {
                    self.event(
                        self.core_event("project_policy_revalidated")
                            .with_attribute("project", json!(project))
                            .with_attribute("on_hold", json!(now_held))
                            .with_attribute(
                                "stopped_rules",
                                json!(
                                    stopped
                                        .iter()
                                        .map(
                                            |rule| json!({"rule": rule.rule, "reason": rule.reason})
                                        )
                                        .collect::<Vec<_>>()
                                ),
                            ),
                    );
                }
            }
            Err(error) => self.event(
                self.core_event("project_policy_revalidation_failed")
                    .with_attribute("project", json!(project))
                    .with_attribute("error", json!(error.message)),
            ),
        }
    }
    /// A platform backend saw which program `application` is running as. When that is a
    /// different program than before, every project in use is checked again, so rules tied to
    /// the earlier program stop applying. Never call this with what a client claims.
    pub fn note_running_program(
        &self,
        application: &str,
        identity: Option<&semwright_types::AppIdentity>,
    ) {
        let Some(projects) = self.projects() else {
            return;
        };
        if projects.set_running_program(application, identity) {
            for project in projects.loaded() {
                self.revalidate_project(&projects, &project);
            }
        }
    }
    /// Trusted host initialization: the surface that asks the owner how a new project starts.
    pub fn configure_project_setup(&self, setup: Arc<dyn project_policy::ProjectSetup>) {
        if let Ok(mut current) = self.project_setup.write() {
            *current = Some(setup);
        }
    }
    /// Put `session` to work in a project. A client may ask for this: a project policy only
    /// relaxes operations the broker itself places inside the project folder, and a task limit
    /// only narrows. For a project without a policy the owner is asked once how to start;
    /// `name` and `root` are shown to the owner and used only if they start the project.
    pub async fn use_project(
        &self,
        session: &str,
        project: &str,
        name: Option<&str>,
        root: Option<&str>,
        task_limit: Option<semwright_policy::TaskLimit>,
        cancellation: CancellationToken,
    ) -> Result<project_policy::Bound> {
        use project_policy::{Bound, FirstRun, ProjectIntro};
        let projects = self
            .projects()
            .ok_or_else(|| Error::unavailable("Project permissions are not configured"))?;
        self.revalidate_project(&projects, project);
        let bound = projects.bind(session, project, task_limit.clone())?;
        let setup = self
            .project_setup
            .read()
            .ok()
            .and_then(|setup| setup.clone());
        let (Bound::NeedsSetup, Some(setup), Some(root)) = (&bound, setup, root) else {
            return Ok(bound);
        };
        // Only a project nobody wrote a policy for is introduced; a proposal that is already
        // waiting stays with the permissions screen.
        if !matches!(
            projects.store().load(project)?,
            semwright_policy::Loaded::Missing
        ) {
            return Ok(bound);
        }
        let resolved = std::fs::canonicalize(root)
            .ok()
            .filter(|path| path.is_dir())
            .ok_or_else(|| Error::invalid("The project folder does not exist"))?;
        let root = resolved
            .to_str()
            .ok_or_else(|| Error::invalid("The project folder name is not valid text"))?;
        // A client chooses project ids freely, so each session may raise only a few
        // questions; past that a new project waits until the owner sets it up.
        let asked = {
            let mut questions = self
                .first_run_questions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = questions.entry(session.to_string()).or_default();
            *count += 1;
            *count
        };
        if asked > MAX_FIRST_RUN_QUESTIONS {
            self.event(
                self.core_event("project_first_run_limited")
                    .with_attribute("project", json!(project)),
            );
            return Ok(bound);
        }
        let driver_apps = projects.driver_apps_inside(&resolved);
        let name = name.unwrap_or(project);
        let policy = semwright_policy::ProjectPolicy::start_working(
            project,
            name,
            root,
            driver_apps.clone(),
        )?;
        let choice = setup
            .first_run(
                ProjectIntro {
                    id: project.into(),
                    name: name.into(),
                    root: root.into(),
                    driver_apps,
                },
                cancellation,
            )
            .await?;
        self.event(
            self.core_event("project_first_run")
                .with_attribute("project", json!(project))
                .with_attribute(
                    "choice",
                    json!(match choice {
                        FirstRun::StartWorking => "start_working",
                        FirstRun::SetUp => "set_up",
                        FirstRun::Declined => "declined",
                    }),
                ),
        );
        match choice {
            FirstRun::StartWorking => {
                if !projects.start(&policy, true)? {
                    self.first_run_kept(project);
                }
                // The session works under the policy the project has, whichever answer saved
                // it. A proposal still waits for the owner, and binding reports it as such.
                projects.bind(session, project, task_limit)
            }
            FirstRun::SetUp => {
                if !projects.start(&policy, false)? {
                    self.first_run_kept(project);
                }
                Ok(Bound::NeedsSetup)
            }
            FirstRun::Declined => Ok(Bound::NeedsSetup),
        }
    }
    /// Save `policy` for the owner, who decided on a Semwright surface that showed `seen`, as
    /// [`project_policy::ProjectPolicies::confirm_seen`], then check it against the folder and
    /// the programs present now. What does not hold any more stops at once, so the surface can
    /// say so instead of reporting a rule or a policy as working again.
    pub fn confirm_project_policy(
        &self,
        seen: &semwright_policy::Loaded,
        policy: &semwright_policy::ProjectPolicy,
    ) -> Result<bool> {
        let projects = self
            .projects()
            .ok_or_else(|| Error::unavailable("Project permissions are not configured"))?;
        let saved = projects.confirm_seen(seen, policy)?;
        if saved {
            self.revalidate_project(&projects, &policy.id);
        }
        Ok(saved)
    }
    /// The owner answered a first-run question, but by then the project had a policy or a
    /// proposal, and that one was kept.
    fn first_run_kept(&self, project: &str) {
        self.event(
            self.core_event("project_first_run_kept_existing")
                .with_attribute("project", json!(project)),
        );
    }
    /// Remove a remembered rule of a project for good.
    pub fn revoke_project_rule(&self, project: &str, rule: &str) -> Result<()> {
        self.projects()
            .ok_or_else(|| Error::unavailable("Project permissions are not configured"))?
            .revoke_rule(project, rule)
            .map(|_| ())
    }
    /// Stop a remembered rule of a project without removing it.
    pub fn suspend_project_rule(&self, project: &str, rule: &str, reason: &str) -> Result<()> {
        self.projects()
            .ok_or_else(|| Error::unavailable("Project permissions are not configured"))?
            .suspend_rule(project, rule, reason)
    }
    /// The session is over: undo everything it holds and close the applications only it used.
    pub fn revoke_session(&self, session: &str) {
        self.release_session(session);
        // A session that is over cannot submit again, so its request IDs need no fence.
        self.active_calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .request_ids
            .remove(session);
        // What holds a session back outlives a stop: how often its owner was asked, or it could ask
        // again at once, its project with the limit it works under, and its part of a document.
        self.first_run_questions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(session);
        if let Ok(mut declines) = self.declines.lock() {
            declines.revoke_session(session);
        }
        if let Some(projects) = self.projects() {
            projects.revoke_session(session);
        }
        self.parts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .revoke_session(session);
        self.for_each_driver(|driver| driver.end_user_session(session));
    }
    /// The person stopped the work: cancel what the session runs and take back everything it was
    /// allowed, never what holds it back. Its client is still there, so its applications stay open
    /// with what is not saved in them. One that is still running a command gets a few seconds to
    /// finish, then it closes.
    pub fn stop_session(&self, session: &str) {
        self.release_session(session);
        self.for_each_driver(|driver| driver.stop_user_session(session));
    }
    /// The same limit for applications that are still working although their session is over.
    pub fn stop_ending_applications(&self) {
        self.for_each_driver(|driver| driver.stop_ending_applications());
    }
    fn for_each_driver(&self, act: impl Fn(&semwright_driver_host::DriverProvider)) {
        if let Ok(catalog) = self.registry.read() {
            for lease in catalog.providers.values() {
                lease.host_driver.iter().for_each(|driver| act(driver));
            }
        }
    }
    /// Cancel what the session runs and take back what it holds. This leaves its applications to
    /// the caller, who tells the drivers after this, when all its commands are cancelled.
    fn release_session(&self, session: &str) {
        let pending = self
            .active_calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .calls
            .remove(session)
            .unwrap_or_default();
        for cancellation in pending.into_values() {
            cancellation.cancel();
        }
        if let Ok(mut store) = self.references.lock() {
            store.revoke_session(session);
        }
        // This starts Closing; synchronous cleanup does not acknowledge drain.
        if let Ok(catalog) = self.registry.read() {
            for lease in catalog.providers.values() {
                lease.operation_gate.revoke_session(session);
            }
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.revoke_session(session);
        }
        if let Ok(mut grants) = self.grants.lock() {
            grants.revoke_session(session);
        }
        if let Ok(mut workflows) = self.workflows.lock() {
            workflows.revoke_session(session);
        }
        if let Ok(mut project_graphs) = self.project_graphs.lock()
            && let Some(project_graphs) = project_graphs.as_mut()
        {
            project_graphs.revoke_session(session);
        }
        if let Some(projects) = self.projects() {
            projects.end_task(session);
        }
        if let Some(governed) = self.governed() {
            governed.revoke_session(session);
        }
    }
    /// Put one question to the owner, unless they have just said no to this session several
    /// times in a row. Call it while holding the execution gate, so that requests waiting
    /// behind an open question see its answer.
    async fn ask_owner(
        &self,
        approval: Approval,
        cancellation: &CancellationToken,
        audit: &mut audit::Scope,
    ) -> Result<ApprovalAnswer> {
        let declines = || {
            self.declines
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Decline lock poisoned"))
        };
        let session = approval.session.clone();
        if let Err(error) = declines()?.may_ask(&session, Instant::now()) {
            audit.decision("deny");
            return Err(error);
        }
        let shown = approval.shown.clone();
        let answer = self.approver.approve(approval, cancellation.clone()).await;
        audit.approval(shown.trace(&answer));
        match answer {
            Ok(ApprovalAnswer::Declined) => {
                if let Some(rest) = declines()?.declined(&session, Instant::now()) {
                    self.event(
                        self.core_event("approval_questions_rest")
                            .with_attribute("seconds", json!(rest.as_secs())),
                    );
                }
            }
            Ok(_) => declines()?.approved(&session),
            // Nobody answered, so nobody said no.
            Err(_) => {}
        }
        answer
    }
    /// Remember approved plugins in `path`, so each is approved once rather than after every
    /// restart. Trusted host initialization; never reachable from a command.
    pub fn configure_remembered_devices(&self, path: &std::path::Path) -> Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| Error::invalid("Remembered device store needs a directory"))?;
        semwright_platform_services::private_data_directory(parent)?;
        *self
            .remembered_devices
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Remembered devices lock poisoned"))? =
            Some(remembered_devices::RememberedDevices::open(path));
        Ok(())
    }
    /// Trusted host initialization from owner configuration; never reachable from a command.
    /// Keep unattended run reports under `directory`, a private broker state directory.
    pub fn configure_unattended_reports(&self, directory: PathBuf) -> Result<()> {
        self.unattended
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Unattended run lock poisoned"))?
            .configure_reports(directory);
        Ok(())
    }
    /// Tell the broker how to learn whether the input desktop is locked. Without a probe an
    /// unattended run treats the desktop as available.
    pub fn configure_desktop_probe(&self, probe: DesktopProbe) -> Result<()> {
        *self
            .desktop_locked
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Desktop probe lock poisoned"))? =
            Some(probe);
        Ok(())
    }
    /// Hold desktop control back whenever `hold` says so. Trusted host initialization; never
    /// reachable from a command.
    pub fn configure_desktop_hold(&self, hold: Arc<dyn DesktopHold>) -> Result<()> {
        *self
            .desktop_hold
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Desktop hold lock poisoned"))? =
            Some(hold);
        Ok(())
    }
    /// The hold that applies to `request`, if it controls the desktop.
    fn desktop_hold(&self, request: &ExecuteRequest, risk: Risk) -> Option<Arc<dyn DesktopHold>> {
        if request.dry_run || !waits_for_person(&request.command, risk) {
            return None;
        }
        self.desktop_hold
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
    /// Take this operation's place in the execution gate: alone, or shared with other reads.
    async fn pass_execution_gate(
        &self,
        exclusive: bool,
        provider_stop: &CancellationToken,
        cancellation: &CancellationToken,
    ) -> Result<ExecutionPass<'_>> {
        let pass = async {
            if exclusive {
                ExecutionPass::Alone(self.execution_gate.write().await)
            } else {
                ExecutionPass::Shared(self.execution_gate.read().await)
            }
        };
        tokio::select! {
            biased;
            _ = provider_stop.cancelled() => Err(Error::unavailable(
                "Provider generation changed while queued",
            )),
            _ = cancellation.cancelled() => Err(Error::new(
                ErrorCode::Cancelled,
                "Cancelled while queued",
            )),
            pass = pass => Ok(pass),
        }
    }
    fn desktop_is_locked(&self) -> bool {
        self.desktop_locked
            .read()
            .ok()
            .and_then(|probe| probe.as_ref().and_then(|probe| probe()))
            .unwrap_or(false)
    }
    /// Session grants skip their idle limit exactly while an unattended run is active.
    fn sync_idle_hold(&self) {
        let active = self.runs().is_ok_and(|runs| runs.active());
        if let Ok(mut grants) = self.grants.lock() {
            grants.hold_idle(active, Instant::now());
        }
    }
    fn runs(&self) -> Result<std::sync::MutexGuard<'_, unattended::Unattended>> {
        self.unattended
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Unattended run lock poisoned"))
    }
    /// Start, inspect, stop or close the owner's unattended run.
    fn run_command(&self, command: &str, args: &Value) -> Result<Value> {
        let (now, wall) = (Instant::now(), std::time::SystemTime::now());
        let mut runs = self.runs()?;
        let output = match command {
            "run.start" => runs.start(unattended::RunLimits::from_args(args)?, now, wall)?,
            "run.status" => runs.status(now, wall),
            "run.report" => runs.report(now, wall),
            "run.stop" => runs.stop(now, wall)?,
            "run.close" => runs.close(now, wall)?,
            _ => return Err(Error::new(ErrorCode::NotFound, "Unknown run command")),
        };
        drop(runs);
        self.sync_idle_hold();
        if matches!(command, "run.start" | "run.stop" | "run.close") {
            self.event(
                self.core_event("unattended_run")
                    .with_attribute("action", json!(command))
                    .with_attribute("run", output["run"].clone())
                    .with_attribute("state", output["state"].clone()),
            );
        }
        Ok(output)
    }
    /// End the active unattended run, if there is one, because the person at the computer
    /// stopped all work. Changes then stay refused until the owner closes the run, and its
    /// report is kept.
    pub fn end_unattended_run(&self) -> Result<()> {
        if self.runs()?.active() {
            self.run_command("run.stop", &json!({}))?;
        }
        Ok(())
    }
    pub fn configure_governed(&self, profiles: Vec<governed::GovernedProfileConfig>) -> Result<()> {
        let service = Arc::new(governed::GovernedController::new(profiles)?);
        let filesystem = &self.policy.config().filesystem;
        if let Some(profile) = service.profiles().find(|profile| {
            !filesystem
                .iter()
                .any(|root| root.name == profile.root && root.read && root.write)
        }) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Governed profile {} root must be a readable and writable filesystem grant",
                    profile.name
                ),
            ));
        }
        service.check_folders(|root| {
            filesystem
                .iter()
                .find(|grant| grant.name == root)
                .map(|grant| grant.path.clone())
        })?;
        let mut state = self
            .governed_profiles
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Governed service lock poisoned"))?;
        if state.is_some() {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Governed profiles already configured",
            ));
        }
        *state = Some(service);
        Ok(())
    }
    fn governed(&self) -> Option<Arc<governed::GovernedController>> {
        self.governed_profiles
            .read()
            .ok()
            .and_then(|state| state.as_ref().cloned())
    }
    /// End the session grants issued for one provider, for example because it reported
    /// that it now operates on a different document.
    pub(crate) fn end_provider_grants(&self, provider: &str, reason: &str) {
        let ended = match self.grants.lock() {
            Ok(mut grants) => grants.revoke_provider(provider),
            Err(_) => return,
        };
        for grant in ended {
            self.event(
                self.core_event("approval_grant_ended")
                    .with_attribute("grant", json!(grant))
                    .with_attribute("reason", json!(reason)),
            );
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.broadcast.subscribe()
    }
    pub fn replay(&self, after: u64) -> Result<Vec<Event>> {
        self.replay_visible(None, after)
    }

    pub fn replay_for(&self, session: &str, after: u64) -> Result<Vec<Event>> {
        self.replay_visible(Some(session), after)
    }

    fn replay_visible(&self, session: Option<&str>, after: u64) -> Result<Vec<Event>> {
        let events = self
            .events
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Event history lock poisoned"))?;
        if after > events.sequence {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Event cursor belongs to a different broker generation",
            ));
        }
        if events
            .history
            .front()
            .is_some_and(|event| after > 0 && event.sequence > after.saturating_add(1))
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Event cursor expired; re-snapshot and subscribe from zero",
            ));
        }
        Ok(events
            .history
            .iter()
            .filter(|event| {
                event.sequence > after
                    && event
                        .audience
                        .as_deref()
                        .is_none_or(|audience| Some(audience) == session)
            })
            .cloned()
            .collect())
    }

    fn event(&self, event: EventEnvelope) {
        self.publish_event(event, None);
    }

    fn session_event(&self, session: &str, event: EventEnvelope) {
        self.publish_event(event, Some(session.to_owned()));
    }

    fn publish_event(&self, event: EventEnvelope, audience: Option<String>) {
        if event.validate().is_err() {
            return;
        }
        let Ok(value) = serde_json::to_value(&event) else {
            return;
        };
        if semwright_registry::bounds::value_budget(&value).is_err()
            || serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() > 65_536)
        {
            return;
        }
        if let Ok(mut events) = self.events.lock() {
            events.sequence = events.sequence.saturating_add(1);
            let event = Event {
                sequence: events.sequence,
                event,
                audience,
            };
            if events.history.len() == 256 {
                events.history.pop_front();
            }
            events.history.push_back(event.clone());
            let _ = self.broadcast.send(event);
        }
    }

    fn core_event(&self, kind: &str) -> EventEnvelope {
        EventEnvelope::new(kind, "semwright-core", event_time())
    }
    pub async fn probe(&self) -> Vec<Feature> {
        let revision = self.catalog_revision().unwrap_or(u64::MAX);
        if let Some((cached_revision, when, features)) = &*self.features.read().await
            && *cached_revision == revision
            && when.elapsed() < Duration::from_secs(5)
        {
            return features.clone();
        }
        let mut jobs = tokio::task::JoinSet::new();
        for provider in self.providers() {
            jobs.spawn(async move {
                let name = provider.name().to_owned();
                if !provider.active() {
                    return vec![Feature {
                        backend: name,
                        capability: "provider".into(),
                        status: CapabilityStatus::Unavailable,
                        reason: "Provider generation is inactive".into(),
                        remediation:
                            "Reconnect or refresh the provider through owner configuration".into(),
                    }];
                }
                let mut features = tokio::time::timeout(Duration::from_secs(3), provider.probe())
                    .await
                    .unwrap_or_else(|_| {
                        vec![Feature {
                            backend: name.clone(),
                            capability: "probe".into(),
                            status: CapabilityStatus::Unavailable,
                            reason: "Provider probe exceeded three seconds".into(),
                            remediation: "Run the provider health check".into(),
                        }]
                    });
                features.truncate(2048);
                for feature in &mut features {
                    feature.backend = name.clone();
                    if feature.capability.len() > 128 || !provider.active() {
                        feature.status = CapabilityStatus::Unavailable;
                    }
                    if provider.identity.kind != SourceKind::Builtin {
                        // Application-supplied error/health text is not a diagnostic log or instruction channel.
                        feature.reason =
                            "Owner-configured external provider operation probe".into();
                        feature.remediation =
                            "Inspect the provider connection; availability is not authorization"
                                .into();
                    }
                }
                features
            });
        }
        let mut features = vec![];
        while let Some(result) = jobs.join_next().await {
            if let Ok(mut rows) = result {
                features.append(&mut rows);
            }
        }
        features.sort_by(|a, b| (&a.backend, &a.capability).cmp(&(&b.backend, &b.capability)));
        if self.catalog_revision().ok() == Some(revision) {
            *self.features.write().await = Some((revision, Instant::now(), features.clone()));
        }
        features
    }
    async fn choose(
        &self,
        descriptor: &CommandDescriptor,
        request: &ExecuteRequest,
        reference: Option<&Reference>,
        dynamic_provider: Option<&Arc<ProviderLease>>,
    ) -> Result<String> {
        if let Some(provider) = dynamic_provider {
            if request
                .backend
                .as_ref()
                .is_some_and(|route| route != &provider.identity.id)
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Provider capabilities cannot select another execution route",
                ));
            }
            if !provider.active() || !provider.supports(&descriptor.name) {
                return Err(provider.inactive_error());
            }
            let features = self.probe().await;
            let key = provider
                .operation_feature(&descriptor.name)
                .ok_or_else(|| {
                    Error::unavailable("Provider operation has no availability contract")
                })?;
            if !provider.active()
                || !features.iter().any(|feature| {
                    feature.backend == provider.identity.id
                        && feature.capability == key
                        && feature.usable()
                })
            {
                return Err(Error::unavailable(
                    "Provider operation is not currently available",
                ));
            }
            return Ok(provider.identity.id.clone());
        }
        if descriptor.backends == ["core"] && request.command != "ui.find" {
            if request
                .backend
                .as_deref()
                .is_some_and(|name| name != "core")
            {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "This command is implemented by the core",
                ));
            }
            return Ok("core".into());
        }
        if descriptor.backends == ["plugin"] {
            if request
                .backend
                .as_deref()
                .is_some_and(|name| name != "plugin")
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Plugin commands cannot select a native backend",
                ));
            }
            if self.plugins.is_none() {
                return Err(Error::unavailable("Plugin host is absent"));
            }
            return Ok("plugin".into());
        }
        let is_input =
            request.command.starts_with("input.") || request.command.starts_with("pointer.");
        if let Some(reference) = reference
            && !is_input
        {
            if request
                .backend
                .as_ref()
                .is_some_and(|name| name != &reference.backend)
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Reference is bound to its origin backend; migration is forbidden",
                ));
            }
            let backend = self.provider(&reference.backend).ok_or_else(|| {
                Error::new(ErrorCode::StaleReference, "Origin backend disappeared")
            })?;
            if !backend.supports(&request.command) {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "The reference's backend does not implement this command",
                ));
            }
            return Ok(reference.backend.clone());
        }
        let actual_command = if request.command == "ui.find" {
            "ui.snapshot"
        } else {
            &request.command
        };
        let candidates = if request.command == "ui.find" {
            self.describe("ui.snapshot")?.backends
        } else {
            descriptor.backends.clone()
        };
        if self.fake
            && self
                .provider("fake")
                .is_some_and(|b| b.supports(actual_command))
        {
            if request
                .backend
                .as_deref()
                .is_some_and(|name| name != "fake")
            {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Fake mode only dispatches to the fixture",
                ));
            }
            return Ok("fake".into());
        }
        let features = self.probe().await;
        for name in candidates {
            if request
                .backend
                .as_ref()
                .is_some_and(|preferred| preferred != &name)
            {
                continue;
            }
            if self
                .provider(&name)
                .is_some_and(|backend| backend.supports(actual_command))
                && self
                    .provider(&name)
                    .and_then(|backend| backend.operation_feature(actual_command))
                    .is_some_and(|key| {
                        features.iter().any(|feature| {
                            feature.backend == name && feature.capability == key && feature.usable()
                        })
                    })
            {
                return Ok(name);
            }
        }
        Err(Error::unavailable(
            "No permitted live backend is available for this command; inspect doctor and capability status",
        ))
    }
    fn resolve_reference_field(
        &self,
        session: &str,
        args: &Value,
        field: &str,
    ) -> Result<Option<Reference>> {
        args.get(field)
            .map(|value| {
                let id = value
                    .as_str()
                    .ok_or_else(|| Error::invalid(format!("{field} must be a reference string")))?;
                let reference = self
                    .references
                    .lock()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?
                    .get(id, session)?;
                native_reads::validate_reference(self, session, &reference)?;
                Ok(reference)
            })
            .transpose()
    }
    fn resolve_reference(&self, session: &str, args: &Value) -> Result<Option<Reference>> {
        self.resolve_reference_field(session, args, "ref")
    }
    /// The program and control a question is about, read from the backend while the question is
    /// prepared. A failure only leaves the question without that name.
    async fn approval_subject(
        &self,
        metadata: &semwright_registry::Metadata,
        request: &ExecuteRequest,
        reference: Option<&Reference>,
    ) -> Option<ApprovalSubject> {
        if metadata.source != SourceKind::Builtin || metadata.untrusted_metadata {
            // A driver works in the application its manifest names; what an imported tool says
            // about itself is not something the broker found.
            let program = (metadata.source == SourceKind::Driver)
                .then(|| metadata.app.clone())
                .flatten()?;
            return Some(ApprovalSubject {
                program: Some(program),
                ..ApprovalSubject::default()
            });
        }
        let limit = Duration::from_secs(3);
        let mut control = None;
        let identity = match reference {
            Some(reference) => {
                let backend = self.provider(&reference.backend)?;
                if request.command.starts_with("ui.") && reference.target.kind == "ui" {
                    control =
                        tokio::time::timeout(limit, backend.ui_action_target(&reference.target))
                            .await
                            .ok()
                            .and_then(|target| target.ok().flatten())
                            .map(|target| target.name)
                            .filter(|name| !name.trim().is_empty());
                }
                tokio::time::timeout(limit, backend.app_identity(&reference.target))
                    .await
                    .ok()
                    .and_then(|identity| identity.ok().flatten())
            }
            None => match self.application(request, None, metadata) {
                Some(app) => self.named_identity(request, app).await,
                None => None,
            },
        };
        let subject = ApprovalSubject {
            program: identity
                .as_ref()
                .map(|identity| program_name(&identity.executable)),
            executable: identity.map(|identity| identity.executable.into()),
            control,
        };
        (subject != ApprovalSubject::default()).then_some(subject)
    }
    /// The running application an operation works in and what it needs there, when one answer
    /// for that application may cover it.
    async fn app_scope(
        &self,
        metadata: &semwright_registry::Metadata,
        request: &ExecuteRequest,
        reference: Option<&Reference>,
        control: Option<&(String, semwright_backend_api::UiActionTarget)>,
    ) -> Option<AppScope> {
        if metadata.source != SourceKind::Builtin || metadata.untrusted_metadata {
            return None;
        }
        let needs = app_access(&request.command, discloses_image(request))?;
        let limit = Duration::from_secs(3);
        let (backend, run) = match reference {
            Some(reference) => {
                // Web content, or a control its backend cannot describe.
                if reference.target.kind == "ui" && control.is_none() {
                    return None;
                }
                let backend = self.provider(&reference.backend)?;
                let run = tokio::time::timeout(limit, backend.app_run(&reference.target.app))
                    .await
                    .ok()?
                    .ok()??;
                (reference.backend.clone(), run)
            }
            None => {
                let app = self.application(request, None, metadata)?;
                let mut found = None;
                for (name, backend) in self.ui_read_backends(request) {
                    if let Ok(Ok(Some(run))) =
                        tokio::time::timeout(limit, backend.app_run(app)).await
                    {
                        found = Some((name, run));
                        break;
                    }
                }
                found?
            }
        };
        if run.shared
            || run.process.is_empty()
            || control.is_some_and(|(_, target)| target.process != run.process)
        {
            return None;
        }
        let caution = match needs {
            ApprovedAccess::Look => None,
            ApprovedAccess::Work
                if run.runs_input
                    && matches!(
                        request.command.as_str(),
                        "ui.set_text" | "ui.set_value" | "ui.invoke"
                    ) =>
            {
                Some("what is typed or opened in this program can run")
            }
            ApprovedAccess::Work => control
                .map_or(Some("the control is unknown"), |(_, target)| {
                    control_caution(&target.name)
                }),
        };
        Some(AppScope {
            process: format!("{backend}:proc:{}", run.process),
            needs,
            caution,
            typing_asks: run.runs_input,
        })
    }
    /// The app run and control name behind a UI reference, from the backend that issued it.
    /// A reference that has ended is an error: no answer could make the operation run. Any
    /// other failure leaves the operation without a pinned target, so it is asked about on its
    /// own instead of running under a permission.
    async fn ui_action_target(
        &self,
        reference: &Reference,
    ) -> Result<Option<(String, semwright_backend_api::UiActionTarget)>> {
        let Some(backend) = self.provider(&reference.backend) else {
            return Ok(None);
        };
        let target = match tokio::time::timeout(
            Duration::from_secs(3),
            backend.ui_action_target(&reference.target),
        )
        .await
        {
            Ok(Ok(Some(target))) => target,
            Ok(Err(error)) if error.code == ErrorCode::StaleReference => return Err(error),
            _ => return Ok(None),
        };
        let valid = |value: &str, max: usize| {
            !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
        };
        // Web pages share their browser's process, so a permission pinned to that process would
        // cover every page in every tab. Until a permission can be pinned to one origin, web
        // content asks once per operation.
        Ok(
            (!target.web_content && valid(&target.process, 128) && target.name.len() <= 4096)
                .then(|| (reference.backend.clone(), target)),
        )
    }
    /// The file `request` would replace if it ran now. A backend that cannot answer in time
    /// fails the request, because running it unasked could lose a file.
    async fn existing_file(
        &self,
        provider: &ProviderLease,
        context: &Context,
        request: &ExecuteRequest,
    ) -> Result<Option<semwright_backend_api::ExistingFile>> {
        tokio::time::timeout(
            Duration::from_secs(10),
            provider.existing_file(context, &request.command, &request.args),
        )
        .await
        .map_err(|_| {
            Error::new(
                ErrorCode::Timeout,
                "Checking whether the file already exists timed out; nothing was written",
            )
        })?
    }
    /// Whether the owner already approved this exact copy over an existing file, by adopting the
    /// plan it belongs to.
    fn handoff_is_approved(&self, session: &str, request: &ExecuteRequest) -> bool {
        request.command == governed::HANDOFF
            && self.approved_handoffs.lock().is_ok_and(|approved| {
                approved
                    .iter()
                    .any(|(owner, args)| owner == session && *args == request.args)
            })
    }
    fn application<'a>(
        &self,
        request: &'a ExecuteRequest,
        reference: Option<&'a Reference>,
        metadata: &'a semwright_registry::Metadata,
    ) -> Option<&'a str> {
        if metadata.untrusted_metadata {
            return metadata.app.as_deref();
        }
        metadata
            .app
            .as_deref()
            .or_else(|| reference.map(|r| r.target.app.as_str()))
            .or_else(|| request.args.get("app").and_then(Value::as_str))
            .or_else(|| {
                request
                    .args
                    .pointer("/selector/app")
                    .and_then(Value::as_str)
            })
    }
    fn materialize(&self, session: &str, backend: &str, value: &mut Value) -> Result<()> {
        self.materialize_with_native_read(session, backend, value, None)
    }
    fn materialize_with_native_read(
        &self,
        session: &str,
        backend: &str,
        value: &mut Value,
        native_read: Option<&NativeReadReference>,
    ) -> Result<()> {
        if self
            .provider(backend)
            .is_some_and(|lease| lease.native_read_scope_required)
            && native_read.is_none()
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Native resource access denied",
            ));
        }
        fn walk(
            session: &str,
            backend: &str,
            value: &mut Value,
            store: &mut RefStore,
            native_read: Option<&NativeReadReference>,
            seen: &mut BTreeMap<String, String>,
            depth: usize,
        ) -> Result<()> {
            if depth > 64 {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Backend result nesting exceeds budget",
                ));
            }
            match value {
                Value::Object(map) if map.contains_key("$ref") => {
                    if map.len() != 1 {
                        return Err(Error::new(
                            ErrorCode::BackendFailed,
                            "Malformed internal reference marker",
                        ));
                    }
                    let target: NativeTarget = serde_json::from_value(map["$ref"].clone())?;
                    let key = serde_json::to_string(&target)?;
                    let id = if let Some(id) = seen.get(&key) {
                        id.clone()
                    } else {
                        let id = store.insert_with_native_read(
                            session,
                            backend,
                            target,
                            native_read.cloned(),
                        )?;
                        seen.insert(key, id.clone());
                        id
                    };
                    *value = Value::String(id);
                }
                Value::Object(map) => {
                    for child in map.values_mut() {
                        walk(session, backend, child, store, native_read, seen, depth + 1)?;
                    }
                }
                Value::Array(values) => {
                    if values.len() > 10000 {
                        return Err(Error::new(
                            ErrorCode::ResourceExhausted,
                            "Backend result array too large",
                        ));
                    }
                    for child in values {
                        walk(session, backend, child, store, native_read, seen, depth + 1)?;
                    }
                }
                _ => (),
            }
            Ok(())
        }
        let mut store = self
            .references
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Reference store lock poisoned"))?;
        walk(
            session,
            backend,
            value,
            &mut store,
            native_read,
            &mut BTreeMap::new(),
            0,
        )
    }
    fn filter_apps(&self, value: &mut Value) -> Result<()> {
        let apps = &self.policy.config().apps;
        if apps.is_empty() {
            return Ok(());
        }
        for key in ["nodes", "windows", "apps"] {
            if let Some(values) = value.get_mut(key).and_then(Value::as_array_mut) {
                values.retain(|row| {
                    row.get("app")
                        .and_then(Value::as_str)
                        .is_some_and(|app| apps.contains(app))
                });
            }
        }
        if let Some(node) = value.get("node").and_then(Value::as_object)
            && let Some(app) = node.get("app").and_then(Value::as_str)
            && !apps.contains(app)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Observed semantic target is outside the configured application scope",
            ));
        }
        Ok(())
    }
    fn track_active_call(
        self: &Arc<Self>,
        session: &str,
        request_id: Option<&str>,
        parent: &CancellationToken,
    ) -> Result<(ActiveCall, CancellationToken)> {
        let cancellation = parent.child_token();
        let key = unique_id();
        let fingerprint = request_id.map(|id| request_fingerprint(session, id));
        let mut active = self.active_calls.lock().map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Active execution registry is unavailable",
            )
        })?;
        if fingerprint.as_ref().is_some_and(|id| {
            active
                .request_ids
                .get(session)
                .is_some_and(|fence| fence.seen.contains(id))
        }) {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Request ID was already submitted in this broker session; inspect the original result before any new effect",
            )
            .uncertain());
        }
        if self.runtime_stop.is_cancelled() {
            return Err(Error::unavailable("Broker is shutting down"));
        }
        if let Some(calls) = active.calls.get(session) {
            if calls.len() >= 256 {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Session already has too many in-flight Core operations",
                ));
            }
            if calls.contains_key(&key) {
                return Err(Error::new(
                    ErrorCode::Internal,
                    "Duplicate active execution identity",
                ));
            }
        }
        if let Some(fingerprint) = fingerprint {
            active
                .request_ids
                .entry(session.to_owned())
                .or_default()
                .record(fingerprint);
        }
        active
            .calls
            .entry(session.to_owned())
            .or_default()
            .insert(key.clone(), cancellation.clone());
        Ok((
            ActiveCall {
                broker: self.clone(),
                session: session.to_owned(),
                key,
            },
            cancellation,
        ))
    }

    pub fn execute(
        self: Arc<Self>,
        session: String,
        id: String,
        request: ExecuteRequest,
        cancellation: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Envelope> + Send>> {
        // Reserve before the future is first polled so dropped or concurrent
        // submissions cannot be replayed with the same session and ID.
        let tracked = self.track_active_call(&session, Some(&id), &cancellation);
        Box::pin(async move {
            let (_active_call, session_cancellation) = match tracked {
                Ok(tracked) => tracked,
                Err(error) => {
                    return Envelope::finish(
                        id,
                        request.command,
                        "core".into(),
                        Duration::ZERO,
                        request.dry_run,
                        Err(error),
                    );
                }
            };
            self.execute_inner(session, id, request, session_cancellation, None)
                .await
        })
    }
    /// Broker-originated calls (recipe, workflow and governed steps, nested observations) carry
    /// a fresh ID that no client chose or sees before it runs, so they do not consume the
    /// client request-ID fence. Jobs keep the fence: their ID is returned to the client.
    pub(crate) fn execute_internal(
        self: Arc<Self>,
        session: String,
        id: String,
        request: ExecuteRequest,
        cancellation: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Envelope> + Send>> {
        let tracked = self.track_active_call(&session, None, &cancellation);
        Box::pin(async move {
            let (_active_call, session_cancellation) = match tracked {
                Ok(tracked) => tracked,
                Err(error) => {
                    return Envelope::finish(
                        id,
                        request.command,
                        "core".into(),
                        Duration::ZERO,
                        request.dry_run,
                        Err(error),
                    );
                }
            };
            self.execute_inner(session, id, request, session_cancellation, None)
                .await
        })
    }
    async fn execute_inner(
        self: Arc<Self>,
        session: String,
        id: String,
        request: ExecuteRequest,
        cancellation: CancellationToken,
        bound: Option<BoundProvider>,
    ) -> Envelope {
        let started = Instant::now();
        // Bound effects cannot be replayed as unbound commands or alongside
        // their wrappers. Reject partial recordings instead of omitting an effect.
        let bound_execution = bound.is_some() || request.command == "providers.execute_bound";
        let record_workflow = !bound_execution
            && !matches!(
                request.command.as_str(),
                "providers.mount.observe" | "providers.release_bound"
            );
        if bound_execution && let Ok(mut workflows) = self.workflows.lock() {
            workflows.invalidate(
                &session,
                "Provider mount bindings are ephemeral; workflow recording cannot capture bound execution",
            );
        }
        let descriptor = self.invocation(&request.command);
        let trace_context = descriptor.as_ref().ok().map(|invocation| {
            (
                invocation.capability.descriptor.clone(),
                invocation.capability.metadata.clone(),
            )
        });
        let safe_name = descriptor
            .as_ref()
            .map(|d| d.capability.descriptor.name.clone())
            .unwrap_or_else(|_| "unregistered".into());
        let provenance = descriptor
            .as_ref()
            .ok()
            .map(|invocation| invocation.capability.provenance());
        // A dry run changes nothing, whatever its command could do.
        let risk = descriptor.as_ref().ok().map(|invocation| {
            if request.dry_run {
                Risk::ReadOnly
            } else {
                invocation.capability.descriptor.risk
            }
        });
        let only_stops = descriptor.as_ref().is_ok_and(|invocation| {
            invocation.capability.metadata.source == SourceKind::Builtin
                && STOPPING_COMMANDS.contains(&safe_name.as_str())
        });
        let mut audit = match self.audit.begin_with_parent_provenance(
            &safe_name,
            risk,
            &id,
            &session,
            provenance,
            bound
                .as_ref()
                .and_then(|value| value.parent_request_id.as_deref()),
        ) {
            Ok(scope) => scope,
            Err(error) => {
                return Envelope::finish(
                    id,
                    safe_name,
                    "core".into(),
                    started.elapsed(),
                    request.dry_run,
                    Err(error),
                );
            }
        };
        self.event(
            self.core_event("command_start")
                .with_attribute("command", json!(safe_name))
                .with_attribute("request_id", json!(id)),
        );
        let mut selected = "unselected".to_owned();
        let room = match risk {
            Some(risk) if !only_stops => self.audit.require_room(risk),
            _ => Ok(()),
        };
        let result = match room {
            Ok(()) => {
                self.perform(
                    &session,
                    &id,
                    &request,
                    descriptor,
                    cancellation,
                    bound,
                    &mut selected,
                    &mut audit,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Some(grant) = audit.grant_id()
            && let Ok(mut grants) = self.grants.lock()
            && let Some(reason) = grants.record_outcome(
                &grant,
                result.is_ok(),
                result
                    .as_ref()
                    .err()
                    .is_none_or(|error| error.outcome_known),
            )
        {
            drop(grants);
            self.event(
                self.core_event("approval_grant_ended")
                    .with_attribute("grant", json!(grant))
                    .with_attribute("reason", json!(reason)),
            );
        }
        // Only the broker issues deferrals; one that arrives from a provider is dropped.
        let result = result.map_err(|mut error| {
            if let Some(deferral) = error.deferred.as_deref()
                && !self.runs().is_ok_and(|runs| runs.owns(deferral))
            {
                error.deferred = None;
            }
            error
        });
        if !request.dry_run
            && !unattended::is_run_command(&request.command)
            && trace_context
                .as_ref()
                .is_some_and(|(descriptor, _)| descriptor.risk != Risk::ReadOnly)
            && let Ok(mut runs) = self.runs()
        {
            runs.record(
                &request.command,
                result.as_ref().map(|_| ()),
                std::time::SystemTime::now(),
            );
            drop(runs);
            self.sync_idle_hold();
        }
        let result = match audit.finish_dispatch(&request, &result) {
            Ok(()) => result,
            Err(_) => Err(Error::new(
                ErrorCode::Internal,
                "Audit completion could not be persisted; action outcome may already have occurred",
            )
            .uncertain()),
        };
        // Recording may start while the bound operation awaits its provider.
        // Invalidate that recording too; canonical audit has already completed.
        if bound_execution && let Ok(mut workflows) = self.workflows.lock() {
            workflows.invalidate(
                &session,
                "Provider mount bindings are ephemeral; workflow recording cannot capture bound execution",
            );
        }
        if let Some((trace_descriptor, trace_metadata)) =
            trace_context.as_ref().filter(|_| record_workflow)
        {
            self.record_workflow_execution(
                &session,
                &request,
                trace_descriptor,
                trace_metadata,
                &selected,
                started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                &result,
            );
        }
        self.event(
            self.core_event("command_finish")
                .with_attribute("command", json!(safe_name))
                .with_attribute("request_id", json!(id))
                .with_attribute("backend", json!(selected))
                .with_attribute("ok", json!(result.is_ok()))
                .with_attribute("error_code", json!(result.as_ref().err().map(|e| e.code))),
        );
        let mut envelope = Envelope::finish(
            id,
            request.command,
            selected,
            started.elapsed(),
            request.dry_run,
            result,
        );
        envelope.execution.policy_decision = audit.policy_decision().into();
        envelope.execution.provenance = audit.provenance();
        if let Some((_, metadata)) = &trace_context
            && envelope.execution.backend != "unselected"
            && metadata.source != SourceKind::Recipe
        {
            let level = routes::route_level(
                &envelope.command,
                &envelope.execution.backend,
                metadata.source,
            );
            envelope.execution.route_level = Some(level.rank());
            // Fidelity qualifies a success; a declined or failed request carries only its route.
            if envelope.ok {
                envelope.execution.fidelity = Some(routes::executed_fidelity(
                    &envelope.command,
                    &envelope.execution.backend,
                    metadata.source,
                    level,
                    envelope.data.as_ref(),
                ));
            }
        }
        envelope
    }
    async fn perform(
        self: &Arc<Self>,
        session: &str,
        request_id: &str,
        request: &ExecuteRequest,
        invocation: Result<Invocation>,
        cancellation: CancellationToken,
        bound: Option<BoundProvider>,
        selected: &mut String,
        audit: &mut audit::Scope,
    ) -> Result<Value> {
        let Invocation {
            capability,
            dynamic_provider,
        } = invocation?;
        let descriptor = &capability.descriptor;
        if let Err(error) = reject_reserved_arguments(&request.args) {
            audit.decision("deny");
            return Err(error);
        }
        capability.validate_input(&request.args)?;
        if let Err(error) =
            provider_mounts::require_command_mount_profile(&descriptor.name, bound.as_ref())
        {
            audit.decision("deny");
            return Err(error);
        }
        if let Some(bound) = &bound {
            self.check_bound_provider(session, bound, dynamic_provider.as_ref())?;
        }
        let native_ref_capable = capability.metadata.source == SourceKind::Builtin
            || dynamic_provider
                .as_ref()
                .is_some_and(|provider| provider.emits_native_refs());
        if cancellation.is_cancelled() {
            return Err(Error::new(
                ErrorCode::Cancelled,
                "Cancelled before authorization",
            ));
        }
        // Before anything is decided or asked: a request that arrives while the person needs
        // the desktop waits instead of failing.
        let hold = self.desktop_hold(request, descriptor.risk);
        if let Some(hold) = &hold {
            hold.wait_until_clear(&cancellation).await?;
        }
        let reference = if native_ref_capable {
            self.resolve_reference(session, &request.args)?
        } else {
            None
        };
        if request.command == "providers.execute_bound" {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            let output = self
                .execute_provider_bound(session, request_id, request, cancellation, audit)
                .await?;
            capability
                .validate_output(&output)
                .map_err(Error::uncertain)?;
            return Ok(output);
        }
        let program = self
            .project_application(session, &capability.metadata, request, reference.as_ref())
            .await;
        let rule_provider = dynamic_provider
            .as_ref()
            .map(|provider| provider.identity.id.clone());
        let decide = |reference: Option<&Reference>, program: Option<&str>| {
            self.decide_as(
                session,
                descriptor,
                &capability.metadata,
                &request.args,
                self.application(request, reference, &capability.metadata),
                program,
                rule_provider.as_deref(),
            )
        };
        let decision = decide(reference.as_ref(), program.as_deref());
        if let Some(trace) = decision.trace() {
            audit.project(trace);
        }
        let needs_confirmation = match &decision.combined {
            Decision::Allow => false,
            Decision::RequireConfirmation => true,
            Decision::Deny(reason) => {
                audit.decision("deny");
                return Err(denied_by_rules(&decision, reason));
            }
        };
        // The project policy removed a question the global policy would have asked.
        let relaxed_by_project =
            !needs_confirmation && decision.global == Decision::RequireConfirmation;
        // An effect the owner told this project to ask about, or a policy on hold, is not
        // covered by a session permission given for the command or the provider.
        let project_question = needs_confirmation
            && decision.project.as_ref().is_some_and(|outcome| {
                matches!(
                    outcome.source,
                    semwright_policy::Source::Effect(_) | semwright_policy::Source::Held
                )
            });
        // Stopping an unattended run only removes what the run allowed, so it never waits for
        // a person, even under `confirm_mutations`.
        let rules_asked = needs_confirmation;
        let needs_confirmation = needs_confirmation && request.command != "run.stop";
        audit.decision(if needs_confirmation {
            "require_confirmation"
        } else if relaxed_by_project && decision.under_task {
            "allow_under_task_permission"
        } else if relaxed_by_project {
            "allow_under_project_policy"
        } else {
            "allow"
        });
        if relaxed_by_project
            && !decision.under_task
            && let (Some(projects), Some(trace)) = (self.projects(), decision.trace())
            && let Some(rule) = &trace.rule
        {
            projects.record_use(&trace.project, rule, event_time() / 1000);
        }
        // An unattended run bounds every change by its budget and deadline, and sets aside
        // changes to the interactive desktop while it is locked. It never lets anything run
        // that would not run without it.
        if !request.dry_run {
            let wall = std::time::SystemTime::now();
            let admission =
                self.runs()?
                    .admit(&request.command, descriptor.risk, Instant::now(), wall);
            self.sync_idle_hold();
            match admission {
                unattended::Admission::Refused(error) => {
                    audit.decision("deny");
                    return Err(error);
                }
                unattended::Admission::Counted
                    if unattended::needs_interactive_desktop(&request.command)
                        && self.desktop_is_locked() =>
                {
                    let summary = confirmation_summary(&request.command, &request.args);
                    if let unattended::Question::Deferred(error) = self.runs()?.question(
                        session,
                        request_id,
                        &request.command,
                        descriptor.risk,
                        "desktop_locked",
                        &summary,
                        wall,
                    ) {
                        audit.decision("deferred");
                        return Err(error);
                    }
                }
                _ => {}
            }
        }
        if self
            .governed()
            .is_some_and(|governed| governed.denies(&request.command))
        {
            audit.decision("deny");
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "This upstream tool runs code in a live application session; use governed.propose, which runs it on a shadow copy",
            ));
        }
        // Governed commands only orchestrate nested broker calls, each with its own policy,
        // approval and audit pass, so no gate is held across them.
        if request.command.starts_with("governed.") {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            if request.dry_run {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Governed commands have no dry-run contract; propose is already side-effect free for the real file",
                ));
            }
            let governed = self.governed().ok_or_else(|| {
                Error::unavailable("No governed profile is configured by the owner")
            })?;
            let executor = self.session_executor(session);
            let output = match request.command.as_str() {
                "governed.propose" => {
                    governed.check_folders_exist(&request.args, |root| {
                        self.policy
                            .config()
                            .filesystem
                            .iter()
                            .find(|grant| grant.name == root)
                            .map(|grant| grant.path.clone())
                    })?;
                    governed
                        .propose(&executor, session, &request.args, cancellation)
                        .await?
                }
                "governed.select" => {
                    governed
                        .select(&executor, session, &request.args, cancellation)
                        .await?
                }
                "governed.apply" => {
                    governed
                        .apply(&executor, session, &request.args, cancellation)
                        .await?
                }
                "governed.adopt" => {
                    // The copies it makes are of files, so a part is asked about here. The tool
                    // that proposes and the command that applies are asked about on their own.
                    let part_question = self
                        .part_question(
                            &Context {
                                session: session.into(),
                                request_id: request_id.into(),
                                cancellation: cancellation.child_token(),
                            },
                            descriptor,
                            &request.args,
                            &capability.metadata,
                            None,
                            None,
                        )
                        .await?;
                    if part_question.is_some() {
                        audit.decision("require_confirmation");
                    }
                    if needs_confirmation || part_question.is_some() {
                        let opening = part_question
                            .as_ref()
                            .map_or(0, |question| displayed_summary_len(question) + 1);
                        let summary = governed.adoption_summary(
                            session,
                            &request.args,
                            MAX_APPROVAL_SUMMARY_CHARS.saturating_sub(opening),
                        )?;
                        let summary = match &part_question {
                            Some(question) => format!("{question} {summary}"),
                            None => summary,
                        };
                        if let unattended::Question::Deferred(error) = self.runs()?.question(
                            session,
                            request_id,
                            &request.command,
                            descriptor.risk,
                            "approval_required",
                            &summary,
                            std::time::SystemTime::now(),
                        ) {
                            audit.decision("deferred");
                            return Err(error);
                        }
                        // Same rule as every prompt: broker I/O waits while the operator decides.
                        let prompt_gate = tokio::select! {biased; _ = cancellation.cancelled()=>return Err(Error::new(ErrorCode::Cancelled,"Cancelled while queued")), guard=self.execution_gate.write()=>guard};
                        let approved = self
                            .ask_owner(
                                Approval {
                                    session: session.to_owned(),
                                    request_id: request_id.to_owned(),
                                    command: request.command.clone(),
                                    summary,
                                    backend: selected.clone(),
                                    risk: descriptor.risk,
                                    // Adoption replaces the user's file: always asked, never granted
                                    // for the rest of the session.
                                    grant_offer: None,
                                    escalation: None,
                                    pairing: None,
                                    remember: None,
                                    application: None,
                                    subject: None,
                                    shown: ApprovalShown::default(),
                                },
                                &cancellation,
                                audit,
                            )
                            .await;
                        drop(prompt_gate);
                        // Adoption replaces the user's file, so only the operator may approve it.
                        if approved? == ApprovalAnswer::Declined {
                            return Err(Error::new(
                                ErrorCode::PolicyDenied,
                                "Operator declined or approval expired",
                            ));
                        }
                        audit.decision("allow_after_confirmation");
                        still_allowed(
                            audit,
                            &decide(reference.as_ref(), program.as_deref()),
                            true,
                        )?;
                    }
                    // The person just agreed to replace this file with these contents, so the
                    // copy that does it is not asked about again.
                    let handoff = governed.adoption_handoff(session, &request.args)?;
                    let approved = ApprovedHandoff::new(self, session, handoff)?;
                    let adopted = governed
                        .adopt(&executor, session, &request.args, cancellation)
                        .await;
                    drop(approved);
                    adopted?
                }
                "governed.discard" => governed.discard(session, &request.args)?,
                _ => {
                    return Err(Error::new(
                        ErrorCode::Unsupported,
                        "Unknown governed command",
                    ));
                }
            };
            capability.validate_output(&output).map_err(|error| {
                // These two already wrote the real file.
                if matches!(
                    request.command.as_str(),
                    "governed.apply" | "governed.adopt"
                ) {
                    error.uncertain()
                } else {
                    error
                }
            })?;
            return Ok(output);
        }
        // Job control must remain outside the execution gate: cancelling/observing a long
        // mutation cannot wait behind the mutation it controls. The nested target is executed
        // through Broker::execute again and therefore receives its own full policy/audit pass.
        if request.command.starts_with("jobs.") {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            if request.dry_run && !descriptor.dry_run {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "This job-control command has no dry-run contract",
                ));
            }
            let output = match request.command.as_str() {
                "jobs.start" => {
                    let nested: ExecuteRequest =
                        serde_json::from_value(request.args["request"].clone())?;
                    json!({"job":self.start_job(session, nested)?})
                }
                "jobs.list" => json!({"jobs":self.list_jobs(session)?}),
                "jobs.get" => {
                    json!({"job":self.get_job(session, arg_str(&request.args, "job_id")?)?})
                }
                "jobs.cancel" => {
                    json!({"job":self.cancel_job(session, arg_str(&request.args, "job_id")?)?})
                }
                _ => {
                    return Err(Error::new(
                        ErrorCode::Unsupported,
                        "Unknown job-control command",
                    ));
                }
            };
            capability.validate_output(&output)?;
            return Ok(output);
        }
        // A session takes its part before its first command, and that only narrows what the session
        // itself may do. It must not wait behind another session's work or open question.
        if request.command == "permissions.part.use" && !request.dry_run {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            let output = self.permissions_part_use(session, &request.args)?;
            capability.validate_output(&output)?;
            return Ok(output);
        }
        // Nested recipes re-enter this method for each step; never hold a gate across that recursion.
        if request.command == "recipe.run" {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            let recipe: Recipe = serde_json::from_value(request.args["recipe"].clone())?;
            let bridge = self.session_executor(session.to_owned());
            let output = recipe
                .run(
                    &bridge,
                    request
                        .args
                        .get("inputs")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    request.dry_run,
                    cancellation,
                )
                .await?;
            capability.validate_output(&output)?;
            return Ok(output);
        }
        if request.command == "workflow.replay" {
            *selected = "core".into();
            audit.backend(selected);
            audit.executed_provider("semwright-core", None);
            let output = self
                .workflow_replay(
                    session,
                    arg_str(&request.args, "candidate_id")?,
                    request
                        .args
                        .get("inputs")
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                    request.dry_run,
                    cancellation,
                )
                .await?;
            capability.validate_output(&output)?;
            return Ok(output);
        }
        if capability.metadata.source == SourceKind::Recipe {
            *selected = capability.metadata.provider.clone();
            audit.backend(selected);
            audit.executed_provider(&capability.metadata.provider, None);
            let output = self
                .execute_promoted_workflow(
                    session,
                    &request.command,
                    request.args.clone(),
                    request.dry_run,
                    cancellation,
                )
                .await?;
            capability.validate_output(&output)?;
            return Ok(output);
        }
        *selected = self
            .choose(
                descriptor,
                request,
                reference.as_ref(),
                dynamic_provider.as_ref(),
            )
            .await?;
        audit.backend(selected);
        let selected_provider = dynamic_provider.or_else(|| self.provider(selected));
        if let Some(bound) = &bound {
            self.check_bound_provider(session, bound, selected_provider.as_ref())?;
        }
        let provider_stop = if let Some(provider) = &selected_provider {
            if !provider.active() {
                return Err(Error::unavailable(
                    "Provider generation changed before queuing",
                ));
            }
            audit.executed_provider(&provider.identity.id, Some(provider.generation));
            if bound.is_some() {
                provider.binding_epoch.clone()
            } else {
                provider.epoch.clone()
            }
        } else {
            audit.executed_provider(&capability.metadata.provider, None);
            self.runtime_stop.clone()
        };
        // All broker I/O is blocked during an operator prompt. The model cannot inspect or type approval.
        let exclusive = descriptor.risk.mutates()
            || descriptor.risk == Risk::SecretAccess
            || needs_confirmation;
        let mut execution_guards = Some(
            self.pass_execution_gate(exclusive, &provider_stop, &cancellation)
                .await?,
        );
        if let Some(bound) = &bound {
            self.check_bound_provider(session, bound, selected_provider.as_ref())?;
        }
        // Creating a file and losing one are different decisions, and only the disk tells them
        // apart. Looked up while the gate keeps every other operation of this broker out.
        let existing = match &selected_provider {
            Some(provider) if descriptor.risk.mutates() => {
                let context = Context {
                    session: session.into(),
                    request_id: request_id.into(),
                    cancellation: cancellation.child_token(),
                };
                self.existing_file(provider, &context, request).await?
            }
            _ => None,
        };
        let replaces = existing.as_ref().is_some_and(|file| !file.own);
        let needs_confirmation =
            needs_confirmation || (replaces && !self.handoff_is_approved(session, request));
        let asked_risk = if replaces {
            Risk::Destructive
        } else {
            descriptor.risk
        };
        if needs_confirmation {
            audit.decision("require_confirmation");
        }
        if request.dry_run {
            if !descriptor.dry_run {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "This command has no dry-run contract",
                ));
            }
            return Ok(
                json!({"dry_run":true,"command":descriptor.name,"backend":selected,"requires_confirmation":needs_confirmation,"capabilities":descriptor.requires,"side_effects":false,"target_live_validation":"not executed"}),
            );
        }
        // A session that was given a part of a document asks before it changes anything else in
        // it, whatever else would let the change through.
        let part_question = self
            .part_question(
                &Context {
                    session: session.into(),
                    request_id: request_id.into(),
                    cancellation: cancellation.child_token(),
                },
                descriptor,
                &request.args,
                &capability.metadata,
                reference.as_ref(),
                selected_provider.as_deref(),
            )
            .await?;
        if part_question.is_some() {
            audit.decision("require_confirmation");
        }
        let needs_confirmation = needs_confirmation || part_question.is_some();
        if request.command == "plugin.install" {
            let manifest: Manifest = serde_json::from_value(request.args["manifest"].clone())?;
            self.plugins
                .as_ref()
                .ok_or_else(|| Error::unavailable("Plugin host not configured"))?
                .validate_install(&manifest)?;
        }
        // What let this operation through, checked again if it then waits for the person.
        let mut covered_by = None;
        let mut acts_on = None;
        if needs_confirmation {
            // Grant identity comes only from broker-resolved values: the session, the provider
            // lease selected above and the application the policy check just authorized.
            // Only typed operations of a sandboxed driver are eligible. Builtin commands
            // include raw input, generic UI automation, browser, filesystem and compound
            // recipe/workflow execution, whose effect depends on free-form arguments or on
            // whatever holds focus. Imported MCP tools and plugins are not eligible either.
            // The exceptions are looking at a window the broker resolved itself (capture or
            // text recognition), pinned to that window reference and its generation, which
            // listing windows does not change; and typed accessibility actions on one control,
            // pinned to the run of the app that control belongs to, as its backend reports it.
            // A control whose name sounds risky is asked about even under that permission.
            let window_capture_target = is_window_view(&request.command)
                .then_some(reference.as_ref())
                .flatten()
                .filter(|reference| reference.target.kind == "win")
                .map(|reference| {
                    format!(
                        "{}:{}#{}",
                        reference.backend, reference.target.identity, reference.target.revision
                    )
                });
            let ui_action = match reference.as_ref() {
                Some(reference)
                    if request.command.starts_with("ui.") && reference.target.kind == "ui" =>
                {
                    match self.ui_action_target(reference).await {
                        Ok(target) => target,
                        // Nobody is asked about a control that is no longer there.
                        Err(error) => {
                            audit.decision("deny");
                            return Err(error);
                        }
                    }
                }
                _ => None,
            };
            let ui_action_target = ui_action
                .as_ref()
                .filter(|_| is_ui_action(&request.command))
                .map(|(backend, target)| format!("{backend}:proc:{}", target.process));
            acts_on = ui_action.as_ref().map(|(_, target)| target.clone());
            let pinned_target = window_capture_target
                .as_deref()
                .or(ui_action_target.as_deref());
            let grant_eligible = !project_question
                && part_question.is_none()
                && (capability.metadata.source == SourceKind::Driver || pinned_target.is_some());
            let grant_request = grant_eligible.then(|| GrantRequest {
                session,
                provider: selected_provider
                    .as_ref()
                    .map_or(capability.metadata.provider.as_str(), |provider| {
                        provider.identity.id.as_str()
                    }),
                generation: selected_provider
                    .as_ref()
                    .map(|provider| provider.generation),
                app: self.application(request, reference.as_ref(), &capability.metadata),
                command: descriptor.name.as_str(),
                risk: descriptor.risk,
                items: argument_items(&request.args),
                target: pinned_target,
                // A window capture hands its image to the agent unless the caller opts out;
                // text recognition never does.
                discloses: discloses_image(request),
                caution: ui_action
                    .as_ref()
                    .and_then(|(_, target)| control_caution(&target.name)),
            });
            let grant_lock = || {
                self.grants
                    .lock()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Grant lock poisoned"))
            };
            // One answer for the application comes before the narrower permissions. It never
            // reaches an effect the project asks about, whatever row the question came from, nor a
            // change outside the part of the document that this session was given.
            let plain = !project_question
                && part_question.is_none()
                && decision
                    .resolved
                    .as_ref()
                    .is_none_or(|resolved| resolved.effects.is_empty());
            let app_scope = if plain && grant_lock()?.offers_apps() {
                self.app_scope(
                    &capability.metadata,
                    request,
                    reference.as_ref(),
                    ui_action.as_ref(),
                )
                .await
            } else {
                None
            };
            let app_request = app_scope.as_ref().map(|scope| AppRequest {
                session,
                process: &scope.process,
                needs: scope.needs,
                caution: scope.caution,
            });
            let app_authorization = match &app_request {
                Some(app_request) => grant_lock()?.authorize_app(app_request, Instant::now()),
                None => AppAuthorization::NotCovered,
            };
            let authorization = match app_authorization {
                AppAuthorization::Covered(permission) => Authorization::Covered(permission),
                AppAuthorization::LookOnly => {
                    audit.decision("deny");
                    return Err(Error::new(ErrorCode::PolicyDenied, LOOK_ONLY));
                }
                AppAuthorization::Escalated {
                    permission,
                    reason,
                    ended,
                } => Authorization::Escalated {
                    grant: permission,
                    reason,
                    ended,
                },
                AppAuthorization::NotCovered => match &grant_request {
                    Some(grant_request) => grant_lock()?.authorize(grant_request, Instant::now()),
                    None => Authorization::NotCovered,
                },
            };
            if let Authorization::Covered(grant) = &authorization {
                audit.grant(grant);
                audit.decision("allow_under_grant");
                covered_by = Some(grant.clone());
            } else {
                // On the card the person answers with the mouse, so the pointer would end on the
                // button and the host would refuse the click. Nobody is asked for nothing.
                if hold.is_some() && request.command == "pointer.click" {
                    audit.decision("deny");
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        if selected == "windows" {
                            "Answering a question about this click would move the pointer, so it was not asked; use pointer.click_at, which carries its position"
                        } else {
                            "Answering a question about this click would move the pointer, so it was not asked; use ui.invoke on the control, or an application driver"
                        },
                    ));
                }
                let escalation = match &authorization {
                    Authorization::Escalated {
                        grant,
                        reason,
                        ended,
                    } => {
                        if *ended {
                            self.event(
                                self.core_event("approval_grant_ended")
                                    .with_attribute("grant", json!(grant))
                                    .with_attribute("reason", json!(reason)),
                            );
                        }
                        Some(*reason)
                    }
                    _ => None,
                };
                let summary = if request.command == "plugin.install" {
                    let m = &request.args["manifest"];
                    json!({"plugin":m["name"],"sha256":m["sha256"],"executable":m["executable"],"mounts":m["mounts"],"network":m["network"]}).to_string()
                } else if request.command == "run.start" {
                    format!(
                        "{} {}",
                        unattended::START_NOTICE,
                        confirmation_summary(&request.command, &request.args)
                    )
                } else {
                    let changes = if request.command == effect_summary::EFFECT_APPLY {
                        // The owner reads the changes by datablock, not the operation list.
                        effect_summary::apply_summary(&request.args).unwrap_or_else(|| {
                            confirmation_summary(&request.command, &request.args)
                        })
                    } else {
                        effect_summary::plan_summary(&request.command, &request.args)
                            .unwrap_or_else(|| {
                                confirmation_summary(&request.command, &request.args)
                            })
                    };
                    match existing.as_ref().filter(|file| !file.own) {
                        // Replacing a file the session did not make is said first, whatever the
                        // changes are.
                        Some(file) => {
                            let unseen = if file.unseen {
                                format!(" {UNSEEN_NOTICE}")
                            } else {
                                String::new()
                            };
                            format!("{REPLACE_NOTICE}{unseen} {changes}")
                        }
                        None => changes,
                    }
                };
                let summary = match &part_question {
                    Some(question) => format!("{question} {summary}"),
                    None => summary,
                };
                // Last, so that it takes only the room that the changes leave.
                let summary = if request.command == effect_summary::EFFECT_APPLY {
                    let found = self
                        .governed()
                        .and_then(|governed| governed.planned_consequences(session, &request.args));
                    effect_summary::with_consequences(
                        &summary,
                        found.as_ref(),
                        MAX_APPROVAL_SUMMARY_CHARS,
                    )
                } else {
                    summary
                };
                if displayed_summary_len(&summary) > MAX_APPROVAL_SUMMARY_CHARS {
                    audit.decision("deny");
                    return Err(Error::new(
                        ErrorCode::PolicyDenied,
                        "Request is too large for the operator to review in full; approval was not requested",
                    ));
                }
                // Nobody is at the computer during an unattended run: set the question aside
                // for the owner instead of opening a window that would only expire.
                if !request.dry_run
                    && let unattended::Question::Deferred(error) = self.runs()?.question(
                        session,
                        request_id,
                        &request.command,
                        asked_risk,
                        "approval_required",
                        &summary,
                        std::time::SystemTime::now(),
                    )
                {
                    audit.decision("deferred");
                    return Err(error);
                }
                let grant_offer = match &grant_request {
                    Some(grant_request) => grant_lock()?.offer(grant_request),
                    None => None,
                };
                let offered = grant_offer.is_some();
                // A control that asks on its own is not the moment to ask for the application.
                let app_offer = app_scope
                    .as_ref()
                    .filter(|scope| scope.caution.is_none())
                    .map(|scope| AppOffer {
                        needs: scope.needs,
                        typing_asks: scope.typing_asks,
                    });
                let subject = self
                    .approval_subject(&capability.metadata, request, reference.as_ref())
                    .await;
                // A rule kept now would not answer the next replacement, nor the next question about
                // the part, which is about what that change reaches, so none is offered.
                let remember = if replaces || part_question.is_some() {
                    None
                } else {
                    decision.remember.clone()
                };
                let answer = self
                    .ask_owner(
                        Approval {
                            session: session.to_owned(),
                            request_id: request_id.to_owned(),
                            command: request.command.clone(),
                            summary,
                            backend: selected.clone(),
                            risk: asked_risk,
                            grant_offer,
                            escalation,
                            pairing: None,
                            remember: remember.clone(),
                            application: app_offer.clone(),
                            subject,
                            shown: ApprovalShown::default(),
                        },
                        &cancellation,
                        audit,
                    )
                    .await?;
                if answer != ApprovalAnswer::Declined {
                    // Before anything lasting is kept from the answer.
                    still_allowed(
                        audit,
                        &decide(reference.as_ref(), program.as_deref()),
                        rules_asked,
                    )?;
                }
                match answer {
                    ApprovalAnswer::Task | ApprovalAnswer::Remember => {
                        // The rule kept is the one the broker offered, never one that came
                        // back with the answer. Failing to keep it leaves this approval once.
                        if let (Some(offer), Some(projects)) = (&remember, self.projects()) {
                            let saved = answer == ApprovalAnswer::Remember;
                            let kept = if saved {
                                projects.remember(&offer.project, offer.rule.clone())
                            } else if offer.task_available {
                                projects.allow_for_task(session, offer.rule.clone())
                            } else {
                                Err(Error::invalid("A task permission was not offered"))
                            };
                            let kind = match (&kept, saved) {
                                (Ok(()), true) => "project_rule_remembered",
                                (Ok(()), false) => "project_task_permission_issued",
                                (Err(_), _) => "project_rule_not_kept",
                            };
                            if kept.is_ok() {
                                audit.project_rule(&offer.rule.id);
                            }
                            self.event(
                                self.core_event(kind)
                                    .with_attribute("project", json!(offer.project))
                                    .with_attribute("rule", json!(offer.rule.id))
                                    .with_attribute("covers", json!(offer.rule.describe())),
                            );
                        }
                    }
                    ApprovalAnswer::Declined => {
                        return Err(Error::new(
                            ErrorCode::PolicyDenied,
                            "Operator declined or approval expired",
                        ));
                    }
                    ApprovalAnswer::Once => {}
                    ApprovalAnswer::Application(access) => {
                        let (Some(_), Some(app_request)) = (&app_offer, &app_request) else {
                            return Err(Error::new(
                                ErrorCode::PolicyDenied,
                                "Operator declined or approval expired",
                            ));
                        };
                        if let Some(permission) =
                            grant_lock()?.issue_app(app_request, access, Instant::now())
                        {
                            audit.grant(&permission);
                            self.event(
                                self.core_event("approval_grant_issued")
                                    .with_attribute("grant", json!(permission))
                                    .with_attribute(
                                        "scope",
                                        json!(match access {
                                            ApprovedAccess::Look => "application_look",
                                            ApprovedAccess::Work => "application_work",
                                        }),
                                    )
                                    .with_attribute("risk", json!(descriptor.risk)),
                            );
                        }
                        if access < app_request.needs {
                            return Err(Error::new(ErrorCode::PolicyDenied, LOOK_ONLY));
                        }
                    }
                    ApprovalAnswer::Session(scope) => {
                        if offered
                            && let Some(grant_request) = &grant_request
                            && let Some(grant) =
                                grant_lock()?.issue(grant_request, scope, Instant::now())
                        {
                            audit.grant(&grant);
                            self.event(
                                self.core_event("approval_grant_issued")
                                    .with_attribute("grant", json!(grant))
                                    .with_attribute("scope", json!(scope))
                                    .with_attribute("provider", json!(grant_request.provider))
                                    .with_attribute("risk", json!(grant_request.risk)),
                            );
                        }
                    }
                }
                audit.decision("allow_after_confirmation");
            }
        }
        // The person may have come back, or paused the agent, while this operation waited for
        // its turn or for an answer. Everything else keeps running meanwhile, so the gate is
        // given up during the wait, and the target and its focus are checked after it.
        if let Some(hold) = &hold {
            let mut waited = false;
            while !hold.clear() {
                waited = true;
                drop(execution_guards.take());
                hold.wait_until_clear(&cancellation).await?;
                execution_guards = Some(
                    self.pass_execution_gate(exclusive, &provider_stop, &cancellation)
                        .await?,
                );
            }
            if waited {
                // What allowed this operation may have ended during the wait. The provider's
                // generation was checked with the gate; the rules, the reference and its focus
                // follow.
                let withdrawn = match &covered_by {
                    Some(permission) => !self
                        .grants
                        .lock()
                        .map_err(|_| Error::new(ErrorCode::Internal, "Grant lock poisoned"))?
                        .is_live(permission, Instant::now()),
                    None => false,
                };
                if withdrawn {
                    audit.decision("deny");
                    return Err(Error::new(
                        ErrorCode::PolicyDenied,
                        "The permission for this operation ended while it waited for the person; request it again",
                    ));
                }
                if let Err(error) = self
                    .runs()?
                    .still_open(Instant::now(), std::time::SystemTime::now())
                {
                    audit.decision("deny");
                    return Err(error);
                }
                if let (Some(reference), Some(before)) = (&reference, &acts_on)
                    && self
                        .ui_action_target(reference)
                        .await
                        .ok()
                        .flatten()
                        .is_none_or(|(_, now)| {
                            now.process != before.process || now.name != before.name
                        })
                {
                    return Err(Error::new(
                        ErrorCode::StaleReference,
                        "The control changed while the operation waited for the person; observe it again",
                    ));
                }
            }
        }
        if let Some(bound) = &bound {
            self.check_bound_provider(session, bound, selected_provider.as_ref())?;
        }
        let reference = if native_ref_capable {
            self.resolve_reference(session, &request.args)?
        } else {
            None
        };
        let target_reference = if native_ref_capable {
            self.resolve_reference_field(session, &request.args, "target_ref")?
        } else {
            None
        };
        self.policy.enforce(
            descriptor,
            &request.args,
            self.application(request, reference.as_ref(), &capability.metadata),
        )?;
        // The owner can change the project's rules while a question is open or while this
        // operation waits behind one. An answer given for the earlier rules does not outlive
        // a rule that now refuses the operation.
        // The program is read again too: a process id named in the arguments can have passed to
        // another program meanwhile, and an answer about one program does not cover another.
        let program_now = self
            .project_application(session, &capability.metadata, request, reference.as_ref())
            .await;
        still_allowed(
            audit,
            &decide(reference.as_ref(), program_now.as_deref()),
            rules_asked && program_now == program,
        )?;
        let context = Context {
            session: session.into(),
            request_id: request_id.into(),
            cancellation: cancellation.child_token(),
        };
        let native_read = native_reads::NativeReadAdmission::admit(
            self,
            &context,
            descriptor,
            &request.args,
            selected_provider.as_ref(),
            bound.as_ref(),
            (reference.as_ref(), target_reference.as_ref()),
        )?;
        let native_read_stop = native_read
            .as_ref()
            .map(native_reads::NativeReadAdmission::closing)
            .unwrap_or_default();
        let mut args = request.args.clone();
        if let Some(file) = &existing {
            args["_replace"] = json!(file.fingerprint);
        }
        let is_input =
            request.command.starts_with("input.") || request.command.starts_with("pointer.");
        if let Some(reference) = &reference {
            let backend = self.provider(&reference.backend).ok_or_else(|| {
                Error::new(ErrorCode::StaleReference, "Origin backend disappeared")
            })?;
            tokio::time::timeout(Duration::from_secs(3), backend.validate(&reference.target))
                .await
                .map_err(|_| {
                    Error::new(
                        ErrorCode::Timeout,
                        "Reference validation timed out before dispatch",
                    )
                })??;
            if is_input
                && (reference.target.kind != "win"
                    || !tokio::time::timeout(
                        Duration::from_secs(2),
                        backend.is_focused(&reference.target),
                    )
                    .await
                    .map_err(|_| {
                        Error::new(
                            ErrorCode::Timeout,
                            "Focus validation timed out before dispatch",
                        )
                    })??)
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Input requires a still-focused window reference; no fallback was attempted",
                ));
            }
            args["_target"] = serde_json::to_value(&reference.target)?;
        } else if is_input {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Input without an explicit focused window is forbidden",
            ));
        }
        if let Some(target_reference) = &target_reference {
            let primary = reference.as_ref().ok_or_else(|| {
                Error::invalid("target_ref requires a primary ref in the same operation")
            })?;
            if target_reference.backend != primary.backend
                || target_reference.target.app != primary.target.app
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Secondary reference must belong to the same backend and application",
                ));
            }
            let backend = self.provider(&target_reference.backend).ok_or_else(|| {
                Error::new(
                    ErrorCode::StaleReference,
                    "Secondary reference backend disappeared",
                )
            })?;
            tokio::time::timeout(
                Duration::from_secs(3),
                backend.validate(&target_reference.target),
            )
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "Secondary reference validation timed out before dispatch",
                )
            })??;
            args["_target2"] = serde_json::to_value(&target_reference.target)?;
        }
        if cancellation.is_cancelled() {
            return Err(Error::new(
                ErrorCode::Cancelled,
                "Cancelled before dispatch",
            ));
        }
        let owner_scope = operation_permits::authority(
            self,
            &context,
            descriptor,
            request.args.get("ref").and_then(Value::as_str),
            reference.as_ref(),
            selected_provider.as_ref(),
            bound.as_ref(),
        )?;
        // These commands observe their source through a nested Broker::execute, which takes its
        // own gate pass. Holding this gate across that call would wait on itself, and a queued
        // writer would block the nested read of a read-only one. Approval, if any, is done.
        if project_graph::reenters_broker(&request.command) {
            drop(execution_guards.take());
        }
        let effect_started = std::sync::atomic::AtomicBool::new(false);
        let mux_tools = std::sync::OnceLock::new();
        let action = async {
            context.check_cancelled()?;
            if let Some(read) = &native_read {
                read.check(self, &context, false)?;
            }
            if let Some(bound) = &bound {
                self.check_bound_provider(session, bound, selected_provider.as_ref())?;
            }
            if selected_provider.as_ref().is_some_and(|p| !p.active()) {
                return Err(Error::unavailable(
                    "Provider generation changed before dispatch",
                ));
            }
            effect_started.store(true, std::sync::atomic::Ordering::SeqCst);
            let mut output = if request.command == "ui.find" {
                self.find(session, selected, &context, &args).await?
            } else if selected == "core" {
                self.core(&context, &request.command, &args).await?
            } else if selected == "plugin" {
                self.plugins
                    .as_ref()
                    .ok_or_else(|| Error::unavailable("Plugin host absent"))?
                    .execute(
                        &request.command,
                        request.args.clone(),
                        context.cancellation.clone(),
                    )
                    .await?
            } else {
                let provider = selected_provider
                    .as_ref()
                    .ok_or_else(|| Error::unavailable("Selected provider missing"))?;
                if request.command == "driver.mlt-video.av.mux"
                    && let Some(driver) = &provider.host_driver
                {
                    let (result, tools) = driver
                        .execute_observed_native_mux(&context, descriptor, &args, owner_scope)
                        .await?;
                    if let Some(tools) = tools {
                        let _ = mux_tools.set(tools);
                    }
                    result
                } else {
                    provider
                        .execute_with_owner_scope(&context, descriptor, &args, owner_scope)
                        .await?
                }
            };
            if let Some(read) = &native_read {
                #[cfg(all(test, target_os = "linux"))]
                self.native_read_completion_checkpoint().await?;
                // The actual provider has returned. Revalidate before exposing
                // any page or materializing a NativeRef from that result.
                read.check(self, &context, true).map_err(|error| {
                    if descriptor.risk.mutates() {
                        Error::new(
                            ErrorCode::StaleReference,
                            "Bound result is historical; native read admission changed",
                        )
                        .uncertain()
                    } else {
                        error
                    }
                })?;
            }
            if request.command != "ui.find" {
                if capability.metadata.source == SourceKind::Builtin {
                    self.filter_apps(&mut output)?;
                }
                if selected_provider
                    .as_ref()
                    .is_some_and(|provider| provider.emits_native_refs())
                {
                    self.materialize_with_native_read(
                        session,
                        selected,
                        &mut output,
                        native_read.as_ref().map(|read| read.origin()),
                    )
                    .map_err(|error| {
                        if descriptor.risk.mutates() {
                            error.uncertain()
                        } else {
                            error
                        }
                    })?;
                }
            }
            // An answer that cannot be passed on does not undo what the command did.
            let undelivered = |error: Error| {
                if descriptor.risk.mutates() {
                    error.uncertain()
                } else {
                    error
                }
            };
            if serde_json::to_vec(&output)?.len() > governed::MAX_ANSWER_BYTES {
                return Err(undelivered(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Command output exceeds the broker frame budget; request a smaller snapshot",
                )));
            }
            capability.validate_output(&output).map_err(undelivered)?;
            Ok(output)
        };
        let _own_input = hold
            .as_ref()
            .filter(|_| {
                semwright_types::desktop_effects(&request.command, &request.args)
                    .uses_pointer_or_keyboard()
            })
            .map(desktop_hold::OwnInput::begin);
        tokio::pin!(action);
        // Signal cancellation before dropping a suspended provider invocation, including task aborts.
        let _cancel_on_drop = context.cancellation.clone().drop_guard();
        let mut result = tokio::select! {
            biased;
            _=native_read_stop.cancelled()=>{
                context.cancellation.cancel();
                let _=tokio::time::timeout(Duration::from_millis(250), &mut action).await;
                let error = Error::new(ErrorCode::PolicyDenied, "Native resource access denied");
                Err(error)
            },
            _=provider_stop.cancelled()=>{
                context.cancellation.cancel();
                let _=tokio::time::timeout(Duration::from_millis(250), &mut action).await;
                let error = Error::unavailable("Provider generation invalidated during execution; inspect state before retrying");
                if bound.is_some() && !effect_started.load(std::sync::atomic::Ordering::SeqCst) {
                    Err(error)
                } else { Err(error.uncertain()) }
            },
            _=cancellation.cancelled()=>{
                context.cancellation.cancel();
                let _=tokio::time::timeout(Duration::from_millis(250), &mut action).await;
                Err(Error::new(ErrorCode::Cancelled,"Command cancelled; inspect target state before retrying").uncertain())
            },
            _=tokio::time::sleep(Duration::from_millis(descriptor.timeout_ms))=>{
                context.cancellation.cancel();
                let _=tokio::time::timeout(Duration::from_millis(250), &mut action).await;
                Err(Error::new(ErrorCode::Timeout,"Command timed out; inspect target state before retrying").uncertain())
            },
            result=&mut action=>result,
        };
        if result.is_ok()
            && let Some(read) = &native_read
            && let Err(error) = read.check(self, &context, true)
        {
            result = Err(if descriptor.risk.mutates() {
                Error::new(
                    ErrorCode::StaleReference,
                    "Bound result is historical; native read admission changed",
                )
                .uncertain()
            } else {
                error
            });
        }
        if let Some(bound) = &bound
            && result.is_ok()
            && self
                .check_bound_completion(session, bound, selected_provider.as_ref())
                .is_err()
        {
            result = Err(Error::new(
                ErrorCode::StaleReference,
                "Bound result is historical; provider or mount admission changed",
            )
            .uncertain());
        }
        if result.is_ok()
            && let Some(digest) = mux_tools.get()
        {
            audit.observe_native_mux_tools(digest.clone());
        }
        if descriptor.risk.mutates() {
            *self.features.write().await = None;
            result.map_err(|e| {
                if matches!(
                    e.code,
                    ErrorCode::BackendFailed | ErrorCode::Internal | ErrorCode::ResourceExhausted
                ) {
                    e.uncertain()
                } else {
                    e
                }
            })
        } else {
            result
        }
    }
    async fn find(
        &self,
        session: &str,
        backend: &str,
        context: &Context,
        args: &Value,
    ) -> Result<Value> {
        let mut selector: Selector = serde_json::from_value(args["selector"].clone())?;
        let max_nodes = args["max_nodes"].as_u64().unwrap_or(500).min(2_000) as usize;
        // A search scoped to one app starts at that app's windows, so it can afford the full
        // depth by default; web content in Chromium and Electron apps sits deeper than 8.
        let default_depth = if selector.app.is_some() { 32 } else { 8 };
        let max_depth = args["max_depth"].as_u64().unwrap_or(default_depth).min(32) as usize;
        let mut snapshot_args = json!({"max_nodes":max_nodes,"max_depth":max_depth});
        if let Some(app) = &selector.app {
            snapshot_args["app"] = json!(app);
        }
        let provider = self
            .provider(backend)
            .ok_or_else(|| Error::unavailable("UI backend missing"))?;
        // Ancestor refs are broker-owned handles. Until a backend can prove an equivalent
        // native ancestry scope, preserve the existing bounded snapshot semantics.
        let pushed = if selector.ancestor.is_none() {
            provider
                .find_ui_candidates(context, &selector, max_nodes, max_depth)
                .await?
        } else {
            None
        };
        let mut output = match pushed {
            Some(output) => output,
            None => {
                provider
                    .execute(context, &self.describe("ui.snapshot")?, &snapshot_args)
                    .await?
            }
        };
        self.filter_apps(&mut output)?;
        self.materialize(session, backend, &mut output)?;
        let nodes: Vec<UiNode> = serde_json::from_value(output["nodes"].clone())?;
        if let Some(old) = selector.ancestor.clone() {
            let store = self
                .references
                .lock()
                .map_err(|_| Error::new(ErrorCode::Internal, "Reference lock poisoned"))?;
            let wanted = store.get(&old, session)?;
            let current = nodes.iter().find(|node| {
                store.get(&node.reference, session).is_ok_and(|r| {
                    r.backend == wanted.backend
                        && r.target.identity == wanted.target.identity
                        && r.target.revision == wanted.target.revision
                        && r.target.fingerprint == wanted.target.fingerprint
                })
            });
            selector.ancestor = Some(
                current
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::StaleReference,
                            "Ancestor reference is not present in the current bounded snapshot",
                        )
                    })?
                    .reference
                    .clone(),
            );
        }
        let matches = selector.select(&nodes)?;
        Ok(
            json!({"nodes":matches,"count":matches.len(),"partial":output["partial"],"revision":output["revision"],"mode":if selector.query.is_some(){"ranked_candidates"}else{"deterministic"},"ambiguity":"Discovery never invokes a candidate; use an explicit ref"}),
        )
    }
    async fn core(
        self: &Arc<Self>,
        context: &Context,
        command: &str,
        args: &Value,
    ) -> Result<Value> {
        let session = context.session.as_str();
        match command {
            "providers.mount.observe" => self.observe_provider_mount(session, args),
            "providers.release_bound" => self.release_bound_provider(session, args).await,
            "doctor" => Ok(
                json!({"project":"Semwright","version":env!("CARGO_PKG_VERSION"),"protocol":PROTOCOL_VERSION,"fake":self.fake,"environment":self.environment,"features":self.probe().await,"providers":self.provider_status()?,"policy":{"profile":self.policy.config().profile,"granted":self.policy.capabilities(),"apps":self.policy.config().apps,"shell":false,"external_confirmation":"foreground operator only; unavailable in user service"},"uptime_seconds":self.started.elapsed().as_secs(),"verification":"Runtime capability probes are not a live desktop acceptance certificate","unimplemented":[]}),
            ),
            "capabilities.list" => Ok(
                json!({"granted":self.policy.capabilities(),"filesystem":self.policy.config().filesystem.iter().map(|r|json!({"name":r.name,"read":r.read,"write":r.write})).collect::<Vec<_>>(),"backends":self.probe().await,"fake":self.fake}),
            ),
            "capabilities.search" => {
                self.catalog_search(serde_json::from_value(args.clone())?)
                    .await
            }
            "capabilities.describe" => self.catalog_describe(arg_str(args, "name")?).await,
            "route.plan" => self.route_plan(session, args).await,
            "permissions.check" => self.permissions_check(session, args).await,
            "permissions.explain" => self.permissions_explain(session, args).await,
            "permissions.list" => self.permissions_list(session),
            "permissions.project.use" => {
                self.permissions_project_use(session, args, context.cancellation.clone())
                    .await
            }
            "permissions.part.use" => self.permissions_part_use(session, args),
            "permissions.revoke" => self.permissions_revoke(session, args),
            "run.start" | "run.status" | "run.report" | "run.stop" | "run.close" => {
                self.run_command(command, args)
            }
            "commands.search" => {
                let registry = self
                    .registry
                    .read()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Registry lock poisoned"))?;
                Ok(
                    json!({"commands":registry.search(args["query"].as_str().unwrap_or(""),args["limit"].as_u64().unwrap_or(30)as usize)}),
                )
            }
            "commands.describe" => Ok(json!({"command":self.describe(arg_str(args,"name")?)?})),
            "audit.tail" => {
                let limit = args["limit"].as_u64().unwrap_or(30) as usize;
                let events = if args["changes"].as_bool() == Some(true) {
                    self.audit.changes(limit)?
                } else {
                    self.audit.tail(limit)?
                };
                Ok(json!({"events":events}))
            }
            "workflow.record.start" => self.workflow_record_start(
                session,
                arg_str(args, "name")?,
                args["intent"].as_str().unwrap_or(""),
                args["capture_values"].as_bool().unwrap_or(false),
            ),
            "workflow.record.stop" => {
                self.workflow_record_stop(session, args["successful"].as_bool().unwrap_or(true))
            }
            "workflow.traces.list" => self.workflow_traces(),
            "workflow.trace.get" => self.workflow_trace(arg_str(args, "trace_id")?),
            "workflow.trace.delete" => self.workflow_trace_delete(arg_str(args, "trace_id")?),
            "workflow.patterns.list" => {
                self.workflow_patterns(args["min_occurrences"].as_u64().unwrap_or(3) as usize)
            }
            "workflow.pattern.get" => self.workflow_pattern(arg_str(args, "pattern_id")?),
            "workflow.suggestions.list" => self.workflow_suggestions(
                args["min_occurrences"].as_u64().unwrap_or(3) as usize,
                args["include_dismissed"].as_bool().unwrap_or(false),
            ),
            "workflow.suggestion.get" => self.workflow_suggestion(arg_str(args, "suggestion_id")?),
            "workflow.suggestion.dismiss" => self.workflow_suggestion_dismiss(
                arg_str(args, "suggestion_id")?,
                args["permanent"].as_bool().unwrap_or(false),
            ),
            "workflow.suggestion.restore" => {
                self.workflow_suggestion_restore(arg_str(args, "suggestion_id")?)
            }
            "workflow.proposals.list" => self.workflow_proposals(
                session,
                args["min_occurrences"].as_u64().unwrap_or(3) as usize,
                args["include_dismissed"].as_bool().unwrap_or(false),
            ),
            "workflow.proposal.get" => {
                self.workflow_proposal(session, arg_str(args, "proposal_id")?)
            }
            "workflow.proposal.plan" => {
                self.workflow_proposal_plan(
                    session,
                    arg_str(args, "proposal_id")?,
                    args.get("inputs").cloned().unwrap_or_else(|| json!({})),
                    context.cancellation.clone(),
                )
                .await
            }
            "workflow.proposal.accept" => {
                self.workflow_proposal_accept(session, arg_str(args, "proposal_id")?)
            }
            "workflow.proposal.dismiss" => self.workflow_proposal_dismiss(
                session,
                arg_str(args, "proposal_id")?,
                args["permanent"].as_bool().unwrap_or(false),
            ),
            "workflow.suggestion.compile" => {
                let hints: Vec<semwright_workflow::ParameterHint> = serde_json::from_value(
                    args.get("parameters").cloned().unwrap_or_else(|| json!([])),
                )?;
                self.workflow_suggestion_compile(
                    arg_str(args, "suggestion_id")?,
                    args["name"].as_str(),
                    args["description"].as_str().unwrap_or(""),
                    hints,
                )
            }
            "workflow.compile" => {
                let trace_ids: Vec<String> = serde_json::from_value(args["trace_ids"].clone())?;
                let hints: Vec<semwright_workflow::ParameterHint> = serde_json::from_value(
                    args.get("parameters").cloned().unwrap_or_else(|| json!([])),
                )?;
                self.workflow_compile(
                    &trace_ids,
                    arg_str(args, "name")?,
                    args["description"].as_str().unwrap_or(""),
                    hints,
                )
            }
            "workflow.candidates.list" => self.workflow_candidates(),
            "workflow.candidate.get" => {
                Ok(json!({"candidate":self.workflow_candidate(arg_str(args,"candidate_id")?)?}))
            }
            "workflow.candidate.delete" => {
                self.workflow_candidate_delete(arg_str(args, "candidate_id")?)
            }
            "workflow.verify" => self.workflow_verify(session, arg_str(args, "candidate_id")?),
            "workflow.promote" => {
                self.workflow_promote(arg_str(args, "candidate_id")?, arg_str(args, "slug")?)
            }
            "workflow.promotions.list" => self.workflow_promotions(),
            "workflow.demote" => self.workflow_demote(arg_str(args, "slug")?),
            command if command.starts_with("project.") => {
                self.project_graph_command(context.clone(), command.into(), args.clone())
                    .await
            }
            "recipe.list" => Ok(
                json!({"recipes":["fake-export","fake-edit","blender-inspect","workspace-write"],"source":"Recipe files ship with the repository; clients load and submit their declarative contents"}),
            ),
            "recipe.validate" => {
                let recipe: Recipe = serde_json::from_value(args["recipe"].clone())?;
                recipe.validate(&self.session_executor(session.to_owned()))
            }
            "plugin.list" => match &self.plugins {
                Some(host) => host.list(),
                None => Ok(json!({"plugins":[],"available":false})),
            },
            "plugin.describe" => Ok(
                json!({"manifest":self.plugins.as_ref().ok_or_else(||Error::unavailable("Plugin host absent"))?.describe(arg_str(args,"name")?)?}),
            ),
            "plugin.doctor" => {
                let host = self
                    .plugins
                    .as_ref()
                    .ok_or_else(|| Error::unavailable("Plugin host absent"))?;
                let m = host.describe(arg_str(args, "name")?)?;
                host.validate_install(&m)?;
                Ok(
                    json!({"manifest_valid":true,"digest_valid":true,"host":host.list()?,"sandbox_execution":"not tested by this probe"}),
                )
            }
            "plugin.install" => {
                let manifest: Manifest = serde_json::from_value(args["manifest"].clone())?;
                self.install_manifest(manifest)?;
                self.event(self.core_event("registry_changed"));
                Ok(
                    json!({"installed":true,"persistence":"until broker shutdown; owner config is needed for subsequent starts"}),
                )
            }
            "plugin.remove" => {
                let host = self
                    .plugins
                    .as_ref()
                    .ok_or_else(|| Error::unavailable("Plugin host absent"))?;
                let manifest = host.remove(arg_str(args, "name")?)?;
                let mut registry = self
                    .registry
                    .write()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Registry lock poisoned"))?;
                for command in &manifest.commands {
                    registry.remove_plugin_command(&command.name)?;
                }
                self.event(self.core_event("registry_changed"));
                Ok(json!({"removed":true}))
            }
            _ => Err(Error::new(ErrorCode::Unsupported, "Unknown core command")),
        }
    }
    /// Only owner-loaded configuration or the already-authorized install command calls this.
    pub fn install_manifest(&self, manifest: Manifest) -> Result<()> {
        let host = self
            .plugins
            .as_ref()
            .ok_or_else(|| Error::unavailable("Plugin host absent"))?;
        let mut registry = self
            .registry
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Registry lock poisoned"))?;
        let mut candidate = registry.clone();
        let identity =
            ProviderIdentity::external(SourceKind::Plugin, &manifest.name, &manifest.version)?;
        for command in &manifest.commands {
            candidate.register_with_metadata(
                command.clone(),
                semwright_registry::Metadata::for_provider(&identity),
            )?;
        }
        host.install(manifest)?;
        *registry = candidate;
        Ok(())
    }
    pub fn session_executor(self: &Arc<Self>, session: impl Into<String>) -> BrokerSessionExecutor {
        let session = session.into();
        let (guard, lease, lease_error) =
            match self.track_active_call(&session, None, &CancellationToken::new()) {
                Ok((guard, lease)) => (Some(guard), lease, None),
                Err(error) => {
                    let cancelled = CancellationToken::new();
                    cancelled.cancel();
                    (None, cancelled, Some(error))
                }
            };
        BrokerSessionExecutor {
            broker: self.clone(),
            session,
            lease,
            lease_error,
            _lease_guard: guard,
        }
    }

    pub async fn shutdown(&self) {
        self.runtime_stop.cancel();
        if let Some(projects) = self.projects() {
            projects.save_all_uses();
        }
        let outstanding = {
            let mut active = self
                .active_calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut active.calls)
        };
        for calls in outstanding.into_values() {
            for cancellation in calls.into_values() {
                cancellation.cancel();
            }
        }
        for lease in self.providers() {
            let _ = lease.operation_gate.close();
        }
        self.job_tasks.close();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.job_tasks.wait()).await;
        self.provider_tasks.close();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.provider_tasks.wait()).await;
        for backend in self.providers() {
            let _ = tokio::time::timeout(Duration::from_secs(5), backend.shutdown()).await;
        }
        // Operations have drained: write what an active run collected since its last report.
        if let Ok(mut runs) = self.runs() {
            runs.flush();
        }
    }
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.runtime_stop.cancel();
        if let Ok(catalog) = self.registry.get_mut() {
            for lease in catalog.providers.values() {
                let _ = lease.operation_gate.close();
            }
        }
        // Drop starts Closing only; it cannot await, confirm drain or release
        // a reservation whose native terminal remains unknown.
    }
}
fn event_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Session-bound adapter into the existing Broker execution channel.
/// Controllers may describe and invoke capabilities through this value, but it
/// grants no authority: every operation still enters Broker policy/audit and the
/// selected provider with the original session identity.
pub struct BrokerSessionExecutor {
    broker: Arc<Broker>,
    session: String,
    lease: CancellationToken,
    lease_error: Option<Error>,
    _lease_guard: Option<ActiveCall>,
}
impl BrokerSessionExecutor {
    fn require_live_lease(&self) -> Result<()> {
        if let Some(error) = &self.lease_error {
            return Err(error.clone());
        }
        if self.lease.is_cancelled() {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Session executor was revoked; renew authorization through the host",
            ));
        }
        Ok(())
    }
}
#[async_trait]
impl Executor for BrokerSessionExecutor {
    fn describe(&self, command: &str) -> Result<CommandDescriptor> {
        self.require_live_lease()?;
        let descriptor = self.broker.describe(command)?;
        self.require_live_lease()?;
        Ok(descriptor)
    }
    async fn execute(
        &self,
        request: ExecuteRequest,
        cancellation: CancellationToken,
    ) -> Result<Value> {
        self.require_live_lease()?;
        let call_cancellation = cancellation.child_token();
        let pending = self.broker.clone().execute_internal(
            self.session.clone(),
            unique_id(),
            request,
            call_cancellation.clone(),
        );
        tokio::pin!(pending);
        let envelope = tokio::select! {
            biased;
            _ = self.lease.cancelled() => {
                call_cancellation.cancel();
                pending.await
            },
            result = &mut pending => result,
        };
        if let Some(error) = envelope.error {
            Err(error)
        } else {
            envelope.data.ok_or_else(|| {
                Error::new(ErrorCode::Internal, "Broker returned no recipe step output")
            })
        }
    }
}
