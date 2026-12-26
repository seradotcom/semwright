//! The permissions window's content and actions, independent of how it is drawn.
//!
//! One window serves the setup before the first operation and the review afterwards: the policy
//! rows of a project, its remembered rules with their state and last use, and any change that
//! waits for the owner. Every change applies only through [`PermissionsBackend`], after a press
//! that the surface proved to be a real click; agents and clients never reach these functions.
use crate::project_card::{REMEMBER, shown, shown_folder};
use semwright_core::Broker;
use semwright_core::project_policy::{SeenApp, app_label};
use semwright_policy::{
    AppAccess, Change, Effect, Guarantee, INTEGRATED_NOTICE, Loaded, Never, ProjectPolicy, Rule,
    RuleState, Setting,
};
use semwright_types::{Error, Result};

/// A rule unused for this long is flagged for review.
pub const REVIEW_AFTER_DAYS: u64 = 30;
const DAY: u64 = 24 * 60 * 60;

/// What Semwright needs from the broker to show and change project permissions.
pub trait PermissionsBackend: Send + Sync {
    fn ids(&self) -> Result<Vec<String>>;
    fn load(&self, project: &str) -> Result<Loaded>;
    /// Why the project's working file is being ignored, when it is.
    fn working_problem(&self, project: &str) -> Option<String>;
    /// Record `policy` as confirmed by the owner, who decided while looking at `seen`. Refused
    /// when the project is no longer as shown; the check and the write are one step.
    fn confirm(&self, seen: &Loaded, policy: &ProjectPolicy) -> Result<()>;
    fn suspend(&self, project: &str, rule: &str) -> Result<()>;
    fn revoke(&self, project: &str, rule: &str) -> Result<()>;
    /// Programs without a driver that operations touched since the broker started, most
    /// recent first, so the owner can give them their own rows.
    fn seen_apps(&self) -> Vec<SeenApp> {
        Vec::new()
    }
}

impl PermissionsBackend for Broker {
    fn ids(&self) -> Result<Vec<String>> {
        self.projects()
            .map_or(Ok(Vec::new()), |projects| projects.store().ids())
    }
    fn load(&self, project: &str) -> Result<Loaded> {
        projects(self)?.store().load(project)
    }
    fn working_problem(&self, project: &str) -> Option<String> {
        self.projects()?.store().working_problem(project)
    }
    fn confirm(&self, seen: &Loaded, policy: &ProjectPolicy) -> Result<()> {
        if self.confirm_project_policy(seen, policy)? {
            Ok(())
        } else {
            Err(changed())
        }
    }
    fn suspend(&self, project: &str, rule: &str) -> Result<()> {
        self.suspend_project_rule(project, rule, "Suspended by the owner")
    }
    fn revoke(&self, project: &str, rule: &str) -> Result<()> {
        self.revoke_project_rule(project, rule)
    }
    fn seen_apps(&self) -> Vec<SeenApp> {
        self.projects()
            .map(|projects| projects.seen_apps())
            .unwrap_or_default()
    }
}

/// The broker as a backend, held weakly: the broker owns the approval surface that owns the
/// permissions window, so a strong reference would keep the broker alive forever.
pub fn broker_backend(broker: &std::sync::Arc<Broker>) -> std::sync::Arc<dyn PermissionsBackend> {
    std::sync::Arc::new(WeakBroker(std::sync::Arc::downgrade(broker)))
}

struct WeakBroker(std::sync::Weak<Broker>);

impl WeakBroker {
    fn broker(&self) -> Result<std::sync::Arc<Broker>> {
        self.0
            .upgrade()
            .ok_or_else(|| Error::unavailable("The broker is shutting down"))
    }
}

impl PermissionsBackend for WeakBroker {
    fn ids(&self) -> Result<Vec<String>> {
        self.broker()?.ids()
    }
    fn load(&self, project: &str) -> Result<Loaded> {
        PermissionsBackend::load(self.broker()?.as_ref(), project)
    }
    fn working_problem(&self, project: &str) -> Option<String> {
        self.broker().ok()?.working_problem(project)
    }
    fn confirm(&self, seen: &Loaded, policy: &ProjectPolicy) -> Result<()> {
        PermissionsBackend::confirm(self.broker()?.as_ref(), seen, policy)
    }
    fn suspend(&self, project: &str, rule: &str) -> Result<()> {
        PermissionsBackend::suspend(self.broker()?.as_ref(), project, rule)
    }
    fn revoke(&self, project: &str, rule: &str) -> Result<()> {
        PermissionsBackend::revoke(self.broker()?.as_ref(), project, rule)
    }
    fn seen_apps(&self) -> Vec<SeenApp> {
        self.broker()
            .map(|broker| PermissionsBackend::seen_apps(broker.as_ref()))
            .unwrap_or_default()
    }
}

fn projects(
    broker: &Broker,
) -> Result<std::sync::Arc<semwright_core::project_policy::ProjectPolicies>> {
    broker
        .projects()
        .ok_or_else(|| Error::unavailable("Project permissions are not configured"))
}

/// One policy row the owner can set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    Look(Option<String>),
    Edit(Option<String>),
    Effect(Effect),
}

/// How a line is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Heading,
    Text,
    Note,
}

/// A button on a line. `selected` marks the row's current setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub selected: bool,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub kind: LineKind,
    pub buttons: Vec<Button>,
}

/// What a button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    PreviousProject,
    NextProject,
    Set(RowKey, Setting),
    /// Turn a negative rule on or off in the draft.
    SetNever(Never, bool),
    /// Give a program without a driver its own rows in the draft, starting at Ask.
    AddProgram(String),
    /// Take a program's own rows out of the draft; it falls back to "Other applications".
    RemoveProgram(String),
    Save,
    Discard,
    ConfirmPending,
    KeepCurrent,
    Resume(String),
    Suspend(String),
    Revoke(String),
}

/// What the window shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Screen {
    pub title: String,
    pub lines: Vec<Line>,
}

impl Screen {
    pub fn action(&self, line: usize, button: usize) -> Option<&Action> {
        Some(&self.lines.get(line)?.buttons.get(button)?.action)
    }
}

fn line(kind: LineKind, text: impl Into<String>) -> Line {
    Line {
        text: text.into(),
        kind,
        buttons: Vec::new(),
    }
}

fn button(label: &str, action: Action) -> Button {
    Button {
        label: label.into(),
        selected: false,
        action,
    }
}

fn setting_label(setting: Setting) -> &'static str {
    match setting {
        Setting::Allow => "Allow",
        Setting::Ask => "Ask",
        Setting::Deny => "Deny",
    }
}

/// Rows in display order, grouped.
const GROUPS: [(&str, &[Effect]); 5] = [
    (
        "Files",
        &[
            Effect::CreateFile,
            Effect::ModifyFile,
            Effect::OverwriteFile,
            Effect::DeleteFile,
            Effect::OutsideProject,
        ],
    ),
    ("Output", &[Effect::Render, Effect::Export]),
    ("Screen", &[Effect::HandOverImage]),
    (
        "Code, publishing and extensions",
        &[Effect::RunCode, Effect::Publish, Effect::Install],
    ),
    (
        "Sharing the desktop with you",
        &[
            Effect::Clipboard,
            Effect::TakeFocus,
            Effect::PointerInput,
            Effect::KeyboardInput,
        ],
    ),
];

fn effect_text(effect: Effect) -> &'static str {
    match effect {
        Effect::CreateFile => "Create new files in the project",
        Effect::ModifyFile => "Change existing files",
        Effect::OverwriteFile => "Overwrite files",
        Effect::DeleteFile => "Delete files",
        Effect::OutsideProject => "Reach outside the project folder",
        Effect::Render => "Render",
        Effect::Export => "Export",
        Effect::HandOverImage => "Hand a screen image to the agent",
        Effect::RunCode => "Run code",
        Effect::Publish => "Publish",
        Effect::Install => "Install extensions",
        Effect::Clipboard => "Use the clipboard",
        Effect::TakeFocus => "Bring a window to the front",
        Effect::PointerInput => "Move the pointer and click",
        Effect::KeyboardInput => "Type on the keyboard",
    }
}

/// The guarantee a row can back. Rows about the screen and desktop input are visual
/// interaction; the rest are decided on typed operations.
pub fn row_guarantee(key: &RowKey) -> Guarantee {
    match key {
        RowKey::Effect(
            Effect::HandOverImage
            | Effect::Clipboard
            | Effect::TakeFocus
            | Effect::PointerInput
            | Effect::KeyboardInput,
        ) => Guarantee::VisualInteraction,
        RowKey::Look(Some(app)) | RowKey::Edit(Some(app)) if is_program(app) => {
            Guarantee::VisualInteraction
        }
        _ => Guarantee::TypedOperation,
    }
}

/// Whether a policy application is a program without a driver (`exe:` or `package:`), named
/// by what the platform read from the running process.
pub fn is_program(app: &str) -> bool {
    app.starts_with("exe:") || app.starts_with("package:")
}

/// How an application is named in the window: the short program name for programs, the
/// driver's application name otherwise.
pub fn app_name(app: &str) -> String {
    if is_program(app) {
        shown(&app_label(app))
    } else {
        shown(app)
    }
}

/// Changes in a program without a driver are free-form input, which always asks, so its
/// "change" row offers only Ask and Deny.
fn allows_allow(key: &RowKey) -> bool {
    match key {
        RowKey::Effect(effect) => effect.delegable(),
        RowKey::Edit(Some(app)) => !is_program(app),
        _ => true,
    }
}

fn setting_of(policy: &ProjectPolicy, key: &RowKey) -> Setting {
    let access = |app: &Option<String>| -> &AppAccess {
        app.as_ref()
            .and_then(|app| policy.apps.get(app))
            .unwrap_or(&policy.other_apps)
    };
    match key {
        RowKey::Look(app) => access(app).look,
        RowKey::Edit(app) => access(app).edit,
        RowKey::Effect(effect) => policy.effects.get(effect).copied().unwrap_or_default(),
    }
}

/// Change one row of `policy`. Allowing an effect that cannot be delegated is refused.
pub fn set_row(policy: &mut ProjectPolicy, key: &RowKey, setting: Setting) -> Result<()> {
    if setting == Setting::Allow && !allows_allow(key) {
        return Err(Error::invalid(match key {
            RowKey::Edit(_) => {
                "Changes in a program without a driver always ask; they can only ask or be denied"
            }
            _ => "Deleting, running code, publishing and installing can only ask or be denied",
        }));
    }
    let access = |policy: &mut ProjectPolicy, app: &Option<String>| -> Result<()> {
        if let Some(app) = app
            && !policy.apps.contains_key(app)
        {
            return Err(Error::invalid("That application is not in this policy"));
        }
        Ok(())
    };
    match key {
        RowKey::Look(app) | RowKey::Edit(app) => {
            access(policy, app)?;
            let entry = match app {
                Some(app) => policy.apps.get_mut(app).expect("checked above"),
                None => &mut policy.other_apps,
            };
            if matches!(key, RowKey::Look(_)) {
                entry.look = setting;
            } else {
                entry.edit = setting;
            }
        }
        RowKey::Effect(effect) => {
            policy.effects.insert(*effect, setting);
        }
    }
    policy.validate()
}

/// Give a program without a driver its own rows, starting at Ask for both. Only program names
/// (`exe:`, `package:`) can be added here; driver applications come with their driver.
pub fn add_program(policy: &mut ProjectPolicy, app: &str) -> Result<()> {
    if !is_program(app) {
        return Err(Error::invalid(
            "Only programs without a driver can be added here",
        ));
    }
    if policy.apps.contains_key(app) {
        return Ok(());
    }
    policy.apps.insert(
        app.to_string(),
        AppAccess {
            look: Setting::Ask,
            edit: Setting::Ask,
            ..AppAccess::default()
        },
    );
    policy.validate()
}

/// Take a program's own rows out; it falls back to the rows for other applications. A
/// "Never use" rule for it stays.
pub fn remove_program(policy: &mut ProjectPolicy, app: &str) -> Result<()> {
    if !is_program(app) {
        return Err(Error::invalid(
            "Rows for an application with a driver cannot be removed here",
        ));
    }
    policy.apps.remove(app);
    policy.validate()
}

fn row(policy: &ProjectPolicy, key: RowKey, text: &str) -> Line {
    let current = setting_of(policy, &key);
    let guarantee = row_guarantee(&key);
    let mut choices = vec![Setting::Ask, Setting::Deny];
    if allows_allow(&key) {
        choices.insert(0, Setting::Allow);
    }
    Line {
        text: format!("{text}  ·  {}", guarantee.label()),
        kind: LineKind::Text,
        buttons: choices
            .into_iter()
            .map(|setting| Button {
                label: setting_label(setting).into(),
                selected: setting == current,
                action: Action::Set(key.clone(), setting),
            })
            .collect(),
    }
}

fn ago(now: u64, then: u64) -> String {
    let days = now.saturating_sub(then) / DAY;
    match days {
        0 => "today".into(),
        1 => "yesterday".into(),
        days => format!("{days} days ago"),
    }
}

/// Whether a rule has gone unused for [`REVIEW_AFTER_DAYS`] (counting from when it was saved
/// if it was never used).
pub fn needs_review(rule: &Rule, now: u64) -> bool {
    let since = rule.last_used.unwrap_or(rule.created);
    now.saturating_sub(since) >= REVIEW_AFTER_DAYS * DAY
}

fn rule_lines(rule: &Rule, now: u64) -> Vec<Line> {
    let state = match rule.state {
        RuleState::Active => "Active",
        RuleState::Suspended => "Suspended",
        RuleState::Review => "Review",
    };
    let used = match rule.last_used {
        Some(last) => format!("used {} times, last {}", rule.uses, ago(now, last)),
        None => "never used".into(),
    };
    let mut meta = format!("{state} · {used} · {}", Guarantee::TypedOperation.label());
    if let Some(reason) = &rule.stopped_because {
        meta.push_str(&format!(" · {}", shown(reason)));
    }
    if rule.state == RuleState::Active && needs_review(rule, now) {
        meta.push_str(&format!(
            " · unused for {REVIEW_AFTER_DAYS} days, review it"
        ));
    }
    let mut buttons = Vec::new();
    match rule.state {
        RuleState::Active => buttons.push(button("Suspend", Action::Suspend(rule.id.clone()))),
        RuleState::Suspended => buttons.push(button("Resume", Action::Resume(rule.id.clone()))),
        // It is written for the earlier version of the integration, so it cannot work again.
        RuleState::Review => meta.push_str(&format!(
            ". To allow this again, choose \"{REMEMBER}\" the next time Semwright asks, and revoke this rule"
        )),
    }
    buttons.push(button("Revoke", Action::Revoke(rule.id.clone())));
    vec![
        Line {
            text: shown(&rule.describe()),
            kind: LineKind::Text,
            buttons,
        },
        line(LineKind::Note, meta),
    ]
}

/// The short summary shown when the window opens.
pub fn summary(policy: &ProjectPolicy, now: u64) -> String {
    let active = policy
        .rules
        .iter()
        .filter(|rule| rule.state == RuleState::Active);
    let in_use = active
        .clone()
        .filter(|rule| !needs_review(rule, now))
        .count();
    let unused = active.filter(|rule| needs_review(rule, now)).count();
    let changed = policy
        .rules
        .iter()
        .filter(|rule| rule.state == RuleState::Review)
        .count();
    format!(
        "{in_use} rules in use, {unused} unused for {REVIEW_AFTER_DAYS} days, {changed} waiting for review after an integration changed."
    )
}

/// The window's state between presses: which project is shown and unsaved row edits.
#[derive(Debug, Default)]
pub struct Editor {
    pub projects: Vec<String>,
    pub index: usize,
    /// Row edits not saved yet, on top of the confirmed policy they started from.
    pub draft: Option<(ProjectPolicy, ProjectPolicy)>,
    /// The project as the window shows it now. A press decides about this and nothing newer.
    pub seen: Option<Loaded>,
    /// The result of the last action, shown at the top.
    pub message: Option<String>,
}

impl Editor {
    fn project(&self) -> Option<&str> {
        self.projects.get(self.index).map(String::as_str)
    }

    /// Reread the project list and build the screen.
    pub fn screen(&mut self, backend: &dyn PermissionsBackend, now: u64) -> Screen {
        match backend.ids() {
            Ok(ids) => self.projects = ids,
            Err(error) => self.message = Some(error.to_string()),
        }
        if self.index >= self.projects.len() {
            self.index = self.projects.len().saturating_sub(1);
        }
        let mut lines = Vec::new();
        if let Some(message) = &self.message {
            lines.push(line(LineKind::Note, shown(message)));
        }
        let Some(project) = self.project().map(str::to_string) else {
            lines.push(line(
                LineKind::Text,
                "No project has permissions yet. Semwright asks how to start the first time an agent works in a project.",
            ));
            lines.push(line(LineKind::Note, INTEGRATED_NOTICE));
            return Screen {
                title: "Semwright permissions".into(),
                lines,
            };
        };
        let mut switcher = line(
            LineKind::Note,
            format!("Project {} of {}", self.index + 1, self.projects.len()),
        );
        if self.projects.len() > 1 {
            switcher.buttons = vec![
                button("Previous", Action::PreviousProject),
                button("Next", Action::NextProject),
            ];
        }
        lines.push(switcher);
        self.seen = None;
        let loaded = match backend.load(&project) {
            Ok(loaded) => loaded,
            Err(error) => {
                lines.push(line(
                    LineKind::Text,
                    format!(
                        "The policy of {project} cannot be read: {}",
                        shown(&error.to_string())
                    ),
                ));
                return Screen {
                    title: format!("Semwright permissions: {project}"),
                    lines,
                };
            }
        };
        if let Some(problem) = backend.working_problem(&project) {
            lines.push(line(
                LineKind::Note,
                format!("The edited policy file is ignored: {}", shown(&problem)),
            ));
        }
        self.seen = Some(loaded.clone());
        let title;
        match loaded {
            Loaded::Missing => {
                title = format!("Semwright permissions: {project}");
                lines.push(line(LineKind::Text, "This project has no policy."));
            }
            Loaded::Pending {
                active,
                proposed,
                changes,
            } => {
                title = format!("Semwright permissions: {}", shown(&proposed.name));
                lines.push(line(LineKind::Heading, "Changes waiting for you"));
                lines.push(line(
                    LineKind::Text,
                    "These changes add authority. Nothing changes until you confirm them.",
                ));
                lines.extend(change_lines(&changes));
                let mut decide = line(LineKind::Text, "");
                decide.buttons = vec![button("Confirm changes", Action::ConfirmPending)];
                if active.is_some() {
                    decide
                        .buttons
                        .push(button("Keep current policy", Action::KeepCurrent));
                }
                lines.push(decide);
                lines.push(line(LineKind::Heading, "Proposed policy"));
                lines.extend(policy_lines(&proposed, now, false, &[]));
            }
            Loaded::Confirmed(confirmed) => {
                title = format!("Semwright permissions: {}", shown(&confirmed.name));
                let edited = match &self.draft {
                    Some((base, draft)) if base.digest().ok() == confirmed.digest().ok() => {
                        draft.clone()
                    }
                    _ => {
                        self.draft = None;
                        (*confirmed).clone()
                    }
                };
                if let Some(reason) = &confirmed.held {
                    lines.push(line(
                        LineKind::Heading,
                        format!(
                            "On hold: {}. Every operation asks until you confirm the policy again.",
                            shown(reason)
                        ),
                    ));
                    let mut again = line(LineKind::Text, "");
                    again.buttons = vec![button("Confirm again", Action::Save)];
                    lines.push(again);
                }
                if self.draft.is_some() {
                    lines.push(line(LineKind::Heading, "Unsaved changes"));
                    lines.extend(change_lines(&confirmed.changes_to(&edited)));
                    lines.extend(unchanged_rows(&confirmed, &edited));
                    let mut save = line(LineKind::Text, "");
                    save.buttons = vec![
                        button("Save changes", Action::Save),
                        button("Discard", Action::Discard),
                    ];
                    lines.push(save);
                }
                lines.extend(policy_lines(&edited, now, true, &backend.seen_apps()));
            }
        }
        lines.push(line(LineKind::Heading, "Outside Semwright"));
        lines.push(line(LineKind::Note, INTEGRATED_NOTICE));
        Screen { title, lines }
    }

    /// Apply the action behind a real click. Returns the screen to show next.
    pub fn press(&mut self, backend: &dyn PermissionsBackend, action: &Action, now: u64) -> Screen {
        self.message = None;
        if let Err(error) = self.apply(backend, action) {
            self.message = Some(error.to_string());
        }
        self.screen(backend, now)
    }

    /// Change the draft that starts from `confirmed`. A draft equal to it is dropped.
    fn edit(
        &mut self,
        confirmed: ProjectPolicy,
        change: impl FnOnce(&mut ProjectPolicy) -> Result<()>,
    ) -> Result<()> {
        let mut draft = match self.draft.take() {
            Some((_, draft)) => draft,
            None => confirmed.clone(),
        };
        let kept = draft.clone();
        if let Err(error) = change(&mut draft) {
            if kept != confirmed {
                self.draft = Some((confirmed, kept));
            }
            return Err(error);
        }
        if draft != confirmed {
            self.draft = Some((confirmed, draft));
        }
        Ok(())
    }

    fn apply(&mut self, backend: &dyn PermissionsBackend, action: &Action) -> Result<()> {
        let count = self.projects.len().max(1);
        match action {
            Action::PreviousProject => {
                self.draft = None;
                self.index = (self.index + count - 1) % count;
                return Ok(());
            }
            Action::NextProject => {
                self.draft = None;
                self.index = (self.index + 1) % count;
                return Ok(());
            }
            _ => {}
        }
        let project = self
            .project()
            .map(str::to_string)
            .ok_or_else(|| Error::invalid("No project is shown"))?;
        let seen = self.seen.clone().ok_or_else(changed)?;
        match (action, seen.clone()) {
            (Action::Set(key, setting), Loaded::Confirmed(confirmed)) => {
                self.edit(*confirmed, |draft| set_row(draft, key, *setting))?;
            }
            (Action::SetNever(never, on), Loaded::Confirmed(confirmed)) => {
                self.edit(*confirmed, |draft| {
                    if *on {
                        draft.never.insert(never.clone());
                    } else {
                        draft.never.remove(never);
                    }
                    Ok(())
                })?;
            }
            (Action::AddProgram(app), Loaded::Confirmed(confirmed)) => {
                self.edit(*confirmed, |draft| add_program(draft, app))?;
            }
            (Action::RemoveProgram(app), Loaded::Confirmed(confirmed)) => {
                self.edit(*confirmed, |draft| remove_program(draft, app))?;
            }
            (Action::Save, Loaded::Confirmed(confirmed)) => {
                let mut policy = match self.draft.take() {
                    Some((_, draft)) => draft,
                    None => (*confirmed).clone(),
                };
                policy.held = None;
                backend.confirm(&seen, &policy)?;
                self.message = Some("Saved.".into());
            }
            (Action::Discard, _) => self.draft = None,
            (Action::ConfirmPending, Loaded::Pending { proposed, .. }) => {
                backend.confirm(&seen, &proposed)?;
                self.message = Some("Confirmed.".into());
            }
            (
                Action::KeepCurrent,
                Loaded::Pending {
                    active: Some(active),
                    ..
                },
            ) => {
                backend.confirm(&seen, &active)?;
                self.message = Some("Kept the current policy.".into());
            }
            (Action::Suspend(rule), Loaded::Confirmed(_)) => {
                backend.suspend(&project, rule)?;
                self.message = Some("Rule suspended.".into());
            }
            (Action::Revoke(rule), Loaded::Confirmed(_)) => {
                backend.revoke(&project, rule)?;
                self.message = Some("Rule revoked.".into());
            }
            (Action::Resume(rule), Loaded::Confirmed(confirmed)) => {
                let mut policy = (*confirmed).clone();
                let entry = policy
                    .rules
                    .iter_mut()
                    .find(|entry| entry.id == *rule)
                    .ok_or_else(|| Error::invalid("That rule no longer exists"))?;
                if entry.state == RuleState::Review {
                    return Err(changed());
                }
                entry.state = RuleState::Active;
                entry.stopped_because = None;
                backend.confirm(&seen, &policy)?;
                // Its program or folder may still be a different one.
                let resumed = matches!(backend.load(&project)?, Loaded::Confirmed(now) if now
                    .rules
                    .iter()
                    .any(|entry| entry.id == *rule && entry.state == RuleState::Active));
                self.message = Some(
                    if resumed {
                        "Rule resumed."
                    } else {
                        "The rule stopped again: what it depends on is still different. See the reason next to it."
                    }
                    .into(),
                );
            }
            _ => {
                return Err(changed());
            }
        }
        Ok(())
    }
}

fn changed() -> Error {
    Error::invalid("The policy changed while the window was open; look again")
}

fn change_lines(changes: &[Change]) -> Vec<Line> {
    changes
        .iter()
        .map(|change| {
            line(
                LineKind::Text,
                if change.widens {
                    format!("Adds authority: {}", shown(&change.text))
                } else {
                    shown(&change.text)
                },
            )
        })
        .collect()
}

/// Applications whose rows were added or removed without changing what is allowed, which the
/// list of changes leaves out. Without these lines the owner would save something unsaid.
fn unchanged_rows(confirmed: &ProjectPolicy, edited: &ProjectPolicy) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut compare = |from: &ProjectPolicy, to: &ProjectPolicy, what: &str| {
        for (app, access) in &to.apps {
            let other = &from.other_apps;
            if !from.apps.contains_key(app)
                && (access.look, access.edit) == (other.look, other.edit)
            {
                lines.push(line(
                    LineKind::Text,
                    format!("{}: {what}; what it allows stays the same", app_name(app)),
                ));
            }
        }
    };
    compare(confirmed, edited, "gets its own rows");
    compare(edited, confirmed, "loses its own rows");
    lines
}

/// The negative rules Semwright can enforce, always offered, in this order.
pub const NEVER_CHOICES: [Never; 7] = [
    Never::Delete,
    Never::Overwrite,
    Never::OutsideProject,
    Never::Publish,
    Never::RunCode,
    Never::Install,
    Never::Clipboard,
];

/// How a negative rule reads in the window.
pub fn never_text(never: &Never) -> String {
    match never {
        Never::Delete => "Never delete".into(),
        Never::Overwrite => "Never overwrite existing files".into(),
        Never::OutsideProject => "Never leave the project folder".into(),
        Never::Publish => "Never publish".into(),
        Never::RunCode => "Never run code".into(),
        Never::Install => "Never install extensions".into(),
        Never::Clipboard => "Never use the clipboard".into(),
        Never::App(app) => format!("Never use {}", app_name(app)),
        Never::Command(command) => format!("Never run {}", shown(command)),
    }
}

/// What a negative rule can promise: the same as the row about the same thing.
fn never_guarantee(never: &Never) -> Guarantee {
    match never {
        Never::Clipboard => row_guarantee(&RowKey::Effect(Effect::Clipboard)),
        Never::App(app) => row_guarantee(&RowKey::Edit(Some(app.clone()))),
        Never::Command(command)
            if [
                "ui.",
                "input.",
                "pointer.",
                "screen.",
                "clipboard.",
                "window.",
            ]
            .iter()
            .any(|family| command.starts_with(family)) =>
        {
            Guarantee::VisualInteraction
        }
        Never::Delete
        | Never::Overwrite
        | Never::OutsideProject
        | Never::Publish
        | Never::RunCode
        | Never::Install
        | Never::Command(_) => Guarantee::TypedOperation,
    }
}

fn never_line(policy: &ProjectPolicy, never: Never) -> Line {
    let on = policy.never.contains(&never);
    Line {
        text: format!(
            "{}  ·  {}",
            never_text(&never),
            never_guarantee(&never).label()
        ),
        kind: LineKind::Text,
        buttons: vec![
            Button {
                label: "On".into(),
                selected: on,
                action: Action::SetNever(never.clone(), true),
            },
            Button {
                label: "Off".into(),
                selected: !on,
                action: Action::SetNever(never, false),
            },
        ],
    }
}

/// Rows for programs without a driver, then the programs operations touched that have no row
/// yet, each with a button to add one.
fn program_lines(policy: &ProjectPolicy, seen: &[SeenApp]) -> Vec<Line> {
    let programs: Vec<&String> = policy.apps.keys().filter(|app| is_program(app)).collect();
    let unlisted: Vec<&SeenApp> = seen
        .iter()
        .filter(|seen| is_program(&seen.app) && !policy.apps.contains_key(&seen.app))
        .collect();
    if programs.is_empty() && unlisted.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![
        line(LineKind::Heading, "Programs without a driver"),
        line(
            LineKind::Note,
            "Semwright sees these through their windows and UI elements. Changes in them are typed or clicked like a person would, so they always ask or are denied.",
        ),
    ];
    for app in programs {
        let name = app_name(app);
        let mut title = line(LineKind::Text, format!("{name}  ({})", program_path(app)));
        title.buttons = vec![button("Remove rows", Action::RemoveProgram(app.clone()))];
        lines.push(title);
        lines.push(row(
            policy,
            RowKey::Look(Some(app.clone())),
            &format!("{name}: look"),
        ));
        lines.push(row(
            policy,
            RowKey::Edit(Some(app.clone())),
            &format!("{name}: change"),
        ));
    }
    if !unlisted.is_empty() {
        lines.push(line(
            LineKind::Note,
            "Used since Semwright started, now under \"Other applications\":",
        ));
        for seen in unlisted {
            let mut entry = line(
                LineKind::Text,
                format!("{}  ({})", shown(&seen.label), program_path(&seen.app)),
            );
            entry.buttons = vec![button("Add rows", Action::AddProgram(seen.app.clone()))];
            lines.push(entry);
        }
    }
    lines
}

/// The executable path or package family a program name holds.
fn program_path(app: &str) -> String {
    shown_folder(
        app.strip_prefix("exe:")
            .or_else(|| app.strip_prefix("package:"))
            .unwrap_or(app),
    )
}

/// The "Never" section: fixed choices, one per listed application, then any other negative
/// rule the policy file holds (which can only be turned off here).
fn never_lines(policy: &ProjectPolicy) -> Vec<Line> {
    let mut lines = vec![
        line(LineKind::Heading, "Never"),
        line(
            LineKind::Note,
            "A rule here wins over every row, remembered rule, permission and approval. It applies to commands whose effect Semwright knows: clicks and typing in an application follow the rows above, unless a rule says never to use that program.",
        ),
    ];
    for never in NEVER_CHOICES {
        lines.push(never_line(policy, never));
    }
    for app in policy.apps.keys() {
        lines.push(never_line(policy, Never::App(app.clone())));
    }
    for never in &policy.never {
        let offered = NEVER_CHOICES.contains(never)
            || matches!(never, Never::App(app) if policy.apps.contains_key(app));
        if !offered {
            lines.push(never_line(policy, never.clone()));
        }
    }
    lines.push(line(LineKind::Note, INTEGRATED_NOTICE));
    lines
}

fn policy_lines(policy: &ProjectPolicy, now: u64, editable: bool, seen: &[SeenApp]) -> Vec<Line> {
    let mut lines = vec![
        line(
            LineKind::Note,
            format!("Folder: {}", shown_folder(&policy.root)),
        ),
        line(LineKind::Note, summary(policy, now)),
        line(LineKind::Heading, "Applications"),
    ];
    for app in policy.apps.keys().filter(|app| !is_program(app)) {
        lines.push(row(
            policy,
            RowKey::Look(Some(app.clone())),
            &format!("{}: look", shown(app)),
        ));
        lines.push(row(
            policy,
            RowKey::Edit(Some(app.clone())),
            &format!("{}: change", shown(app)),
        ));
    }
    lines.extend(program_lines(policy, seen));
    lines.push(row(policy, RowKey::Look(None), "Other applications: look"));
    lines.push(row(
        policy,
        RowKey::Edit(None),
        "Other applications: change",
    ));
    for (heading, effects) in GROUPS {
        lines.push(line(LineKind::Heading, heading));
        for effect in effects {
            lines.push(row(policy, RowKey::Effect(*effect), effect_text(*effect)));
        }
    }
    lines.push(line(
        LineKind::Note,
        "Deleting, running code, publishing and installing can only ask or be denied.",
    ));
    lines.extend(never_lines(policy));
    lines.push(line(LineKind::Heading, "Remembered rules"));
    if policy.rules.is_empty() {
        lines.push(line(
            LineKind::Note,
            "None yet. Choose \"Remember for this project\" on an approval to add one.",
        ));
    }
    for rule in &policy.rules {
        lines.extend(rule_lines(rule, now));
    }
    if !editable {
        for line in &mut lines {
            line.buttons.clear();
        }
    }
    lines
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use semwright_policy::{ProjectRequest, ProjectStore};
    use semwright_types::Risk;
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    /// A backend over a real store, without a broker.
    pub(crate) struct StoreBackend {
        store: ProjectStore,
        calls: Mutex<Vec<String>>,
        seen: Mutex<Vec<SeenApp>>,
        /// What the broker would check a saved policy against.
        conditions: Mutex<Option<semwright_policy::Conditions>>,
    }

    impl PermissionsBackend for StoreBackend {
        fn ids(&self) -> Result<Vec<String>> {
            self.store.ids()
        }
        fn load(&self, project: &str) -> Result<Loaded> {
            self.store.load(project)
        }
        fn working_problem(&self, project: &str) -> Option<String> {
            self.store.working_problem(project)
        }
        fn confirm(&self, seen: &Loaded, policy: &ProjectPolicy) -> Result<()> {
            if !self.store.load(&policy.id)?.same_as(seen)? {
                return Err(changed());
            }
            self.calls.lock().unwrap().push("confirm".into());
            self.store.confirm(policy)?;
            if let Some(conditions) = self.conditions.lock().unwrap().as_ref() {
                let mut policy = policy.clone();
                policy.revalidate(conditions);
                self.store.save_narrowing(&policy)?;
            }
            Ok(())
        }
        fn suspend(&self, project: &str, rule: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("suspend {rule}"));
            let Loaded::Confirmed(mut policy) = self.store.load(project)? else {
                panic!("confirmed policy expected");
            };
            policy.suspend(rule, "Suspended by the owner")?;
            self.store.save_narrowing(&policy)
        }
        fn revoke(&self, project: &str, rule: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("revoke {rule}"));
            let Loaded::Confirmed(mut policy) = self.store.load(project)? else {
                panic!("confirmed policy expected");
            };
            policy.revoke(rule)?;
            self.store.save_narrowing(&policy)
        }
        fn seen_apps(&self) -> Vec<SeenApp> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl StoreBackend {
        /// A store holding one proposal that waits for the owner.
        pub(crate) fn with_pending(id: &str) -> (std::sync::Arc<Self>, tempfile::TempDir) {
            let dir = private_dir();
            let store = ProjectStore::new(dir.path());
            let proposed = ProjectPolicy::start_working(id, id, "/project", Vec::new()).unwrap();
            store.propose(&proposed).unwrap();
            let backend = StoreBackend {
                store,
                calls: Mutex::default(),
                seen: Mutex::default(),
                conditions: Mutex::default(),
            };
            (std::sync::Arc::new(backend), dir)
        }

        pub(crate) fn add_confirmed(&self, id: &str) {
            let policy = ProjectPolicy::start_working(id, id, "/other", Vec::new()).unwrap();
            self.store.confirm(&policy).unwrap();
        }

        pub(crate) fn confirmed(&self, id: &str) -> Option<ProjectPolicy> {
            match self.store.load(id).unwrap() {
                Loaded::Confirmed(policy) => Some(*policy),
                _ => None,
            }
        }
    }

    const NOW: u64 = 100 * DAY;

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    fn backend(dir: &tempfile::TempDir) -> StoreBackend {
        let store = ProjectStore::new(dir.path());
        let mut policy =
            ProjectPolicy::start_working("robot", "RobotGame", "/robot", vec!["blender".into()])
                .unwrap();
        let effects = BTreeSet::from([Effect::CreateFile, Effect::Export]);
        let request = ProjectRequest {
            command: "driver.blender.export.gltf",
            risk: Risk::MutatingReversible,
            app: Some("blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: Some("outputs/robot.glb"),
            effects: &effects,
        };
        let mut rule = Rule::from_request(&request, "r1", "approval card", NOW - 40 * DAY).unwrap();
        rule.last_used = Some(NOW - 35 * DAY);
        rule.uses = 3;
        policy.remember(rule).unwrap();
        store.confirm(&policy).unwrap();
        StoreBackend {
            store,
            calls: Mutex::default(),
            seen: Mutex::default(),
            conditions: Mutex::default(),
        }
    }

    fn find<'a>(screen: &'a Screen, text: &str) -> (usize, &'a Line) {
        screen
            .lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.text.contains(text))
            .unwrap_or_else(|| panic!("no line with {text:?}"))
    }

    #[test]
    fn every_saved_rule_is_listed_with_state_use_and_label() {
        let dir = private_dir();
        let backend = backend(&dir);
        let screen = Editor::default().screen(&backend, NOW);
        let (index, rule) = find(&screen, "driver.blender.export.gltf");
        assert_eq!(
            rule.buttons
                .iter()
                .map(|b| b.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Suspend", "Revoke"]
        );
        let meta = &screen.lines[index + 1].text;
        assert!(meta.contains("Active"));
        assert!(meta.contains("used 3 times, last 35 days ago"));
        assert!(meta.contains("Typed operation"));
        assert!(meta.contains("review it"));
        assert!(
            find(&screen, "rules in use")
                .1
                .text
                .starts_with("0 rules in use, 1 unused")
        );
        assert!(find(&screen, "can still").1.kind == LineKind::Note);
    }

    const NOTEPAD: &str = r"exe:c:\windows\system32\notepad.exe";

    fn buttons(line: &Line) -> Vec<&str> {
        line.buttons.iter().map(|b| b.label.as_str()).collect()
    }

    #[test]
    fn a_program_without_a_driver_gets_rows_that_cannot_allow_changes() {
        let dir = private_dir();
        let backend = backend(&dir);
        backend.seen.lock().unwrap().push(SeenApp {
            app: NOTEPAD.into(),
            label: "notepad.exe".into(),
            last_seen: NOW - 60,
        });
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        let (index, offer) = find(&screen, "notepad.exe  (c:\\windows\\system32\\notepad.exe)");
        assert_eq!(buttons(offer), ["Add rows"]);
        assert!(find(&screen, "Programs without a driver").1.kind == LineKind::Heading);

        // Adding drafts Ask for both rows; nothing is saved yet.
        let screen = editor.press(
            &backend,
            &screen.lines[index].buttons[0].action.clone(),
            NOW,
        );
        assert!(
            !backend
                .confirmed("robot")
                .unwrap()
                .apps
                .contains_key(NOTEPAD)
        );
        let (_, look) = find(&screen, "notepad.exe: look");
        assert_eq!(buttons(look), ["Allow", "Ask", "Deny"]);
        assert!(look.text.contains(Guarantee::VisualInteraction.label()));
        let (_, change) = find(&screen, "notepad.exe: change");
        assert_eq!(buttons(change), ["Ask", "Deny"]);
        assert!(change.buttons[0].selected);
        assert!(find(&screen, "Never use notepad.exe").1.buttons.len() == 2);

        // Allowing changes is refused even when asked for directly.
        let mut draft = backend.confirmed("robot").unwrap();
        add_program(&mut draft, NOTEPAD).unwrap();
        assert!(
            set_row(
                &mut draft,
                &RowKey::Edit(Some(NOTEPAD.into())),
                Setting::Allow
            )
            .is_err()
        );
        assert!(add_program(&mut draft, "org.example.Editor").is_err());

        let screen = editor.press(
            &backend,
            &Action::Set(RowKey::Look(Some(NOTEPAD.into())), Setting::Allow),
            NOW,
        );
        assert!(
            screen
                .lines
                .iter()
                .any(|line| buttons(line).contains(&"Save changes"))
        );
        editor.press(&backend, &Action::Save, NOW);
        let saved = backend.confirmed("robot").unwrap();
        assert_eq!(saved.apps[NOTEPAD].look, Setting::Allow);
        assert_eq!(saved.apps[NOTEPAD].edit, Setting::Ask);

        // Removing the rows puts the program back under "Other applications" and offers it again.
        let screen = editor.press(&backend, &Action::RemoveProgram(NOTEPAD.into()), NOW);
        assert_eq!(
            buttons(find(&screen, "c:\\windows\\system32\\notepad.exe)").1),
            ["Add rows"]
        );
        assert!(remove_program(&mut draft, "blender").is_err());
    }

    #[test]
    fn never_rules_are_drafted_and_apply_only_on_save() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        for never in NEVER_CHOICES {
            let (_, row) = find(&screen, &never_text(&never));
            assert_eq!(row.buttons[1].label, "Off");
            assert!(row.buttons[1].selected);
        }
        let (index, app) = find(&screen, "Never use blender");
        assert!(app.buttons[1].selected);
        let on = screen.action(index, 0).unwrap().clone();
        let screen = editor.press(&backend, &on, NOW);
        assert!(find(&screen, "Never use blender").1.buttons[0].selected);
        let confirmed = |backend: &StoreBackend| match backend.load("robot").unwrap() {
            Loaded::Confirmed(policy) => *policy,
            _ => unreachable!(),
        };
        assert!(confirmed(&backend).never.is_empty());
        let (index, _) = find(&screen, "Never delete");
        let screen = editor.press(&backend, &screen.action(index, 0).unwrap().clone(), NOW);
        let (line, button) = screen
            .lines
            .iter()
            .enumerate()
            .find_map(|(line, item)| {
                item.buttons
                    .iter()
                    .position(|b| b.label == "Save changes")
                    .map(|button| (line, button))
            })
            .unwrap();
        editor.press(&backend, &screen.action(line, button).unwrap().clone(), NOW);
        assert_eq!(
            confirmed(&backend).never,
            [Never::Delete, Never::App("blender".into())].into()
        );
    }

    #[test]
    fn a_never_rule_from_the_file_can_be_turned_off() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut policy = match backend.load("robot").unwrap() {
            Loaded::Confirmed(policy) => *policy,
            _ => unreachable!(),
        };
        policy
            .never
            .insert(Never::Command("driver.blender.render".into()));
        backend.store.confirm(&policy).unwrap();
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        let (index, row) = find(&screen, "Never run driver.blender.render");
        assert!(row.buttons[0].selected);
        assert_eq!(row.buttons[1].label, "Off");
        let off = screen.action(index, 1).unwrap().clone();
        editor.press(&backend, &off, NOW);
        editor.press(&backend, &Action::Save, NOW);
        let Loaded::Confirmed(saved) = backend.load("robot").unwrap() else {
            unreachable!()
        };
        assert!(saved.never.is_empty());
    }

    #[test]
    fn negative_rules_say_what_they_can_recognise() {
        let dir = private_dir();
        let backend = backend(&dir);
        let screen = Editor::default().screen(&backend, NOW);
        assert!(find(&screen, "clicks and typing").1.kind == LineKind::Note);
        for (text, guarantee) in [
            ("Never delete", Guarantee::TypedOperation),
            ("Never publish", Guarantee::TypedOperation),
            ("Never use blender", Guarantee::TypedOperation),
            ("Never use the clipboard", Guarantee::VisualInteraction),
        ] {
            let row = find(&screen, text).1;
            assert_eq!(row.text, format!("{text}  ·  {}", guarantee.label()));
        }
        assert_eq!(
            never_guarantee(&Never::Command("ui.invoke".into())),
            Guarantee::VisualInteraction
        );
    }

    #[test]
    fn rows_that_cannot_be_delegated_offer_no_allow() {
        let dir = private_dir();
        let backend = backend(&dir);
        let screen = Editor::default().screen(&backend, NOW);
        let (_, delete) = find(&screen, "Delete files");
        assert!(delete.buttons.iter().all(|b| b.label != "Allow"));
        let (_, create) = find(&screen, "Create new files");
        assert_eq!(create.buttons[0].label, "Allow");
        assert!(create.buttons[0].selected);
        assert!(
            find(&screen, "Move the pointer")
                .1
                .text
                .contains("Visual interaction")
        );
        let mut policy = match backend.load("robot").unwrap() {
            Loaded::Confirmed(policy) => *policy,
            _ => unreachable!(),
        };
        assert!(
            set_row(
                &mut policy,
                &RowKey::Effect(Effect::RunCode),
                Setting::Allow
            )
            .is_err()
        );
    }

    #[test]
    fn row_edits_apply_only_when_saved() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        let (index, modify) = find(&screen, "Change existing files");
        let allow = modify
            .buttons
            .iter()
            .position(|b| b.label == "Allow")
            .unwrap();
        let action = screen.action(index, allow).unwrap().clone();
        let screen = editor.press(&backend, &action, NOW);
        assert!(backend.calls.lock().unwrap().is_empty());
        let (save_line, _) = find(&screen, "Unsaved changes");
        let save = screen.lines[save_line + 1..]
            .iter()
            .find_map(|line| line.buttons.iter().find(|b| b.label == "Save changes"))
            .unwrap()
            .action
            .clone();
        assert!(screen.lines[save_line + 1].text.contains("Adds authority"));
        editor.press(&backend, &save, NOW);
        assert_eq!(*backend.calls.lock().unwrap(), vec!["confirm"]);
        let Loaded::Confirmed(saved) = backend.load("robot").unwrap() else {
            panic!("confirmed policy expected");
        };
        assert_eq!(saved.effects[&Effect::ModifyFile], Setting::Allow);
    }

    #[test]
    fn rows_added_or_removed_without_a_change_are_said() {
        let dir = private_dir();
        let backend = backend(&dir);
        let paint = "exe:c:/windows/paint.exe".to_string();
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let screen = editor.press(&backend, &Action::AddProgram(paint.clone()), NOW);
        let (index, _) = find(&screen, "Unsaved changes");
        assert_eq!(
            screen.lines[index + 1].text,
            "paint.exe: gets its own rows; what it allows stays the same"
        );
        // A row that does change something is in the list of changes instead.
        let deny = Action::Set(RowKey::Look(Some(paint.clone())), Setting::Deny);
        let screen = editor.press(&backend, &deny, NOW);
        assert!(
            !screen
                .lines
                .iter()
                .any(|l| l.text.contains("its own rows;"))
        );
        assert!(screen.lines[index + 1].text.contains("ask becomes deny"));

        editor.press(&backend, &Action::Discard, NOW);
        editor.press(&backend, &Action::AddProgram(paint.clone()), NOW);
        editor.press(&backend, &Action::Save, NOW);
        let screen = editor.press(&backend, &Action::RemoveProgram(paint), NOW);
        find(&screen, "paint.exe: loses its own rows");
    }

    #[test]
    fn suspend_revoke_and_resume_go_through_the_backend() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let screen = editor.press(&backend, &Action::Suspend("r1".into()), NOW);
        let (index, _) = find(&screen, "driver.blender.export.gltf");
        assert!(screen.lines[index + 1].text.starts_with("Suspended"));
        let screen = editor.press(&backend, &Action::Resume("r1".into()), NOW);
        let (index, _) = find(&screen, "driver.blender.export.gltf");
        assert!(screen.lines[index + 1].text.starts_with("Active"));
        let screen = editor.press(&backend, &Action::Revoke("r1".into()), NOW);
        assert!(
            !screen
                .lines
                .iter()
                .any(|line| line.text.contains("export.gltf"))
        );
        assert_eq!(
            *backend.calls.lock().unwrap(),
            vec!["suspend r1", "confirm", "revoke r1"]
        );
    }

    #[test]
    fn a_proposal_is_shown_read_only_until_confirmed() {
        let dir = private_dir();
        let backend = backend(&dir);
        let proposed = ProjectPolicy::start_working("film", "Film", "/film", Vec::new()).unwrap();
        backend.store.propose(&proposed).unwrap();
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        assert_eq!(editor.projects, vec!["film", "robot"]);
        assert!(find(&screen, "Changes waiting for you").1.kind == LineKind::Heading);
        let (_, create) = find(&screen, "Create new files");
        assert!(create.buttons.is_empty());
        let screen = editor.press(&backend, &Action::ConfirmPending, NOW);
        assert!(find(&screen, "Confirmed.").1.kind == LineKind::Note);
        assert!(matches!(
            backend.load("film").unwrap(),
            Loaded::Confirmed(_)
        ));
    }

    #[test]
    fn only_the_proposal_on_screen_can_be_confirmed() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut proposed =
            ProjectPolicy::start_working("film", "Film", "/film", Vec::new()).unwrap();
        backend.store.propose(&proposed).unwrap();
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        // Another program edits the file between the look and the press.
        proposed.effects.insert(Effect::ModifyFile, Setting::Allow);
        backend.store.propose(&proposed).unwrap();
        let screen = editor.press(&backend, &Action::ConfirmPending, NOW);
        assert!(find(&screen, "look again").1.kind == LineKind::Note);
        assert!(matches!(
            backend.load("film").unwrap(),
            Loaded::Pending { active: None, .. }
        ));
        // The new text is on screen now, so it can be confirmed.
        editor.press(&backend, &Action::ConfirmPending, NOW);
        assert_eq!(
            backend.confirmed("film").unwrap().effects[&Effect::ModifyFile],
            Setting::Allow
        );
    }

    #[test]
    fn an_edit_is_not_saved_over_a_change_it_did_not_show() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let edit = Action::Set(RowKey::Effect(Effect::ModifyFile), Setting::Allow);
        editor.press(&backend, &edit, NOW);
        // A use counted meanwhile is not a change, and the draft stays.
        let mut used = backend.confirmed("robot").unwrap();
        used.rules[0].uses += 1;
        backend.store.save_narrowing(&used).unwrap();
        find(&editor.screen(&backend, NOW), "Unsaved changes");
        // The rule is revoked elsewhere before the owner saves: it must not come back.
        backend.revoke("robot", "r1").unwrap();
        let screen = editor.press(&backend, &Action::Save, NOW);
        find(&screen, "look again");
        let kept = backend.confirmed("robot").unwrap();
        assert!(kept.rules.is_empty());
        assert_eq!(kept.effects[&Effect::ModifyFile], Setting::Ask);
    }

    #[test]
    fn a_rule_stopped_by_an_update_is_not_offered_to_resume() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut policy = backend.confirmed("robot").unwrap();
        policy.rules[0].state = RuleState::Review;
        policy.rules[0].stopped_because = Some("The integration was updated".into());
        backend.store.confirm(&policy).unwrap();
        let mut editor = Editor::default();
        let screen = editor.screen(&backend, NOW);
        let (index, rule) = find(&screen, "driver.blender.export.gltf");
        let labels: Vec<_> = rule.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Revoke"]);
        assert!(screen.lines[index + 1].text.contains(REMEMBER));
        editor.press(&backend, &Action::Resume("r1".into()), NOW);
        assert_eq!(backend.confirmed("robot").unwrap(), policy);
    }

    #[test]
    fn a_rule_whose_program_is_still_another_one_does_not_claim_to_resume() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut policy = backend.confirmed("robot").unwrap();
        policy.tie_to_program("blender", "exe:/apps/blender".into());
        backend.store.confirm(&policy).unwrap();
        backend.suspend("robot", "r1").unwrap();
        *backend.conditions.lock().unwrap() = Some(semwright_policy::Conditions {
            root: policy.root.clone(),
            executables: [("blender".to_string(), "exe:/other/blender".to_string())].into(),
            provider_versions: Default::default(),
        });
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let resume = Action::Resume("r1".into());
        find(&editor.press(&backend, &resume, NOW), "stopped again");
        *backend.conditions.lock().unwrap() = None;
        find(&editor.press(&backend, &resume, NOW), "Rule resumed.");
    }

    #[test]
    fn the_window_shows_hidden_characters_as_codes() {
        let dir = private_dir();
        let backend = backend(&dir);
        let proposed = ProjectPolicy::start_working(
            "film",
            "Film\u{202e}",
            "/film\u{200b}",
            vec!["app\u{2066}".into()],
        )
        .unwrap();
        backend.store.propose(&proposed).unwrap();
        let mut held = backend.confirmed("robot").unwrap();
        held.held = Some("moved\u{202e}".into());
        backend.store.confirm(&held).unwrap();
        backend
            .store
            .save_narrowing(&{
                held.suspend("r1", "stopped\u{202e}").unwrap();
                held
            })
            .unwrap();
        let mut editor = Editor {
            index: 1,
            ..Default::default()
        };
        let screen = editor.screen(&backend, NOW);
        find(&screen, r"On hold: moved\u{202e}.");
        find(&screen, r"stopped\u{202e}");
        let screen = Editor::default().screen(&backend, NOW);
        assert_eq!(screen.title, r"Semwright permissions: Film\u{202e}");
        find(&screen, r"Folder: /film\u{200b}");
        for line in &screen.lines {
            assert!(!line.text.contains(['\u{202e}', '\u{200b}', '\u{2066}']));
        }
    }
}
