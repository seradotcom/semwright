//! Per-project permission policies in the broker.
//!
//! [`ProjectPolicies`] is the only writer of the policy store. It keeps the confirmed policy of
//! each project in memory, binds sessions to a project, and resolves each operation into the
//! facts the policy reasons about. A project policy removes a repeated question only for an
//! operation the broker can place inside the project from facts it resolved itself; a project
//! named by a client is never enough.
use semwright_policy::{
    Change, Conditions, Decision, Effect, Guarantee, Loaded, Outcome, ProjectPolicy,
    ProjectRequest, ProjectStore, Rule, Source, Stopped, TaskLimit, Verdict, combine,
};
use semwright_registry::Metadata;
use semwright_types::{
    AppIdentity, CommandDescriptor, Error, ErrorCode, NativeTarget, Result, Risk, SourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

/// The policy in force for one session.
#[derive(Debug, Clone)]
pub struct ActiveProject {
    pub id: String,
    pub policy: Arc<ProjectPolicy>,
    /// Digest of `policy`, recorded with every decision it takes part in.
    pub digest: String,
    pub task_limit: Option<TaskLimit>,
}

/// What a project policy contributed to one audited decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTrace {
    pub project: String,
    pub digest: String,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

/// One operation as the project policy sees it, resolved by the broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOperation {
    pub command: String,
    pub risk: Risk,
    pub app: Option<String>,
    pub provider: String,
    pub provider_version: Option<String>,
    /// A typed operation of an installed driver.
    pub typed: bool,
    /// Project-relative file target, when the operation has one inside the project.
    pub path: Option<String>,
    pub effects: BTreeSet<Effect>,
    /// The broker placed the operation inside the project: its file target is under the
    /// project folder, or the driver that runs it works in a folder under it.
    pub inside_project: bool,
    /// What Semwright can promise about the operation. The broker does not check results
    /// itself yet, so no operation is labelled as a verified effect here.
    pub guarantee: Guarantee,
}

impl ResolvedOperation {
    pub fn request(&self) -> ProjectRequest<'_> {
        ProjectRequest {
            command: &self.command,
            risk: self.risk,
            app: self.app.as_deref(),
            provider: &self.provider,
            provider_version: self.provider_version.as_deref(),
            typed: self.typed,
            path: self.path.as_deref(),
            effects: &self.effects,
        }
    }
}

/// What an approval may offer beyond this one operation, built by the broker from the
/// operation it resolved. The surface shows `rule.describe()` as written and answers with a
/// choice only; it cannot change the rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberOffer {
    pub project: String,
    pub project_name: String,
    pub rule: Rule,
    pub guarantee: Guarantee,
    /// The same rule can be kept for this session only, without saving it.
    pub task_available: bool,
}

/// A project a session asked to work in that has no permission policy yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIntro {
    pub id: String,
    pub name: String,
    pub root: String,
    /// Applications with a running driver that works inside the project folder.
    pub driver_apps: Vec<String>,
}

/// The owner's first choice for a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRun {
    /// Apply the usual starting policy now.
    StartWorking,
    /// Prepare the starting policy for review; nothing applies until it is confirmed.
    SetUp,
    Declined,
}

/// The Semwright surface that asks the owner how a new project starts. It only returns the
/// choice; the broker writes the policy.
#[async_trait::async_trait]
pub trait ProjectSetup: Send + Sync {
    async fn first_run(
        &self,
        intro: ProjectIntro,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<FirstRun>;
}

/// Broker commands that only remove authority from a project policy. The project layer has
/// no opinion on them; the global policy still decides.
const NARROWING_COMMANDS: [&str; 2] = ["permissions.revoke", "permissions.suspend"];

/// Broker reads that can return the content of any application on the desktop. Listing
/// applications and windows is not among them: it is how a client gets the reference that
/// names one, and it reports titles, not content.
const DESKTOP_READS: [&str; 7] = [
    "ui.snapshot",
    "ui.find",
    "ui.hit_test",
    "screen.capture",
    "screen.read_elements",
    "screen.stream.start",
    "screen.stream.capture",
];

/// Whether this read is not tied to one application the broker can name, so its result may
/// come from every application. A reference ties it; an application named in the arguments
/// ties it unless it is a process the backend could not identify.
fn reads_whole_desktop(
    descriptor: &CommandDescriptor,
    metadata: &Metadata,
    args: &Value,
    application: Option<&str>,
) -> bool {
    metadata.source == SourceKind::Builtin
        && DESKTOP_READS.contains(&descriptor.name.as_str())
        && args.get("ref").is_none()
        && application.is_none_or(|app| app.starts_with("pid:"))
}

/// Most rules one session keeps for its own duration.
const MAX_TASK_RULES: usize = 64;

/// The global decision, the project verdict and what they combine to.
#[derive(Debug, Clone)]
pub struct ProjectDecision {
    pub global: Decision,
    /// Absent when the session works in no project.
    pub project: Option<Outcome>,
    pub combined: Decision,
    /// Absent together with `project`.
    pub resolved: Option<ResolvedOperation>,
    pub active: Option<ActiveProject>,
    /// The question was removed by a rule the owner allowed for this session only.
    pub under_task: bool,
    /// Present when the operation asks and the owner could stop the question for good.
    pub remember: Option<RememberOffer>,
}

impl ProjectDecision {
    pub fn trace(&self) -> Option<ProjectTrace> {
        let (active, outcome) = (self.active.as_ref()?, self.project.as_ref()?);
        Some(ProjectTrace {
            project: active.id.clone(),
            digest: active.digest.clone(),
            verdict: outcome.verdict,
            rule: outcome.rule().map(str::to_string),
        })
    }
}

/// What binding a session to a project found.
#[derive(Debug, Clone)]
pub enum Bound {
    Active(ActiveProject),
    /// The project has no confirmed policy yet. Every operation keeps asking as without a
    /// project until the owner sets one up.
    NeedsSetup,
}

#[derive(Debug, Clone)]
struct Entry {
    policy: Arc<ProjectPolicy>,
    digest: String,
}

#[derive(Debug, Clone)]
struct Binding {
    project: String,
    task_limit: Option<TaskLimit>,
}

#[derive(Debug, Default)]
struct State {
    loaded: BTreeMap<String, Entry>,
    sessions: BTreeMap<String, Binding>,
    /// Application and owner-granted writable folders of each running driver, by provider
    /// identity.
    workspaces: BTreeMap<String, (Option<String>, Vec<PathBuf>)>,
    /// Rules the owner allowed for one session only. Never saved.
    task_rules: BTreeMap<String, Vec<Rule>>,
    /// Projects whose counted rule uses are newer than their file, with the time the file
    /// was last written for that.
    unsaved_uses: BTreeMap<String, u64>,
    /// The program each application is running as now, by application, as
    /// [`AppIdentity::app_key`]. Only what a platform backend observed is recorded here.
    programs: BTreeMap<String, String>,
    /// Programs without a driver that a session working in a project touched, by the name
    /// their row in a project policy has. Kept in memory so the owner can be shown them.
    seen: BTreeMap<String, SeenApp>,
    /// The program name already read for a reference, by [`target_key`].
    named_targets: BTreeMap<String, String>,
}

/// A program without a driver that an operation in a project was about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SeenApp {
    /// The name of its row in a project policy: [`AppIdentity::app_key`].
    pub app: String,
    /// A short name to show next to it, taken from the executable or package name.
    pub label: String,
    /// When an operation was last about it, in seconds since the Unix epoch.
    pub last_seen: u64,
}

/// Most programs remembered for the owner at once; the least recently seen leaves first.
const MAX_SEEN_APPS: usize = 256;
/// Most references whose program is remembered; the list starts over when it is full.
const MAX_NAMED_TARGETS: usize = 1024;

/// Names one issued reference: the provider generation it came from and every field of its
/// target. A target that was issued again after a change has another revision or fingerprint.
fn target_key(provider: &str, generation: u64, target: &NativeTarget) -> String {
    serde_json::json!([provider, generation, target]).to_string()
}

/// Longest application name a project policy accepts.
const MAX_APP_NAME: usize = 256;

/// A short name for a program-based application name: the file name of `exe:<path>` or the
/// package name of `package:<family>`. Any other name is returned as it is.
pub fn app_label(app: &str) -> String {
    if let Some(path) = app.strip_prefix("exe:") {
        path.rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or(path)
            .to_string()
    } else if let Some(family) = app.strip_prefix("package:") {
        family.split('_').next().unwrap_or(family).to_string()
    } else {
        app.to_string()
    }
}

/// Project policies known to the broker.
#[derive(Debug)]
pub struct ProjectPolicies {
    store: ProjectStore,
    /// Held from reading a policy to writing it, so a change never replaces one it did not
    /// see. Taken before `state`, never while holding it.
    writing: Mutex<()>,
    state: Mutex<State>,
}

fn poisoned<T>(_: T) -> Error {
    Error::new(ErrorCode::Internal, "Project policy lock poisoned")
}

impl ProjectPolicies {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            store: ProjectStore::new(directory),
            writing: Mutex::new(()),
            state: Mutex::new(State::default()),
        }
    }

    /// The lock guards no data, so a panic while it was held leaves nothing to distrust.
    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Read access to the store, for listing and explaining. Write through this type.
    pub fn store(&self) -> &ProjectStore {
        &self.store
    }

    /// Read the confirmed policy of `project` again. Returns the changes that still wait for
    /// the owner, when the working file would add authority.
    pub fn reload(&self, project: &str) -> Result<Vec<Change>> {
        let (active, changes) = match self.store.load(project)? {
            Loaded::Missing => (None, Vec::new()),
            Loaded::Confirmed(policy) => (Some(policy), Vec::new()),
            Loaded::Pending {
                active, changes, ..
            } => (active, changes),
        };
        let mut state = self.state.lock().map_err(poisoned)?;
        match active {
            Some(mut policy) => {
                let digest = policy.digest()?;
                // Uses counted since the file was last written are kept across a reload.
                if let Some(earlier) = state.loaded.get(project) {
                    for rule in &mut policy.rules {
                        if let Some(counted) = earlier
                            .policy
                            .rules
                            .iter()
                            .find(|entry| entry.id == rule.id && entry.uses > rule.uses)
                        {
                            rule.uses = counted.uses;
                            rule.last_used = counted.last_used;
                        }
                    }
                }
                state.loaded.insert(
                    project.to_string(),
                    Entry {
                        policy: Arc::new(*policy),
                        digest,
                    },
                );
            }
            None => {
                state.loaded.remove(project);
            }
        }
        Ok(changes)
    }

    /// Put `session` to work in `project`, optionally under a task limit. A client may name
    /// the project: the policy still only relaxes operations the broker places inside it.
    pub fn bind(
        &self,
        session: &str,
        project: &str,
        task_limit: Option<TaskLimit>,
    ) -> Result<Bound> {
        self.reload(project)?;
        let mut state = self.state.lock().map_err(poisoned)?;
        if !state.loaded.contains_key(project) {
            // Asking for a project without a policy changes nothing for the session.
            return Ok(Bound::NeedsSetup);
        }
        // A session that already works under a limit can only narrow it, and cannot leave it
        // by moving to another project and back.
        let task_limit = match state.sessions.get(session) {
            Some(binding) if binding.project == project => {
                match (&binding.task_limit, task_limit) {
                    (Some(current), Some(new)) => Some(current.narrowed_by(&new)),
                    (Some(current), None) => Some(current.clone()),
                    (None, new) => new,
                }
            }
            Some(binding) if binding.task_limit.is_some() => {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "This session works under a task limit and cannot change project",
                ));
            }
            _ => task_limit,
        };
        state.sessions.insert(
            session.to_string(),
            Binding {
                project: project.to_string(),
                task_limit,
            },
        );
        drop(state);
        Ok(self
            .active(session)
            .map_or(Bound::NeedsSetup, Bound::Active))
    }

    pub fn revoke_session(&self, session: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.sessions.remove(session);
            state.task_rules.remove(session);
        }
    }

    /// Forget the rules allowed for the task of `session`. Its project and its limit stay.
    pub fn end_task(&self, session: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.task_rules.remove(session);
        }
    }

    /// Keep `rule` for `session` only, after the owner chose that on a Semwright surface.
    pub fn allow_for_task(&self, session: &str, rule: Rule) -> Result<()> {
        let mut state = self.state.lock().map_err(poisoned)?;
        let rules = state.task_rules.entry(session.to_string()).or_default();
        if rules.len() >= MAX_TASK_RULES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "This session holds too many task permissions",
            ));
        }
        rules.push(rule);
        Ok(())
    }

    /// Applications whose running driver can write only inside `root`.
    pub fn driver_apps_inside(&self, root: &Path) -> Vec<String> {
        let Some(root) = real(root) else {
            return Vec::new();
        };
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        let apps: BTreeSet<String> = state
            .workspaces
            .values()
            .filter(|(_, folders)| {
                !folders.is_empty()
                    && folders
                        .iter()
                        .all(|folder| real(folder).is_some_and(|folder| folder.starts_with(&root)))
            })
            .filter_map(|(app, _)| app.clone())
            .collect();
        apps.into_iter().collect()
    }

    /// Save the first policy of a project after the owner chose how it starts: confirmed, or
    /// as a proposal to review. The project may have received a policy or a proposal while the
    /// question waited, for example from another session that asked about it. That one stays
    /// as it is and nothing is written. Returns whether `policy` was saved.
    pub fn start(&self, policy: &ProjectPolicy, confirmed: bool) -> Result<bool> {
        let _writing = self.writing();
        if !matches!(self.store.load(&policy.id)?, Loaded::Missing) {
            return Ok(false);
        }
        if confirmed {
            self.confirm_locked(policy)?;
        } else {
            self.store.propose(policy)?;
        }
        Ok(true)
    }

    /// The policy `session` works under. A poisoned lock reports none, which leaves every
    /// operation to the global policy and its questions.
    pub fn active(&self, session: &str) -> Option<ActiveProject> {
        let state = self.state.lock().ok()?;
        let binding = state.sessions.get(session)?;
        let entry = state.loaded.get(&binding.project)?;
        Some(ActiveProject {
            id: binding.project.clone(),
            policy: entry.policy.clone(),
            digest: entry.digest.clone(),
            task_limit: binding.task_limit.clone(),
        })
    }

    /// Record the owner-granted folders a running driver can write to; none forgets the
    /// driver. Only the host that launched the driver calls this.
    pub fn set_provider_workspace(
        &self,
        provider: &str,
        application: Option<String>,
        folders: Vec<PathBuf>,
    ) {
        if let Ok(mut state) = self.state.lock() {
            if folders.is_empty() {
                state.workspaces.remove(provider);
            } else {
                state
                    .workspaces
                    .insert(provider.to_string(), (application, folders));
            }
        }
    }

    /// Record which program `application` is running as, or that it is no longer known.
    /// Only a platform backend's own observation belongs here, never a client's claim.
    /// Returns whether the program differs from the one recorded before, in which case the
    /// caller checks the projects in use again.
    pub fn set_running_program(&self, application: &str, identity: Option<&AppIdentity>) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        match identity {
            Some(identity) => {
                let key = identity.app_key();
                state.programs.insert(application.to_string(), key.clone()) != Some(key)
            }
            None => {
                state.programs.remove(application);
                false
            }
        }
    }

    /// The name a project policy uses for a program that has no driver: its package or its
    /// executable path, as [`AppIdentity::app_key`]. The program is remembered so the owner
    /// can be shown what a project touched. `None` when the name is longer than a policy
    /// accepts; such a program stays under the row for applications that are not listed.
    /// Only a platform backend's own observation belongs here, never a client's claim.
    pub fn program_app(&self, identity: &AppIdentity) -> Option<String> {
        let app = identity.app_key();
        if app.len() > MAX_APP_NAME || app.chars().any(char::is_control) {
            return None;
        }
        if let Ok(mut state) = self.state.lock() {
            if !state.seen.contains_key(&app) && state.seen.len() >= MAX_SEEN_APPS {
                let oldest = state
                    .seen
                    .values()
                    .min_by_key(|seen| seen.last_seen)
                    .map(|seen| seen.app.clone());
                if let Some(oldest) = oldest {
                    state.seen.remove(&oldest);
                }
            }
            state.seen.insert(
                app.clone(),
                SeenApp {
                    label: app_label(&app),
                    app: app.clone(),
                    last_seen: now_seconds(),
                },
            );
        }
        Some(app)
    }

    /// The program name already read for this exact reference, so a reference used many times
    /// asks the platform once. The process behind a reference does not change its program: when
    /// that process ends the reference is stale, and the backend refuses it before any effect.
    pub fn named_target(
        &self,
        provider: &str,
        generation: u64,
        target: &NativeTarget,
    ) -> Option<String> {
        let mut state = self.state.lock().ok()?;
        let app = state
            .named_targets
            .get(&target_key(provider, generation, target))?
            .clone();
        if let Some(seen) = state.seen.get_mut(&app) {
            seen.last_seen = now_seconds();
        }
        Some(app)
    }

    /// Remember the program name [`Self::program_app`] gave for this reference.
    pub fn name_target(&self, provider: &str, generation: u64, target: &NativeTarget, app: &str) {
        if let Ok(mut state) = self.state.lock() {
            if state.named_targets.len() >= MAX_NAMED_TARGETS {
                state.named_targets.clear();
            }
            state
                .named_targets
                .insert(target_key(provider, generation, target), app.to_string());
        }
    }

    /// Programs without a driver that operations in a project were about since the broker
    /// started, most recent first.
    pub fn seen_apps(&self) -> Vec<SeenApp> {
        let mut seen: Vec<SeenApp> = self
            .state
            .lock()
            .map(|state| state.seen.values().cloned().collect())
            .unwrap_or_default();
        seen.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(a.app.cmp(&b.app)));
        seen
    }

    /// The program each application was last seen running as.
    pub fn running_programs(&self) -> BTreeMap<String, String> {
        self.state
            .lock()
            .map(|state| state.programs.clone())
            .unwrap_or_default()
    }

    /// Projects with a confirmed policy in use.
    pub fn loaded(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|state| state.loaded.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn provider_workspace(&self, provider: &str) -> Vec<PathBuf> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.workspaces.get(provider).map(|entry| entry.1.clone()))
            .unwrap_or_default()
    }

    fn current(&self, project: &str) -> Result<ProjectPolicy> {
        self.reload(project)?;
        let state = self.state.lock().map_err(poisoned)?;
        state
            .loaded
            .get(project)
            .map(|entry| (*entry.policy).clone())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PolicyDenied,
                    "This project has no confirmed permission policy",
                )
            })
    }

    /// Record `policy` as confirmed by the owner. Call only after the owner approved the
    /// listed changes on a Semwright surface; a request from a client never qualifies.
    pub fn confirm(&self, policy: &ProjectPolicy) -> Result<()> {
        let _writing = self.writing();
        self.confirm_locked(policy)
    }

    /// Record `policy` as confirmed by the owner, who decided while looking at `seen`. When the
    /// project is no longer as shown, nothing is written and the answer is false: the working
    /// file can be edited by any program of this user, and another surface or session can
    /// change the policy, so what is saved must be what the owner saw.
    pub fn confirm_seen(&self, seen: &Loaded, policy: &ProjectPolicy) -> Result<bool> {
        let _writing = self.writing();
        let current = self.store.load(&policy.id)?;
        if !current.same_as(seen)? {
            return Ok(false);
        }
        let mut policy = policy.clone();
        // Uses counted since the owner looked are kept.
        if let Some(active) = current.active() {
            for rule in &mut policy.rules {
                if let Some(known) = active
                    .rules
                    .iter()
                    .find(|known| known.id == rule.id && known.uses > rule.uses)
                {
                    rule.uses = known.uses;
                    rule.last_used = known.last_used;
                }
            }
        }
        self.confirm_locked(&policy)?;
        Ok(true)
    }

    fn confirm_locked(&self, policy: &ProjectPolicy) -> Result<()> {
        self.store.confirm(policy)?;
        self.reload(&policy.id).map(|_| ())
    }

    /// Save a rule the owner chose to remember on a Semwright surface.
    pub fn remember(&self, project: &str, rule: Rule) -> Result<()> {
        let _writing = self.writing();
        let mut policy = self.current(project)?;
        let running = rule
            .app
            .as_ref()
            .and_then(|app| Some((app.clone(), self.running_programs().remove(app)?)));
        policy.remember(rule)?;
        if let Some((app, program)) = running {
            policy.tie_to_program(&app, program);
        }
        self.confirm_locked(&policy)
    }

    /// Remove a rule. The caller ends the session permissions issued under it.
    pub fn revoke_rule(&self, project: &str, rule: &str) -> Result<Rule> {
        let _writing = self.writing();
        let mut policy = self.current(project)?;
        let removed = policy.revoke(rule)?;
        self.store.save_narrowing(&policy)?;
        self.reload(project)?;
        Ok(removed)
    }

    /// Stop a rule without removing it. The caller ends the session permissions issued
    /// under it.
    pub fn suspend_rule(&self, project: &str, rule: &str, reason: &str) -> Result<()> {
        let _writing = self.writing();
        let mut policy = self.current(project)?;
        policy.suspend(rule, reason)?;
        self.store.save_narrowing(&policy)?;
        self.reload(project).map(|_| ())
    }

    /// Check the policy against the present folder, programs and integration versions, and
    /// save whatever stopped applying.
    pub fn revalidate(&self, project: &str, now: &Conditions) -> Result<Vec<Stopped>> {
        let _writing = self.writing();
        let mut policy = self.current(project)?;
        let before = policy.clone();
        let stopped = policy.revalidate(now);
        if policy != before {
            self.store.save_narrowing(&policy)?;
            self.reload(project)?;
        }
        Ok(stopped)
    }

    /// Record that `rule` let an operation through. Uses are counted in memory and written to
    /// the policy file at most once per [`USE_RECORD_INTERVAL_SECONDS`] for a project, so a
    /// run of allowed operations does not rewrite the file each time. Failing to record never
    /// blocks work.
    pub fn record_use(&self, project: &str, rule: &str, now: u64) {
        let due = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            let Some(entry) = state.loaded.get_mut(project) else {
                return;
            };
            let mut policy = (*entry.policy).clone();
            policy.record_use(rule, now);
            entry.policy = Arc::new(policy);
            let saved_at = *state.unsaved_uses.entry(project.to_string()).or_insert(now);
            now.saturating_sub(saved_at) >= USE_RECORD_INTERVAL_SECONDS
        };
        if due {
            self.save_uses(project);
        }
    }

    /// Write the rule uses counted for `project` since its file was last written. Called when
    /// the interval has passed and when the broker stops.
    pub fn save_uses(&self, project: &str) {
        let _writing = self.writing();
        let policy = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.unsaved_uses.remove(project).is_none() {
                return;
            }
            state.loaded.get(project).map(|entry| entry.policy.clone())
        };
        // The file is written without holding the lock that every decision takes.
        if let Some(policy) = policy {
            let _ = self.store.save_narrowing(&policy);
        }
    }

    /// Write every project's counted rule uses.
    pub fn save_all_uses(&self) {
        let projects: Vec<String> = self
            .state
            .lock()
            .map(|state| state.unsaved_uses.keys().cloned().collect())
            .unwrap_or_default();
        for project in projects {
            self.save_uses(&project);
        }
    }

    /// Decide one operation of `session`, given the global decision already taken.
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &self,
        global: Decision,
        session: &str,
        descriptor: &CommandDescriptor,
        metadata: &Metadata,
        args: &Value,
        application: Option<&str>,
        provider: Option<&str>,
        grants: &[semwright_policy::FilesystemGrant],
    ) -> ProjectDecision {
        // A typed operation belongs to the application its driver was installed for; an
        // application named in the arguments counts only for commands that take a target.
        let application = if metadata.source == SourceKind::Driver {
            metadata.app.as_deref()
        } else {
            application
        };
        let Some(active) = self.active(session) else {
            return ProjectDecision {
                combined: global.clone(),
                global,
                project: None,
                resolved: None,
                active: None,
                under_task: false,
                remember: None,
            };
        };
        let workspace = provider
            .map(|provider| self.provider_workspace(provider))
            .unwrap_or_default();
        let resolved = resolve_operation(
            descriptor,
            metadata,
            args,
            application,
            &active.policy,
            &workspace,
            grants,
        );
        let mut outcome = active
            .policy
            .evaluate(&resolved.request(), active.task_limit.as_ref());
        if outcome.verdict == Verdict::Allow
            && descriptor.risk.mutates()
            && !resolved.inside_project
        {
            outcome = Outcome {
                verdict: Verdict::Ask,
                source: Source::Effect(Effect::OutsideProject),
                reason: "Semwright cannot confirm that this change stays inside the project".into(),
                resolve: None,
            };
        }
        // A read of the whole desktop would also show the applications the owner keeps this
        // project away from, so it cannot run while there is one.
        let whole_desktop = reads_whole_desktop(descriptor, metadata, args, application);
        if whole_desktop
            && outcome.verdict != Verdict::Deny
            && let Some((app, source)) = active.policy.kept_away()
        {
            outcome = Outcome {
                verdict: Verdict::Deny,
                source,
                reason: format!(
                    "This project keeps away from {}, and this operation may show every application; name one application or window instead",
                    app_label(app)
                ),
                resolve: None,
            };
        }
        // Looking that touches no application (the broker's own catalog, plans, status and
        // permission reports) is not what the row for unlisted applications is about.
        // The same holds for the broker's own commands that can only remove authority: asking
        // before a rule is stopped adds a question and protects nothing.
        let only_narrows = metadata.source == SourceKind::Builtin
            && NARROWING_COMMANDS.contains(&descriptor.name.as_str());
        if outcome.verdict == Verdict::Ask
            && application.is_none()
            && !whole_desktop
            && ((outcome.source == Source::OtherApps && descriptor.risk == Risk::ReadOnly)
                || only_narrows)
        {
            outcome = Outcome {
                verdict: Verdict::Allow,
                source: Source::Rows,
                reason: "Looking that touches no application is not limited by the project".into(),
                resolve: None,
            };
        }
        // A question can be answered for longer than once only when it is the ordinary one:
        // a typed, delegable operation inside the project that a row asks about. A policy on
        // hold, a sensitive class, free-form input and anything outside the project always ask.
        let mut under_task = false;
        let mut remember = None;
        if outcome.verdict == Verdict::Ask
            && active.policy.held.is_none()
            && resolved.inside_project
            && matches!(
                outcome.source,
                Source::App(_) | Source::OtherApps | Source::Effect(_)
            )
            && let Ok(rule) = Rule::from_request(
                &resolved.request(),
                uuid::Uuid::new_v4().simple().to_string(),
                "approval",
                now_seconds(),
            )
        {
            let kept = self.state.lock().ok().and_then(|state| {
                state
                    .task_rules
                    .get(session)?
                    .iter()
                    .find(|kept| kept.covers(&resolved.request()))
                    .map(|kept| kept.id.clone())
            });
            match kept {
                Some(id) => {
                    under_task = true;
                    outcome = Outcome {
                        verdict: Verdict::Allow,
                        source: Source::Rule(id),
                        reason: "Allowed by the owner for this task".into(),
                        resolve: None,
                    };
                }
                None => {
                    remember = Some(RememberOffer {
                        project: active.id.clone(),
                        project_name: active.policy.name.clone(),
                        rule,
                        guarantee: resolved.guarantee,
                        task_available: true,
                    });
                }
            }
        }
        ProjectDecision {
            combined: combine(&global, &outcome, descriptor.risk),
            global,
            project: Some(outcome),
            resolved: Some(resolved),
            active: Some(active),
            under_task,
            remember,
        }
    }
}

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Effects of first-party driver commands that neither their risk class nor their name
/// shows. Entries only add effects, so a command listed here is never treated more leniently
/// than the general rules would treat it. Drivers do not declare effects themselves yet.
const DRIVER_EFFECTS: [(&str, Effect); 7] = [
    // Sends video or audio out of this computer, or into other applications.
    ("driver.obs.stream.start", Effect::Publish),
    ("driver.obs.virtual_camera.start", Effect::Publish),
    // Writes a new media file.
    ("driver.obs.record.start", Effect::Render),
    ("driver.obs.replay.save", Effect::Render),
    ("driver.blender.bake.texture", Effect::Render),
    ("driver.godot.movie.capture", Effect::Render),
    // Runs the project's own scripts.
    ("driver.godot.project.run_test", Effect::RunCode),
];

/// How often, at most, the uses of a project's remembered rules are written to its file.
pub const USE_RECORD_INTERVAL_SECONDS: u64 = 60;

/// Argument names that carry a file target.
const PATH_ARGUMENTS: [&str; 13] = [
    "path",
    "paths",
    "output",
    "outputs",
    "destination",
    "file",
    "files",
    "filepath",
    "filename",
    "directory",
    "folder",
    "save_as",
    "export_to",
];
const PATH_SUFFIXES: [&str; 5] = ["_path", "_file", "_dir", "_directory", "_folder"];
/// How deep and how many file targets are read from the arguments. An operation with more
/// is not placed at all.
const MAX_PATH_DEPTH: usize = 4;
const MAX_PATH_ARGUMENTS: usize = 64;

/// Arguments that end like a path but name something inside a document: a Blender data path
/// or a Godot node. An absolute location under one of them still counts as a file target.
const NOT_FILE_PATHS: [&str; 5] = [
    "data_path",
    "node_path",
    "parent_path",
    "owner_path",
    "spawn_path",
];

fn names_a_path(key: &str) -> bool {
    !NOT_FILE_PATHS.contains(&key)
        && (PATH_ARGUMENTS.contains(&key)
            || PATH_SUFFIXES.iter().any(|suffix| key.ends_with(suffix)))
}

/// A value that can only be a location on this computer, whatever its argument is called.
fn looks_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    Path::new(text).is_absolute()
        || text.starts_with("\\\\")
        || text.starts_with("~/")
        || text.starts_with("file:")
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// Every file target the arguments carry: strings under an argument named like a path, at
/// any level, and any string that is an absolute location. `false` when there are more than
/// can be placed, so the caller treats the operation as not placed.
fn path_arguments<'a>(
    value: &'a Value,
    named: bool,
    depth: usize,
    found: &mut Vec<&'a str>,
) -> bool {
    match value {
        Value::String(text) if named || looks_absolute(text) => {
            if found.len() == MAX_PATH_ARGUMENTS {
                return false;
            }
            found.push(text);
            true
        }
        Value::Array(items) if depth < MAX_PATH_DEPTH => items
            .iter()
            .all(|item| path_arguments(item, named, depth + 1, found)),
        Value::Object(fields) if depth < MAX_PATH_DEPTH => fields
            .iter()
            .all(|(key, item)| path_arguments(item, named || names_a_path(key), depth + 1, found)),
        // Deeper structure is not read; a path hidden there is placed by the driver's folders.
        _ => true,
    }
}

/// `path` without `.` and `..` steps, or nothing when it would climb above its start.
fn lexical(path: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !clean.pop() {
                    return None;
                }
            }
            other => clean.push(other),
        }
    }
    Some(clean)
}

/// Resolve the real location of `path`, following links for the part that exists.
fn real(path: &Path) -> Option<PathBuf> {
    let clean = lexical(path)?;
    let mut existing = clean.as_path();
    let mut rest = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(resolved) => {
                return Some(
                    rest.iter()
                        .rev()
                        .fold(resolved, |path, part| path.join(part)),
                );
            }
            Err(_) => {
                rest.push(existing.file_name()?.to_owned());
                existing = existing.parent()?;
            }
        }
    }
}

/// `target` relative to `root` with `/` separators, when it is inside.
fn inside(root: &Path, target: &Path) -> Option<String> {
    let relative = target.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    Some(parts?.join("/"))
}

/// Resolve the facts the project policy needs from broker-held values only: the descriptor
/// and provenance of the command, the application the global policy check used, the folders
/// the driver can write to and the owner's folder grants. Nothing an agent declares about the
/// effect of its own request is used.
pub fn resolve_operation(
    descriptor: &CommandDescriptor,
    metadata: &Metadata,
    args: &Value,
    application: Option<&str>,
    project: &ProjectPolicy,
    workspace: &[PathBuf],
    grants: &[semwright_policy::FilesystemGrant],
) -> ResolvedOperation {
    // The same line session permissions draw: typed operations of an installed driver.
    let typed = metadata.source == SourceKind::Driver;
    let name = descriptor.name.as_str();
    let mutates = descriptor.risk.mutates();
    let root = real(Path::new(&project.root));
    let mut effects = BTreeSet::new();

    // Where the operation writes or reads: every file target its arguments carry.
    let mut named = Vec::new();
    let countable = path_arguments(args, false, 0, &mut named);
    let granted_root = args
        .get("root")
        .and_then(Value::as_str)
        .and_then(|name| grants.iter().find(|grant| grant.name == name))
        .map(|grant| grant.path.clone());
    let folders: Vec<PathBuf> = workspace.iter().filter_map(|folder| real(folder)).collect();
    let workspace_inside = !workspace.is_empty()
        && folders.len() == workspace.len()
        && folders
            .iter()
            .all(|folder| root.as_ref().is_some_and(|root| folder.starts_with(root)));
    // A relative target of a driver with several folders could land in any of them, so it
    // is placed only when every candidate is inside the project.
    let mut candidates: Vec<Option<PathBuf>> = Vec::new();
    for text in &named {
        let path = Path::new(text);
        if path.is_absolute() {
            candidates.push(real(path));
        } else if looks_absolute(text) {
            // A location this system cannot resolve (another form of absolute path).
            candidates.push(None);
        } else if let Some(base) = &granted_root {
            candidates.push(real(&base.join(path)));
        } else if workspace.is_empty() {
            candidates.push(None);
        } else {
            candidates.extend(workspace.iter().map(|base| real(&base.join(path))));
        }
    }
    let placed: Vec<Option<String>> = candidates
        .iter()
        .map(|target| match (&root, target) {
            (Some(root), Some(target)) => inside(root, target),
            _ => None,
        })
        .collect();
    let all_inside = countable && !placed.is_empty() && placed.iter().all(Option::is_some);
    // A driver may write anywhere in its folders, whatever target it was given. Naming a
    // target inside the project only places the operation there when the driver could not
    // have written elsewhere: its folders are all inside the project, or the target is in
    // one of them and that is where a typed operation writes.
    let within_driver = !typed
        || workspace_inside
        || (!folders.is_empty()
            && candidates.iter().all(|target| {
                target
                    .as_ref()
                    .is_some_and(|target| folders.iter().any(|folder| target.starts_with(folder)))
            }));
    let single = named.len() == 1 && candidates.len() == 1;
    let relative = (all_inside && single).then(|| placed[0].clone()).flatten();
    let has_target = !named.is_empty() || !countable;
    let inside_project = if has_target {
        all_inside && within_driver
    } else {
        typed && workspace_inside
    };
    if has_target && !inside_project {
        effects.insert(Effect::OutsideProject);
    }

    match descriptor.risk {
        Risk::CodeExecution => {
            effects.insert(Effect::RunCode);
        }
        Risk::Destructive => {
            let deletes = ["delete", "remove", "trash", "purge"]
                .iter()
                .any(|word| name.contains(word));
            effects.insert(if deletes {
                Effect::DeleteFile
            } else {
                Effect::OverwriteFile
            });
        }
        _ => {}
    }
    if name == "plugin.install" || name.ends_with(".install") {
        effects.insert(Effect::Install);
    }
    if ["publish", "upload", "share"]
        .iter()
        .any(|word| name.contains(word))
    {
        effects.insert(Effect::Publish);
    }
    for requirement in &descriptor.requires {
        let capability = requirement.split(':').next().unwrap_or(requirement);
        match capability {
            "clipboard.read" | "clipboard.write" => {
                effects.insert(Effect::Clipboard);
            }
            "input.keyboard" => {
                effects.insert(Effect::KeyboardInput);
            }
            "input.pointer" => {
                effects.insert(Effect::PointerInput);
            }
            "screen.capture"
                if args.get("include_image").and_then(Value::as_bool) != Some(false)
                    && name != "screen.read_elements" =>
            {
                effects.insert(Effect::HandOverImage);
            }
            _ => {}
        }
    }
    if typed {
        effects.extend(
            DRIVER_EFFECTS
                .iter()
                .filter(|(command, _)| *command == name)
                .map(|(_, effect)| *effect),
        );
    }
    // What a builtin command does to the person's desktop is known per command and argument.
    // Drivers work inside their own application and are not in that table.
    if metadata.source == SourceKind::Builtin {
        let desktop = semwright_types::desktop_effects(name, args);
        // Only a command whose purpose is to change the foreground window counts as taking
        // focus. One that an application may answer by activating itself is free-form input
        // to that application and asks on that ground.
        if desktop.focus == semwright_types::FocusEffect::Always {
            effects.insert(Effect::TakeFocus);
        }
        if desktop.moves_pointer {
            effects.insert(Effect::PointerInput);
        }
        if desktop.sends_keys {
            effects.insert(Effect::KeyboardInput);
        }
    }
    if mutates && has_target && descriptor.risk != Risk::Destructive {
        // A target that cannot be resolved may exist, which is the stricter reading.
        let exists = !countable
            || candidates
                .iter()
                .any(|target| target.as_deref().is_none_or(Path::exists));
        effects.insert(if name.contains("render") {
            Effect::Render
        } else if name.contains("export") {
            Effect::Export
        } else if exists {
            Effect::OverwriteFile
        } else {
            Effect::CreateFile
        });
        if exists && (name.contains("render") || name.contains("export")) {
            effects.insert(Effect::OverwriteFile);
        }
    }

    ResolvedOperation {
        command: descriptor.name.clone(),
        risk: descriptor.risk,
        app: application.map(str::to_string),
        provider: metadata.provider.clone(),
        provider_version: (!metadata.source_version.is_empty())
            .then(|| metadata.source_version.clone()),
        typed,
        path: relative,
        effects,
        inside_project,
        guarantee: Guarantee::for_route(typed, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_types::Idempotency;
    use serde_json::json;

    #[test]
    fn programs_without_a_driver_get_a_bounded_name_and_a_short_label() {
        assert_eq!(
            app_label(r"exe:c:\windows\system32\notepad.exe"),
            "notepad.exe"
        );
        assert_eq!(app_label("exe:/usr/bin/gedit"), "gedit");
        assert_eq!(
            app_label("package:microsoft.windowsnotepad_8wekyb3d8bbwe"),
            "microsoft.windowsnotepad"
        );
        assert_eq!(app_label("org.blender.Blender"), "org.blender.Blender");

        let directory = tempfile::tempdir().unwrap();
        let projects = ProjectPolicies::new(directory.path());
        let program = |executable: String| AppIdentity {
            executable,
            package: None,
            pid: 1,
            started: 1,
        };
        let notepad = program("/opt/notepad".into());
        assert_eq!(projects.program_app(&notepad), Some(notepad.app_key()));
        // A name a policy could not hold is not used, so the program stays unlisted.
        assert_eq!(projects.program_app(&program("x".repeat(300))), None);
        assert_eq!(projects.program_app(&program("/opt/a\nb".into())), None);
        // The list shown to the owner stays bounded and keeps the most recent programs.
        for index in 0..MAX_SEEN_APPS + 10 {
            projects.program_app(&program(format!("/opt/app-{index}")));
        }
        assert_eq!(projects.seen_apps().len(), MAX_SEEN_APPS);
    }

    fn descriptor(name: &str, risk: Risk, requires: &[&str]) -> CommandDescriptor {
        CommandDescriptor {
            name: name.into(),
            version: "1".into(),
            description: String::new(),
            input_schema: json!({}),
            output_schema: json!({}),
            requires: requires.iter().map(|text| text.to_string()).collect(),
            risk,
            idempotency: Idempotency::NonIdempotent,
            timeout_ms: 1000,
            dry_run: false,
            interactive_consent: false,
            backends: Vec::new(),
        }
    }

    fn driver() -> Metadata {
        Metadata {
            source: SourceKind::Driver,
            provider: "driver:blender".into(),
            source_version: "1.1.0".into(),
            app: Some("org.blender.Blender".into()),
            aliases: Vec::new(),
            tags: Vec::new(),
            object_types: Vec::new(),
            untrusted_metadata: true,
            descriptor_sha256: String::new(),
        }
    }

    struct Fixture {
        _store: tempfile::TempDir,
        project: tempfile::TempDir,
        policies: ProjectPolicies,
    }

    fn fixture() -> Fixture {
        let store = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("assets")).unwrap();
        let policies = ProjectPolicies::new(store.path());
        let policy = ProjectPolicy::start_working(
            "robotgame",
            "RobotGame",
            project.path().to_str().unwrap(),
            ["org.blender.Blender".to_string()],
        )
        .unwrap();
        policies.confirm(&policy).unwrap();
        Fixture {
            _store: store,
            project,
            policies,
        }
    }

    fn decide(
        fixture: &Fixture,
        session: &str,
        global: Decision,
        descriptor: &CommandDescriptor,
        args: Value,
    ) -> ProjectDecision {
        fixture.policies.decide(
            global,
            session,
            descriptor,
            &driver(),
            &args,
            Some("org.blender.Blender"),
            Some("driver:blender"),
            &[],
        )
    }

    #[test]
    fn only_what_the_owner_saw_is_confirmed() {
        let fixture = fixture();
        let policies = &fixture.policies;
        let load = || policies.store().load("robotgame").unwrap();
        let mut proposed = load().active().unwrap().clone();
        proposed
            .effects
            .insert(Effect::ModifyFile, semwright_policy::Setting::Allow);
        policies.store().propose(&proposed).unwrap();
        let seen = load();
        // Any program of this user can edit the working file while the owner reads.
        let mut edited = proposed.clone();
        edited
            .effects
            .insert(Effect::OverwriteFile, semwright_policy::Setting::Allow);
        policies.store().propose(&edited).unwrap();
        let waiting = load();
        assert!(!policies.confirm_seen(&seen, &proposed).unwrap());
        assert_eq!(load(), waiting);
        assert!(policies.confirm_seen(&waiting, &edited).unwrap());
        assert_eq!(load(), Loaded::Confirmed(Box::new(edited)));
    }

    #[test]
    fn a_session_without_a_project_keeps_the_global_decision() {
        let fixture = fixture();
        let assign = descriptor("blender.material.assign", Risk::MutatingReversible, &[]);
        let decision = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert!(decision.project.is_none() && decision.trace().is_none());
        assert_eq!(decision.combined, Decision::RequireConfirmation);
        assert!(matches!(
            fixture.policies.bind("s1", "unknown", None).unwrap(),
            Bound::NeedsSetup
        ));
    }

    #[test]
    fn typed_work_is_relaxed_only_when_the_driver_works_inside_the_project() {
        let fixture = fixture();
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let assign = descriptor("blender.material.assign", Risk::MutatingReversible, &[]);

        // The client named the project, but nothing places the driver inside it.
        let unplaced = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert_eq!(unplaced.combined, Decision::RequireConfirmation);

        let elsewhere = tempfile::tempdir().unwrap();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![elsewhere.path().into()],
        );
        let outside = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert_eq!(outside.combined, Decision::RequireConfirmation);

        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![fixture.project.path().join("assets")],
        );
        let inside = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert_eq!(inside.combined, Decision::Allow);
        assert_eq!(inside.trace().unwrap().project, "robotgame");

        // A global denial stays a denial.
        let denied = decide(
            &fixture,
            "s1",
            Decision::Deny("Denied by owner"),
            &assign,
            json!({}),
        );
        assert!(matches!(denied.combined, Decision::Deny(_)));
    }

    #[test]
    fn file_targets_are_placed_by_their_real_location() {
        let fixture = fixture();
        let workspace = fixture.project.path().join("assets");
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![workspace.clone()],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let export = descriptor("blender.export.glb", Risk::Mutating, &[]);

        let inside = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            json!({"path": "robot.glb"}),
        );
        let resolved = inside.resolved.clone().unwrap();
        assert_eq!(resolved.path.as_deref(), Some("assets/robot.glb"));
        assert_eq!(resolved.effects, BTreeSet::from([Effect::Export]));
        assert_eq!(inside.combined, Decision::Allow);

        // Climbing out of the project is an operation outside it, which this policy denies.
        let climbing = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            json!({"path": "../../robot.glb"}),
        );
        assert!(
            climbing
                .resolved
                .as_ref()
                .unwrap()
                .effects
                .contains(&Effect::OutsideProject)
        );
        assert!(matches!(climbing.combined, Decision::Deny(_)));

        // So is a link that leaves it.
        #[cfg(unix)]
        {
            let elsewhere = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(elsewhere.path(), workspace.join("out")).unwrap();
            let linked = decide(
                &fixture,
                "s1",
                Decision::RequireConfirmation,
                &export,
                json!({"path": "out/robot.glb"}),
            );
            assert!(matches!(linked.combined, Decision::Deny(_)));
        }

        // Exporting over an existing file is also an overwrite, which asks.
        std::fs::write(workspace.join("robot.glb"), b"old").unwrap();
        let over = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            json!({"path": "robot.glb"}),
        );
        assert_eq!(over.combined, Decision::RequireConfirmation);
    }

    #[test]
    fn every_file_target_of_an_operation_is_placed() {
        let fixture = fixture();
        let workspace = fixture.project.path().join("assets");
        let elsewhere = tempfile::tempdir().unwrap();
        // The driver can also write outside the project.
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![workspace.clone(), elsewhere.path().into()],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let export = descriptor("blender.export.glb", Risk::Mutating, &[]);
        let inside = workspace.join("robot.glb");
        let outside = elsewhere.path().join("robot.glb");
        let placed = |args: Value| {
            let decision = decide(&fixture, "s1", Decision::RequireConfirmation, &export, args);
            let resolved = decision.resolved.clone().unwrap();
            (decision.combined, resolved.inside_project)
        };

        // One target inside the project and inside the driver's folders is placed there.
        let (combined, in_project) = placed(json!({"path": inside}));
        assert!(in_project);
        assert_eq!(combined, Decision::Allow);

        // A second target outside is not hidden by the first, under any argument name or
        // nesting, and neither is one whose argument has no telling name.
        for args in [
            json!({"path": inside, "output": outside}),
            json!({"output": outside, "path": inside}),
            json!({"path": inside, "texture_dir": outside}),
            json!({"path": inside, "options": {"files": [outside]}}),
            json!({"path": inside, "sidecar": outside}),
            json!({"path": inside, "sidecar": "C:\\Users\\user\\robot.glb"}),
        ] {
            let (combined, in_project) = placed(args.clone());
            assert!(!in_project, "{args}");
            assert_ne!(combined, Decision::Allow, "{args}");
        }

        // A path inside a document is not a file target, unless it is an absolute location.
        let (combined, in_project) = placed(json!({"path": inside, "node_path": "Main/Player"}));
        assert!(in_project);
        assert_eq!(combined, Decision::Allow);
        let (_, in_project) = placed(json!({"path": inside, "node_path": outside}));
        assert!(!in_project);

        // A relative target could land in either folder.
        let (combined, in_project) = placed(json!({"path": "robot.glb"}));
        assert!(!in_project);
        assert_ne!(combined, Decision::Allow);

        // A target inside the project but outside what the driver may write says nothing
        // about where a driver with folders elsewhere works.
        let (combined, in_project) =
            placed(json!({"path": fixture.project.path().join("notes.txt")}));
        assert!(!in_project);
        assert_ne!(combined, Decision::Allow);

        // More targets than can be placed is not placed at all.
        let many: Vec<_> = (0..=MAX_PATH_ARGUMENTS).map(|_| inside.clone()).collect();
        let (combined, in_project) = placed(json!({"paths": many}));
        assert!(!in_project);
        assert_ne!(combined, Decision::Allow);
    }

    /// The effects list is matched by command name, so a driver renaming a command would
    /// silently drop its entry. Each listed name must still be one its driver declares.
    #[test]
    fn every_listed_driver_command_is_declared_by_its_driver() {
        let sources = [
            (
                "driver.obs.",
                include_str!("../../driver-obs/src/capabilities.json"),
            ),
            (
                "driver.godot.",
                include_str!("../../driver-godot/src/catalog.rs"),
            ),
            (
                "driver.blender.",
                include_str!("../../driver-blender/src/main.rs"),
            ),
        ];
        for (name, _) in DRIVER_EFFECTS {
            let (prefix, source) = sources
                .iter()
                .find(|(prefix, _)| name.starts_with(prefix))
                .unwrap_or_else(|| panic!("{name} belongs to no driver this test knows"));
            let local = name.strip_prefix(prefix).unwrap();
            assert!(
                source.contains(&format!("\"{name}\"")) || source.contains(&format!("\"{local}\"")),
                "{name} is no longer declared by its driver"
            );
        }
    }

    #[test]
    fn listed_driver_commands_carry_effects_their_names_do_not_show() {
        let fixture = fixture();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![fixture.project.path().join("assets")],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let effects = |name: &str| {
            decide(
                &fixture,
                "s1",
                Decision::RequireConfirmation,
                &descriptor(name, Risk::Mutating, &[]),
                json!({}),
            )
        };
        let stream = effects("driver.obs.stream.start");
        assert!(
            stream
                .resolved
                .as_ref()
                .unwrap()
                .effects
                .contains(&Effect::Publish)
        );
        // Publishing is never allowed by a row, so it does not lose its question.
        assert_ne!(stream.combined, Decision::Allow);
        let bake = effects("driver.blender.bake.texture");
        assert_eq!(
            bake.resolved.as_ref().unwrap().effects,
            BTreeSet::from([Effect::Render])
        );
        let tests = effects("driver.godot.project.run_test");
        assert_ne!(tests.combined, Decision::Allow);
        // A command that is not listed is unchanged.
        let plain = effects("driver.blender.material.assign");
        assert!(plain.resolved.as_ref().unwrap().effects.is_empty());
        assert_eq!(plain.combined, Decision::Allow);
    }

    #[test]
    fn the_project_can_add_a_question_or_a_denial_to_a_global_allow() {
        let fixture = fixture();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![fixture.project.path().join("assets")],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let delete = descriptor("blender.object.delete", Risk::Destructive, &[]);
        let decision = decide(&fixture, "s1", Decision::Allow, &delete, json!({}));
        assert!(matches!(decision.combined, Decision::Deny(_)));
        let clipboard = descriptor("clipboard.write", Risk::Mutating, &["clipboard.write"]);
        let decision = decide(&fixture, "s1", Decision::Allow, &clipboard, json!({}));
        assert!(matches!(decision.combined, Decision::Deny(_)));
    }

    #[test]
    fn a_remembered_rule_applies_until_it_is_suspended_or_revoked() {
        let fixture = fixture();
        let workspace = fixture.project.path().join("assets");
        std::fs::write(workspace.join("robot.glb"), b"old").unwrap();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![workspace],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let export = descriptor("blender.export.glb", Risk::Mutating, &[]);
        let args = json!({"path": "robot.glb"});
        let asked = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert_eq!(asked.combined, Decision::RequireConfirmation);

        let rule = Rule::from_request(
            &asked.resolved.as_ref().unwrap().request(),
            "r1",
            "approval card",
            0,
        )
        .unwrap();
        fixture.policies.remember("robotgame", rule).unwrap();
        let allowed = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert_eq!(allowed.combined, Decision::Allow);
        let trace = allowed.trace().unwrap();
        assert_eq!(trace.rule.as_deref(), Some("r1"));
        assert_ne!(trace.digest, asked.trace().unwrap().digest);

        fixture.policies.record_use("robotgame", "r1", 42);
        let active = fixture.policies.active("s1").unwrap();
        assert_eq!(active.policy.rules[0].uses, 1);
        assert_eq!(active.digest, trace.digest);

        // Uses are counted at once and survive a reload, but the file is written at most
        // once per interval, and when asked to.
        let on_disk = || match fixture.policies.store().load("robotgame").unwrap() {
            Loaded::Confirmed(policy) => policy.rules[0].uses,
            other => panic!("{other:?}"),
        };
        fixture.policies.record_use("robotgame", "r1", 43);
        fixture.policies.reload("robotgame").unwrap();
        assert_eq!(
            fixture.policies.active("s1").unwrap().policy.rules[0].uses,
            2
        );
        assert_eq!(on_disk(), 0);
        fixture
            .policies
            .record_use("robotgame", "r1", 42 + USE_RECORD_INTERVAL_SECONDS);
        assert_eq!(on_disk(), 3);
        fixture.policies.record_use("robotgame", "r1", 200);
        assert_eq!(on_disk(), 3);
        fixture.policies.save_all_uses();
        assert_eq!(on_disk(), 4);

        fixture
            .policies
            .suspend_rule("robotgame", "r1", "The owner stopped it")
            .unwrap();
        let suspended = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert_eq!(suspended.combined, Decision::RequireConfirmation);
        fixture.policies.revoke_rule("robotgame", "r1").unwrap();
        assert!(
            fixture
                .policies
                .active("s1")
                .unwrap()
                .policy
                .rules
                .is_empty()
        );
    }

    #[test]
    fn a_task_limit_narrows_and_cannot_be_widened_by_binding_again() {
        let fixture = fixture();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![fixture.project.path().join("assets")],
        );
        let looking = TaskLimit {
            apps: None,
            folders: None,
            read_only: true,
        };
        fixture
            .policies
            .bind("s1", "robotgame", Some(looking))
            .unwrap();
        let assign = descriptor("blender.material.assign", Risk::MutatingReversible, &[]);
        let limited = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert!(matches!(limited.combined, Decision::Deny(_)));

        fixture.policies.bind("s1", "robotgame", None).unwrap();
        assert!(
            fixture
                .policies
                .active("s1")
                .unwrap()
                .task_limit
                .unwrap()
                .read_only
        );
        fixture.policies.revoke_session("s1");
        assert!(fixture.policies.active("s1").is_none());
    }

    #[test]
    fn a_moved_project_folder_stops_the_policy_from_allowing() {
        let fixture = fixture();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![fixture.project.path().join("assets")],
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        fixture
            .policies
            .revalidate(
                "robotgame",
                &Conditions {
                    root: "/moved/robotgame".into(),
                    executables: BTreeMap::new(),
                    provider_versions: BTreeMap::new(),
                },
            )
            .unwrap();
        let assign = descriptor("blender.material.assign", Risk::MutatingReversible, &[]);
        let decision = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &assign,
            json!({}),
        );
        assert_eq!(decision.combined, Decision::RequireConfirmation);
        assert_eq!(decision.project.unwrap().source, Source::Held);
    }

    #[test]
    fn an_ordinary_question_offers_a_rule_and_a_task_permission() {
        let fixture = fixture();
        let workspace = fixture.project.path().join("assets");
        std::fs::write(workspace.join("robot.glb"), b"old").unwrap();
        fixture.policies.set_provider_workspace(
            "driver:blender",
            Some("org.blender.Blender".into()),
            vec![workspace],
        );
        assert_eq!(
            fixture.policies.driver_apps_inside(fixture.project.path()),
            ["org.blender.Blender"]
        );
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        fixture.policies.bind("s2", "robotgame", None).unwrap();
        let export = descriptor("blender.export.glb", Risk::Mutating, &[]);
        let args = json!({"path": "robot.glb"});
        let asked = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        let offer = asked.remember.clone().unwrap();
        assert_eq!(offer.project_name, "RobotGame");
        assert_eq!(offer.guarantee, Guarantee::TypedOperation);
        assert!(offer.rule.describe().contains("blender.export.glb"));

        fixture.policies.allow_for_task("s1", offer.rule).unwrap();
        let kept = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert!(kept.under_task && kept.remember.is_none());
        assert_eq!(kept.combined, Decision::Allow);
        // It is this session's only, saves nothing and ends with the session.
        let other = decide(
            &fixture,
            "s2",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert_eq!(other.combined, Decision::RequireConfirmation);
        assert!(
            fixture
                .policies
                .active("s1")
                .unwrap()
                .policy
                .rules
                .is_empty()
        );
        fixture.policies.end_task("s1");
        let later = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            args.clone(),
        );
        assert_eq!(later.combined, Decision::RequireConfirmation);
        fixture
            .policies
            .allow_for_task("s1", later.remember.unwrap().rule)
            .unwrap();
        fixture.policies.revoke_session("s1");
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let again = decide(&fixture, "s1", Decision::RequireConfirmation, &export, args);
        assert_eq!(again.combined, Decision::RequireConfirmation);

        // Nothing longer than once is offered for what always asks or is denied.
        let delete = descriptor("blender.file.save", Risk::Destructive, &[]);
        let sensitive = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &delete,
            json!({"path": "robot.glb"}),
        );
        assert!(sensitive.remember.is_none());
        let outside = decide(
            &fixture,
            "s1",
            Decision::RequireConfirmation,
            &export,
            json!({"path": "/tmp/robot.glb"}),
        );
        assert!(outside.remember.is_none());
    }

    #[test]
    fn looking_without_an_application_is_left_to_the_global_policy() {
        let fixture = fixture();
        fixture.policies.bind("s1", "robotgame", None).unwrap();
        let plan = descriptor("route.plan", Risk::ReadOnly, &[]);
        let core = Metadata {
            source: SourceKind::Builtin,
            provider: "semwright-core".into(),
            app: None,
            ..driver()
        };
        let decision = fixture.policies.decide(
            Decision::Allow,
            "s1",
            &plan,
            &core,
            &json!({}),
            None,
            None,
            &[],
        );
        assert_eq!(decision.combined, Decision::Allow);
        let revoke = fixture.policies.decide(
            Decision::Allow,
            "s1",
            &descriptor("permissions.revoke", Risk::Mutating, &[]),
            &core,
            &json!({}),
            None,
            None,
            &[],
        );
        assert_eq!(revoke.combined, Decision::Allow);
        // A driver cannot borrow that name.
        let borrowed = fixture.policies.decide(
            Decision::Allow,
            "s1",
            &descriptor("permissions.revoke", Risk::Mutating, &[]),
            &Metadata {
                app: None,
                ..driver()
            },
            &json!({}),
            None,
            None,
            &[],
        );
        assert_eq!(borrowed.combined, Decision::RequireConfirmation);
        // Looking at an application that is not listed still asks.
        let listed = fixture.policies.decide(
            Decision::Allow,
            "s1",
            &descriptor("ui.snapshot", Risk::ReadOnly, &[]),
            &core,
            &json!({}),
            Some("org.example.Mail"),
            None,
            &[],
        );
        assert_eq!(listed.combined, Decision::RequireConfirmation);
    }

    #[test]
    fn desktop_effects_of_builtin_commands_reach_the_policy_rows() {
        let fixture = fixture();
        let core = Metadata {
            source: SourceKind::Builtin,
            provider: "semwright-core".into(),
            app: None,
            ..driver()
        };
        let resolve = |name: &str, risk: Risk, requires: &[&str], args: Value| {
            resolve_operation(
                &descriptor(name, risk, requires),
                &core,
                &args,
                Some("org.blender.Blender"),
                &fixture
                    .policies
                    .store()
                    .load("robotgame")
                    .map(|loaded| match loaded {
                        Loaded::Confirmed(policy) => *policy,
                        other => panic!("unexpected {other:?}"),
                    })
                    .unwrap(),
                &[],
                &[],
            )
            .effects
        };
        assert!(
            resolve(
                "window.focus",
                Risk::MutatingReversible,
                &["window.manage"],
                json!({})
            )
            .contains(&Effect::TakeFocus)
        );
        assert!(
            resolve(
                "app.launch",
                Risk::CodeExecution,
                &["app.launch"],
                json!({"foreground": true})
            )
            .contains(&Effect::TakeFocus)
        );
        assert!(
            resolve(
                "pointer.click_at",
                Risk::Mutating,
                &["input.pointer"],
                json!({})
            )
            .contains(&Effect::PointerInput)
        );
        assert!(
            resolve("input.type", Risk::Mutating, &["input.keyboard"], json!({}))
                .contains(&Effect::KeyboardInput)
        );
        // A control the application may answer by coming forward is not "taking focus".
        assert!(
            !resolve("ui.invoke", Risk::Mutating, &["ui.invoke"], json!({}))
                .contains(&Effect::TakeFocus)
        );
        // Looking at a window does none of that.
        let looking = resolve(
            "window.list",
            Risk::ReadOnly,
            &["window.observe"],
            json!({}),
        );
        assert!(looking.is_empty());
    }

    #[test]
    fn a_task_limit_cannot_be_left_by_changing_project() {
        let fixture = fixture();
        let other = ProjectPolicy::start_working(
            "other",
            "Other",
            fixture.project.path().to_str().unwrap(),
            Vec::new(),
        )
        .unwrap();
        fixture.policies.confirm(&other).unwrap();
        let looking = TaskLimit {
            apps: None,
            folders: None,
            read_only: true,
        };
        fixture
            .policies
            .bind("s1", "robotgame", Some(looking))
            .unwrap();
        assert!(fixture.policies.bind("s1", "other", None).is_err());
        assert!(matches!(
            fixture.policies.bind("s1", "unknown", None).unwrap(),
            Bound::NeedsSetup
        ));
        let active = fixture.policies.active("s1").unwrap();
        assert_eq!(active.id, "robotgame");
        assert!(active.task_limit.unwrap().read_only);
        // Without a limit a session may move between projects.
        fixture.policies.bind("s2", "robotgame", None).unwrap();
        fixture.policies.bind("s2", "other", None).unwrap();
        assert_eq!(fixture.policies.active("s2").unwrap().id, "other");
    }
}
