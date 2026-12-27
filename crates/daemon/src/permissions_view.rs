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
    AppAccess, Change, Effect, INTEGRATED_NOTICE, Loaded, Never, ProjectPolicy, Rule, RuleState,
    Setting,
};
use semwright_types::{Error, Result};
use std::collections::BTreeSet;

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
    /// The project's name, with the buttons that change project.
    Title,
    Heading,
    Text,
    Note,
    /// One permission or rule: its text at the left, its buttons at the right.
    Row,
    /// In the bar that stays at the bottom: what happened, or what is not saved yet.
    Bar,
    BarNote,
}

/// How a line's buttons are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Buttons,
    /// The first button is the usual one.
    Primary,
    /// One of these is current.
    Choices,
    /// On when its only button is selected.
    Switch,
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
    /// Smaller text under a row's.
    pub detail: String,
    pub press: Press,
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
    /// Tells one page from another. A surface shows a new page from its top, and its buttons
    /// wait until it could be read.
    pub page: String,
    pub lines: Vec<Line>,
}

impl Screen {
    pub fn action(&self, line: usize, button: usize) -> Option<&Action> {
        Some(&self.lines.get(line)?.buttons.get(button)?.action)
    }
}

pub(crate) fn line(kind: LineKind, text: impl Into<String>) -> Line {
    Line {
        text: text.into(),
        kind,
        detail: String::new(),
        press: Press::Buttons,
        buttons: Vec::new(),
    }
}

fn buttons(kind: LineKind, text: impl Into<String>, press: Press, buttons: Vec<Button>) -> Line {
    Line {
        press,
        buttons,
        ..line(kind, text)
    }
}

/// The title bar's text, on every page.
pub(crate) const TITLE: &str = "Semwright permissions";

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

/// Rows in display order, grouped. The last group is [`Guarantee::VisualInteraction`], which
/// [`SCREEN_NOTE`] says in the window's words.
const GROUPS: [(&str, &[Effect]); 4] = [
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
    ("Render and export", &[Effect::Render, Effect::Export]),
    (
        "Code and publishing",
        &[Effect::RunCode, Effect::Publish, Effect::Install],
    ),
    (
        SCREEN,
        &[
            Effect::HandOverImage,
            Effect::Clipboard,
            Effect::TakeFocus,
            Effect::PointerInput,
            Effect::KeyboardInput,
        ],
    ),
];

const SCREEN: &str = "Screen, mouse and keyboard";
const SCREEN_NOTE: &str =
    "Semwright controls which window these reach, but knows little about what they do there.";

fn effect_text(effect: Effect) -> &'static str {
    match effect {
        Effect::CreateFile => "Create files",
        Effect::ModifyFile => "Change files",
        Effect::OverwriteFile => "Replace files",
        Effect::DeleteFile => "Delete files",
        Effect::OutsideProject => "Use files outside this project",
        Effect::Render => "Render",
        Effect::Export => "Export",
        Effect::HandOverImage => "Send screenshots to the agent",
        Effect::RunCode => "Run code",
        Effect::Publish => "Publish",
        Effect::Install => "Install extensions",
        Effect::Clipboard => "Use the clipboard",
        Effect::TakeFocus => "Bring windows to the front",
        Effect::PointerInput => "Move and click the mouse",
        Effect::KeyboardInput => "Type on the keyboard",
    }
}

/// What a row is about, as the window says it.
fn row_text(key: &RowKey) -> String {
    match key {
        RowKey::Look(None) => "Look at other apps".into(),
        RowKey::Edit(None) => "Make changes in other apps".into(),
        RowKey::Look(Some(app)) => format!("Look at {}", app_name(app)),
        RowKey::Edit(Some(app)) => format!("Make changes in {}", app_name(app)),
        RowKey::Effect(effect) => effect_text(*effect).into(),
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

fn row(policy: &ProjectPolicy, key: RowKey) -> Line {
    let current = setting_of(policy, &key);
    let mut choices = vec![Setting::Ask, Setting::Deny];
    if allows_allow(&key) {
        choices.insert(0, Setting::Allow);
    }
    let choices = choices
        .into_iter()
        .map(|setting| Button {
            label: setting_label(setting).into(),
            selected: setting == current,
            action: Action::Set(key.clone(), setting),
        })
        .collect();
    buttons(LineKind::Row, row_text(&key), Press::Choices, choices)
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

fn rule_line(rule: &Rule, now: u64) -> Line {
    let mut detail = match rule.last_used {
        Some(last) if rule.uses == 1 => format!("Used once, {}.", ago(now, last)),
        Some(last) => format!("Used {} times, last {}.", rule.uses, ago(now, last)),
        None => "Never used.".into(),
    };
    match rule.state {
        RuleState::Active => {}
        RuleState::Suspended => detail.insert_str(0, "Suspended. "),
        RuleState::Review => detail.insert_str(0, "Stopped. "),
    }
    if let Some(reason) = &rule.stopped_because {
        detail.push_str(&format!(" {}.", shown(reason.trim_end_matches('.'))));
    }
    if rule.state == RuleState::Active && needs_review(rule, now) {
        detail.push_str(" Do you still need it?");
    }
    let mut actions = Vec::new();
    match rule.state {
        RuleState::Active => actions.push(button("Suspend", Action::Suspend(rule.id.clone()))),
        RuleState::Suspended => actions.push(button("Resume", Action::Resume(rule.id.clone()))),
        // It is written for the earlier version of the integration, so it cannot work again.
        RuleState::Review => detail.push_str(&format!(
            " To allow this again, choose \"{REMEMBER}\" the next time Semwright asks, and revoke this rule."
        )),
    }
    actions.push(button("Revoke", Action::Revoke(rule.id.clone())));
    Line {
        detail,
        ..buttons(
            LineKind::Row,
            shown(&rule.describe()),
            Press::Buttons,
            actions,
        )
    }
}

/// How the remembered rules are doing, leaving out what there is none of.
fn summary(policy: &ProjectPolicy, now: u64) -> String {
    let count = |wanted: &dyn Fn(&Rule) -> bool| policy.rules.iter().filter(|r| wanted(r)).count();
    let active = |rule: &Rule| rule.state == RuleState::Active;
    [
        (count(&|r| active(r) && !needs_review(r, now)), "in use"),
        (
            count(&|r| active(r) && needs_review(r, now)),
            "not used for 30 days",
        ),
        (count(&|r| r.state == RuleState::Suspended), "suspended"),
        (
            count(&|r| r.state == RuleState::Review),
            "stopped by an update",
        ),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect::<Vec<_>>()
    .join(", ")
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
    /// The result of the last action, shown in the bar at the bottom.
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
        let mut bar: Vec<Line> = self
            .message
            .iter()
            .map(|message| line(LineKind::Bar, shown(message)))
            .collect();
        let Some(project) = self.project().map(str::to_string) else {
            lines.push(line(
                LineKind::Text,
                "No project has permissions yet. Semwright asks how to start the first time an agent works in a project.",
            ));
            lines.push(line(LineKind::Note, INTEGRATED_NOTICE));
            lines.append(&mut bar);
            return Screen {
                title: TITLE.into(),
                page: String::new(),
                lines,
            };
        };
        self.seen = None;
        let loaded = match backend.load(&project) {
            Ok(loaded) => loaded,
            Err(error) => {
                lines.extend(self.title_lines(&project, None));
                lines.push(line(
                    LineKind::Text,
                    format!(
                        "These permissions cannot be read: {}",
                        shown(&error.to_string())
                    ),
                ));
                lines.append(&mut bar);
                return Screen {
                    title: TITLE.into(),
                    page: project,
                    lines,
                };
            }
        };
        self.seen = Some(loaded.clone());
        let ignored = backend.working_problem(&project).map(|problem| {
            line(
                LineKind::Note,
                format!("The edited policy file is ignored: {}", shown(&problem)),
            )
        });
        let mut page = project.clone();
        match loaded {
            Loaded::Missing => {
                lines.extend(self.title_lines(&project, None));
                lines.extend(ignored);
                lines.push(line(LineKind::Text, "This project has no permissions yet."));
            }
            Loaded::Pending {
                active,
                proposed,
                changes,
            } => {
                page.push_str(" pending");
                lines.extend(self.title_lines(&shown(&proposed.name), Some(&proposed)));
                lines.extend(ignored);
                lines.push(line(LineKind::Heading, "Changes waiting for you"));
                lines.push(line(LineKind::Note, "Nothing changes until you confirm."));
                lines.extend(change_lines(&changes));
                let mut decide = vec![button("Confirm changes", Action::ConfirmPending)];
                if active.is_some() {
                    decide.push(button("Keep current", Action::KeepCurrent));
                }
                lines.push(buttons(LineKind::Text, "", Press::Primary, decide));
                lines.push(line(LineKind::Heading, "With these changes"));
                lines.extend(policy_lines(&proposed, now, false, &[]));
            }
            Loaded::Confirmed(confirmed) => {
                lines.extend(self.title_lines(&shown(&confirmed.name), Some(&confirmed)));
                lines.extend(ignored);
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
                        format!("On hold: {}", shown(reason)),
                    ));
                    lines.push(buttons(
                        LineKind::Text,
                        "Every operation asks until you confirm these permissions again.",
                        Press::Primary,
                        vec![button("Confirm again", Action::Save)],
                    ));
                }
                if self.draft.is_some() {
                    bar.extend(unsaved_lines(&confirmed, &edited));
                }
                lines.extend(policy_lines(&edited, now, true, &backend.seen_apps()));
            }
        }
        lines.push(line(LineKind::Heading, "Outside Semwright"));
        lines.push(line(LineKind::Note, INTEGRATED_NOTICE));
        lines.append(&mut bar);
        Screen {
            title: TITLE.into(),
            page,
            lines,
        }
    }

    /// The project's name, its folder, and the way to the other projects.
    fn title_lines(&self, name: &str, policy: Option<&ProjectPolicy>) -> Vec<Line> {
        let mut lines = vec![line(LineKind::Title, name)];
        if let Some(policy) = policy {
            lines.push(line(LineKind::Note, shown_folder(&policy.root)));
        }
        if self.projects.len() > 1 {
            lines[0].buttons = vec![
                button("Previous", Action::PreviousProject),
                button("Next", Action::NextProject),
            ];
            lines.push(line(
                LineKind::Note,
                format!("Project {} of {}", self.index + 1, self.projects.len()),
            ));
        }
        lines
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
        .map(|change| Line {
            detail: if change.widens {
                "Allows more than now".into()
            } else {
                String::new()
            },
            ..line(LineKind::Row, shown(&change.text))
        })
        .collect()
}

/// How many unsaved changes the bar names. The rows above show all of them.
const NAMED_CHANGES: usize = 3;

/// The bar while something is not saved: how much, what, and the two ways out.
fn unsaved_lines(confirmed: &ProjectPolicy, edited: &ProjectPolicy) -> Vec<Line> {
    let edits = edits(confirmed, edited);
    let count = match edits.len() {
        1 => "1 change not saved".to_string(),
        count => format!("{count} changes not saved"),
    };
    let mut lines = vec![buttons(
        LineKind::Bar,
        count,
        Press::Primary,
        vec![
            button("Save", Action::Save),
            button("Discard", Action::Discard),
        ],
    )];
    let left_out = edits.len().saturating_sub(NAMED_CHANGES);
    lines.extend(
        edits
            .into_iter()
            .take(NAMED_CHANGES)
            .map(|edit| line(LineKind::BarNote, edit)),
    );
    if left_out > 0 {
        lines.push(line(LineKind::BarNote, format!("And {left_out} more")));
    }
    lines
}

/// What the owner changed in this window, in the words of its rows. Only what the window can
/// edit: anything else never gets into a draft.
fn edits(confirmed: &ProjectPolicy, edited: &ProjectPolicy) -> Vec<String> {
    let mut found = Vec::new();
    let apps: BTreeSet<&String> = confirmed.apps.keys().chain(edited.apps.keys()).collect();
    for app in apps {
        // Said even when it changes nothing that is allowed, or the owner would save
        // something unsaid.
        match (
            confirmed.apps.contains_key(app),
            edited.apps.contains_key(app),
        ) {
            (false, true) => found.push(format!("{}: gets its own choices", app_name(app))),
            (true, false) => found.push(format!(
                "{}: follows the choices for other apps",
                app_name(app)
            )),
            _ => {}
        }
    }
    let rows = edited
        .apps
        .keys()
        .chain(confirmed.apps.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .flat_map(|app| {
            [
                RowKey::Look(Some(app.clone())),
                RowKey::Edit(Some(app.clone())),
            ]
        })
        .chain([RowKey::Look(None), RowKey::Edit(None)])
        .chain(
            GROUPS
                .iter()
                .flat_map(|(_, effects)| effects.iter().map(|effect| RowKey::Effect(*effect))),
        );
    for key in rows {
        let (old, new) = (setting_of(confirmed, &key), setting_of(edited, &key));
        if old != new {
            found.push(format!(
                "{}: {} instead of {}",
                row_text(&key),
                setting_label(new),
                setting_label(old)
            ));
        }
    }
    for never in confirmed.never.symmetric_difference(&edited.never) {
        let state = if edited.never.contains(never) {
            "on"
        } else {
            "off"
        };
        found.push(format!("{}: {state}", never_text(never)));
    }
    found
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

fn never_line(policy: &ProjectPolicy, never: Never) -> Line {
    let on = policy.never.contains(&never);
    let text = never_text(&never);
    let switch = Button {
        label: if on { "On" } else { "Off" }.into(),
        selected: on,
        action: Action::SetNever(never, !on),
    };
    buttons(LineKind::Row, text, Press::Switch, vec![switch])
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
    let program = |name: String, app: &str, label: &str, action: Action| Line {
        detail: program_path(app),
        ..buttons(
            LineKind::Row,
            name,
            Press::Buttons,
            vec![button(label, action)],
        )
    };
    let mut lines = vec![
        line(LineKind::Heading, "Programs without a driver"),
        line(
            LineKind::Note,
            "Semwright clicks and types in these like a person, so a change always asks or is denied.",
        ),
    ];
    for app in programs {
        let remove = Action::RemoveProgram(app.clone());
        lines.push(program(app_name(app), app, "Remove", remove));
        lines.push(row(policy, RowKey::Look(Some(app.clone()))));
        lines.push(row(policy, RowKey::Edit(Some(app.clone()))));
    }
    if !unlisted.is_empty() {
        lines.push(line(
            LineKind::Note,
            "Used since Semwright started. These follow the choices for other apps.",
        ));
        for seen in unlisted {
            let add = Action::AddProgram(seen.app.clone());
            lines.push(program(shown(&seen.label), &seen.app, "Add", add));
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

/// The negative rules: fixed choices, one per listed application, then any other rule the
/// policy file holds (which can only be turned off here).
fn never_lines(policy: &ProjectPolicy) -> Vec<Line> {
    let mut lines = vec![
        line(LineKind::Heading, "Always blocked"),
        line(
            LineKind::Note,
            "These win over every choice above. Clicks and typing are only covered by \"Never use\" for a program without a driver.",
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
    lines
}

fn policy_lines(policy: &ProjectPolicy, now: u64, editable: bool, seen: &[SeenApp]) -> Vec<Line> {
    let mut lines = vec![line(LineKind::Heading, "Apps")];
    for app in policy.apps.keys().filter(|app| !is_program(app)) {
        lines.push(row(policy, RowKey::Look(Some(app.clone()))));
        lines.push(row(policy, RowKey::Edit(Some(app.clone()))));
    }
    lines.push(row(policy, RowKey::Look(None)));
    lines.push(row(policy, RowKey::Edit(None)));
    lines.extend(program_lines(policy, seen));
    for (heading, effects) in GROUPS {
        lines.push(line(LineKind::Heading, heading));
        if heading == SCREEN {
            lines.push(line(LineKind::Note, SCREEN_NOTE));
        }
        for effect in effects {
            lines.push(row(policy, RowKey::Effect(*effect)));
        }
    }
    lines.extend(never_lines(policy));
    lines.push(line(LineKind::Heading, "Remembered rules"));
    lines.push(line(
        LineKind::Note,
        if policy.rules.is_empty() {
            format!("None yet. Choose \"{REMEMBER}\" when Semwright asks to add one.")
        } else {
            summary(policy, now)
        },
    ));
    for rule in &policy.rules {
        lines.push(rule_line(rule, now));
    }
    if !editable {
        lines.iter_mut().for_each(read_only);
    }
    lines
}

/// Say a row's current setting instead of offering its choices.
fn read_only(line: &mut Line) {
    if matches!(line.press, Press::Choices | Press::Switch)
        && let Some(current) = line.buttons.iter().find(|b| b.selected)
    {
        line.detail = current.label.clone();
    } else if line.press == Press::Switch {
        line.detail = "Off".into();
    }
    line.buttons.clear();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use semwright_policy::{ProjectRequest, ProjectStore};
    use semwright_types::Risk;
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
        let (_, rule) = find(&screen, "driver.blender.export.gltf");
        assert_eq!(
            rule.buttons
                .iter()
                .map(|b| b.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Suspend", "Revoke"]
        );
        assert_eq!(
            rule.detail,
            "Used 3 times, last 35 days ago. Do you still need it?"
        );
        find(&screen, "1 not used for 30 days");
        assert!(find(&screen, "can still").1.kind == LineKind::Note);
    }

    #[test]
    fn the_window_has_no_dot_separators_and_no_technical_labels() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let edit = Action::Set(RowKey::Effect(Effect::ModifyFile), Setting::Allow);
        let screen = editor.press(&backend, &edit, NOW);
        for line in &screen.lines {
            for text in [&line.text, &line.detail] {
                assert!(!text.contains(['\u{b7}', '\u{2022}']), "{text}");
                assert!(!text.contains("Typed operation"), "{text}");
            }
        }
    }

    #[test]
    fn the_bar_names_every_kind_of_edit() {
        let dir = private_dir();
        let backend = backend(&dir);
        let saved = backend.confirmed("robot").unwrap();
        let mut draft = saved.clone();
        assert!(edits(&saved, &draft).is_empty());
        let mut keys = vec![
            RowKey::Look(None),
            RowKey::Edit(None),
            RowKey::Look(Some("blender".into())),
            RowKey::Edit(Some("blender".into())),
        ];
        keys.extend(
            GROUPS
                .iter()
                .flat_map(|(_, effects)| effects.iter().map(|effect| RowKey::Effect(*effect))),
        );
        for key in &keys {
            let other = match setting_of(&saved, key) {
                Setting::Deny => Setting::Ask,
                _ => Setting::Deny,
            };
            set_row(&mut draft, key, other).unwrap();
        }
        draft.never.extend(NEVER_CHOICES);
        // Every row and rule the window offers is said, as many as the policy counts.
        let said = edits(&saved, &draft);
        assert_eq!(said.len(), keys.len() + NEVER_CHOICES.len());
        assert_eq!(said.len(), saved.changes_to(&draft).len());
        let bar = unsaved_lines(&saved, &draft);
        assert_eq!(bar[0].text, format!("{} changes not saved", said.len()));
        assert_eq!(bar.len(), 2 + NAMED_CHANGES);
        assert_eq!(
            bar.last().unwrap().text,
            format!("And {} more", said.len() - NAMED_CHANGES)
        );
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
        let (index, offer) = find(&screen, "notepad.exe");
        assert_eq!(offer.detail, "c:\\windows\\system32\\notepad.exe");
        assert_eq!(buttons(offer), ["Add"]);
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
        let (_, look) = find(&screen, "Look at notepad.exe");
        assert_eq!(buttons(look), ["Allow", "Ask", "Deny"]);
        let (_, change) = find(&screen, "Make changes in notepad.exe");
        assert_eq!(buttons(change), ["Ask", "Deny"]);
        assert!(change.buttons[0].selected);
        assert!(find(&screen, "Never use notepad.exe").1.press == Press::Switch);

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
                .any(|line| buttons(line).contains(&"Save"))
        );
        editor.press(&backend, &Action::Save, NOW);
        let saved = backend.confirmed("robot").unwrap();
        assert_eq!(saved.apps[NOTEPAD].look, Setting::Allow);
        assert_eq!(saved.apps[NOTEPAD].edit, Setting::Ask);

        // Removing the rows puts the program back under "Other applications" and offers it again.
        let screen = editor.press(&backend, &Action::RemoveProgram(NOTEPAD.into()), NOW);
        assert_eq!(buttons(find(&screen, "notepad.exe").1), ["Add"]);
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
            assert_eq!(buttons(row), ["Off"]);
            assert!(!row.buttons[0].selected);
        }
        let (index, app) = find(&screen, "Never use blender");
        assert!(!app.buttons[0].selected);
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
                    .position(|b| b.label == "Save")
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
        assert_eq!(buttons(row), ["On"]);
        let off = screen.action(index, 0).unwrap().clone();
        editor.press(&backend, &off, NOW);
        editor.press(&backend, &Action::Save, NOW);
        let Loaded::Confirmed(saved) = backend.load("robot").unwrap() else {
            unreachable!()
        };
        assert!(saved.never.is_empty());
    }

    #[test]
    fn what_semwright_cannot_know_is_said_where_it_applies() {
        let dir = private_dir();
        let backend = backend(&dir);
        let screen = Editor::default().screen(&backend, NOW);
        for heading in ["Always blocked", SCREEN] {
            let (index, _) = find(&screen, heading);
            assert!(screen.lines[index + 1].kind == LineKind::Note);
        }
        // The rows about the screen and the desktop are the ones under that note, and no others.
        let visual = [
            Effect::HandOverImage,
            Effect::Clipboard,
            Effect::TakeFocus,
            Effect::PointerInput,
            Effect::KeyboardInput,
        ];
        for (heading, effects) in GROUPS {
            for effect in effects {
                assert_eq!(visual.contains(effect), heading == SCREEN);
            }
        }
    }

    #[test]
    fn rows_that_cannot_be_delegated_offer_no_allow() {
        let dir = private_dir();
        let backend = backend(&dir);
        let screen = Editor::default().screen(&backend, NOW);
        let (_, delete) = find(&screen, "Delete files");
        assert!(delete.buttons.iter().all(|b| b.label != "Allow"));
        let (_, create) = find(&screen, "Create files");
        assert_eq!(create.buttons[0].label, "Allow");
        assert!(create.buttons[0].selected);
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
        let (index, modify) = find(&screen, "Change files");
        let allow = modify
            .buttons
            .iter()
            .position(|b| b.label == "Allow")
            .unwrap();
        let action = screen.action(index, allow).unwrap().clone();
        let screen = editor.press(&backend, &action, NOW);
        assert!(backend.calls.lock().unwrap().is_empty());
        let (save_line, _) = find(&screen, "1 change not saved");
        let save = screen.lines[save_line..]
            .iter()
            .find_map(|line| line.buttons.iter().find(|b| b.label == "Save"))
            .unwrap()
            .action
            .clone();
        assert_eq!(
            screen.lines[save_line + 1].text,
            "Change files: Allow instead of Ask"
        );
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
        let (index, _) = find(&screen, "1 change not saved");
        assert_eq!(
            screen.lines[index + 1].text,
            "paint.exe: gets its own choices"
        );
        // A row that does change something is said too.
        let deny = Action::Set(RowKey::Look(Some(paint.clone())), Setting::Deny);
        let screen = editor.press(&backend, &deny, NOW);
        find(&screen, "2 changes not saved");
        find(&screen, "Look at paint.exe: Deny instead of Ask");

        editor.press(&backend, &Action::Discard, NOW);
        editor.press(&backend, &Action::AddProgram(paint.clone()), NOW);
        editor.press(&backend, &Action::Save, NOW);
        let screen = editor.press(&backend, &Action::RemoveProgram(paint), NOW);
        find(&screen, "paint.exe: follows the choices for other apps");
    }

    #[test]
    fn suspend_revoke_and_resume_go_through_the_backend() {
        let dir = private_dir();
        let backend = backend(&dir);
        let mut editor = Editor::default();
        editor.screen(&backend, NOW);
        let screen = editor.press(&backend, &Action::Suspend("r1".into()), NOW);
        let (_, rule) = find(&screen, "driver.blender.export.gltf");
        assert!(rule.detail.starts_with("Suspended. "));
        let screen = editor.press(&backend, &Action::Resume("r1".into()), NOW);
        let (_, rule) = find(&screen, "driver.blender.export.gltf");
        assert!(rule.detail.starts_with("Used"));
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
        let (_, create) = find(&screen, "Create files");
        assert!(create.buttons.is_empty());
        assert_eq!(create.detail, "Allow");
        assert_eq!(find(&screen, "Never delete").1.detail, "Off");
        let screen = editor.press(&backend, &Action::ConfirmPending, NOW);
        assert!(find(&screen, "Confirmed.").1.kind == LineKind::Bar);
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
        assert!(find(&screen, "look again").1.kind == LineKind::Bar);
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
        find(&editor.screen(&backend, NOW), "1 change not saved");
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
        let (_, rule) = find(&screen, "driver.blender.export.gltf");
        let labels: Vec<_> = rule.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Revoke"]);
        assert!(rule.detail.contains(REMEMBER));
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
        find(&screen, r"On hold: moved\u{202e}");
        let (_, rule) = find(&screen, "driver.blender.export.gltf");
        assert!(rule.detail.contains(r"stopped\u{202e}"));
        let screen = Editor::default().screen(&backend, NOW);
        find(&screen, r"Film\u{202e}");
        find(&screen, r"/film\u{200b}");
        for line in &screen.lines {
            for text in [&line.text, &line.detail] {
                assert!(!text.contains(['\u{202e}', '\u{200b}', '\u{2066}']));
            }
        }
    }
}
