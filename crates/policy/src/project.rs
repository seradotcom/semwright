//! Per-project permission policy: owner rules that narrow the global policy.
//!
//! A project policy never adds authority to the global [`crate::Policy`]. It turns the single
//! global confirmation switch into allow / ask / deny rows per application and effect, and it
//! holds the rules an owner chose to remember. Everything here is a pure decision over
//! broker-resolved facts; no field of a [`ProjectRequest`] may be copied from client arguments
//! without the same resolution the global policy check uses.
//!
//! Standing limits that this module keeps on its own:
//!
//! - a deny (row, negative rule or task limit) is never overridden by a rule;
//! - sensitive risk classes and non-delegable effects never resolve to allow;
//! - a remembered rule covers only typed operations, the exact commands it was saved for, and
//!   effects it already had, so a provider update cannot widen it;
//! - a task limit can only narrow.
use semwright_platform_api::filesystem::validate_relative_path;
use semwright_types::{Error, Result, Risk};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Version of the stored project policy document.
pub const PROJECT_POLICY_VERSION: u32 = 1;
/// Upper bound for remembered rules in one project.
pub const MAX_RULES: usize = 512;
/// Upper bound for applications listed in one project.
pub const MAX_APPS: usize = 256;
/// Upper bound for commands one rule may name.
pub const MAX_RULE_COMMANDS: usize = 64;
const MAX_TEXT: usize = 256;
const MAX_ROOT: usize = 4096;

/// One policy row. The order is the order of strictness: combining two settings keeps the
/// larger one.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Setting {
    Allow,
    #[default]
    Ask,
    Deny,
}

/// What an operation does beyond its risk class, as resolved by trusted broker code from the
/// command and its validated target. A client never supplies these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    CreateFile,
    ModifyFile,
    OverwriteFile,
    DeleteFile,
    OutsideProject,
    Render,
    Export,
    HandOverImage,
    RunCode,
    Publish,
    Install,
    Clipboard,
    TakeFocus,
    PointerInput,
    KeyboardInput,
}

impl Effect {
    /// Effects an owner may set to allow or remember in a rule. The others accept only ask or
    /// deny.
    pub fn delegable(self) -> bool {
        !matches!(
            self,
            Self::DeleteFile | Self::RunCode | Self::Publish | Self::Install
        )
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CreateFile => "create files",
            Self::ModifyFile => "modify existing files",
            Self::OverwriteFile => "overwrite files",
            Self::DeleteFile => "delete files",
            Self::OutsideProject => "reach outside the project",
            Self::Render => "render",
            Self::Export => "export",
            Self::HandOverImage => "hand an image to the agent",
            Self::RunCode => "run code",
            Self::Publish => "publish",
            Self::Install => "install extensions",
            Self::Clipboard => "use the clipboard",
            Self::TakeFocus => "take focus",
            Self::PointerInput => "move the pointer",
            Self::KeyboardInput => "type on the keyboard",
        }
    }
}

/// An explicit "never" that no row, rule or temporary permission overrides.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Never {
    Delete,
    Overwrite,
    OutsideProject,
    Publish,
    RunCode,
    Install,
    Clipboard,
    App(String),
    Command(String),
}

impl Never {
    fn forbids(&self, request: &ProjectRequest<'_>) -> bool {
        let has = |effect| request.effects.contains(&effect);
        match self {
            Self::Delete => request.risk == Risk::Destructive || has(Effect::DeleteFile),
            Self::Overwrite => has(Effect::OverwriteFile),
            Self::OutsideProject => has(Effect::OutsideProject),
            Self::Publish => has(Effect::Publish),
            Self::RunCode => request.risk == Risk::CodeExecution || has(Effect::RunCode),
            Self::Install => has(Effect::Install),
            Self::Clipboard => has(Effect::Clipboard),
            Self::App(app) => request.app == Some(app.as_str()),
            Self::Command(command) => request.command == command,
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Delete => "never delete".into(),
            Self::Overwrite => "never overwrite existing files".into(),
            Self::OutsideProject => "never leave the project".into(),
            Self::Publish => "never publish".into(),
            Self::RunCode => "never run code".into(),
            Self::Install => "never install extensions".into(),
            Self::Clipboard => "never use the clipboard".into(),
            Self::App(app) => format!("never use {app}"),
            Self::Command(command) => format!("never run {command}"),
        }
    }
}

/// Look and edit rows for one application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AppAccess {
    /// Read-only operations.
    #[serde(default)]
    pub look: Setting,
    /// Operations that change something.
    #[serde(default)]
    pub edit: Setting,
    /// Identity of the executable the owner approved, when the platform can name one. Rules for
    /// this application stop applying when the running identity differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

/// Whether a remembered rule currently authorizes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleState {
    #[default]
    Active,
    /// Stopped by the owner or because a condition its scope depends on changed.
    Suspended,
    /// Waiting for the owner to look at it again, for example after a provider update.
    Review,
}

/// One decision the owner chose to remember for this project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    #[serde(default)]
    pub state: RuleState,
    /// Resolved application the rule is bound to, when the approved operation had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub provider: String,
    /// Provider version the rule was saved under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_version: Option<String>,
    /// Exact commands covered. Never a pattern.
    pub commands: BTreeSet<String>,
    /// Highest ordinary risk covered.
    pub risk: Risk,
    /// Project-relative folder the rule is limited to, with `/` separators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Effects the approved operation had. A later operation with any other effect asks again.
    #[serde(default)]
    pub effects: BTreeSet<Effect>,
    /// Where the rule came from, for the owner's review.
    #[serde(default)]
    pub origin: String,
    /// Unix seconds.
    #[serde(default)]
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<u64>,
    #[serde(default)]
    pub uses: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_because: Option<String>,
}

fn ordinary_rank(risk: Risk) -> Option<u8> {
    match risk {
        Risk::ReadOnly => Some(0),
        Risk::MutatingReversible => Some(1),
        Risk::Mutating => Some(2),
        Risk::Destructive | Risk::SecretAccess | Risk::CodeExecution | Risk::PrivilegeSensitive => {
            None
        }
    }
}

fn within(path: &str, folder: &str) -> bool {
    path == folder
        || (path.len() > folder.len()
            && path.starts_with(folder)
            && path.as_bytes()[folder.len()] == b'/')
}

fn relative(path: &str) -> bool {
    !path.contains('\\') && validate_relative_path(Path::new(path)).is_ok()
}

fn bounded(text: &str, limit: usize) -> bool {
    !text.is_empty() && text.len() <= limit && !text.chars().any(char::is_control)
}

impl Rule {
    /// The narrowest rule that covers `request`: its exact command, application, provider,
    /// risk and effects, limited to the folder that holds its target when it has one.
    /// Refuses operations that may not be remembered.
    pub fn from_request(
        request: &ProjectRequest<'_>,
        id: impl Into<String>,
        origin: impl Into<String>,
        now: u64,
    ) -> Result<Self> {
        if !request.typed {
            return Err(Error::invalid(
                "Only typed driver operations can be remembered for a project",
            ));
        }
        if ordinary_rank(request.risk).is_none() {
            return Err(Error::invalid(
                "This class of operation asks every time and cannot be remembered",
            ));
        }
        if request.app.is_none() || request.provider_version.is_none() {
            return Err(Error::invalid(
                "An operation can be remembered only when its application and integration version are known",
            ));
        }
        if let Some(effect) = request.effects.iter().find(|effect| !effect.delegable()) {
            return Err(Error::invalid(format!(
                "An operation that would {} cannot be remembered",
                effect.label()
            )));
        }
        let folder = match request.path {
            Some(path) if relative(path) => {
                path.rsplit_once('/').map(|(parent, _)| parent.to_string())
            }
            Some(_) => {
                return Err(Error::invalid(
                    "The operation target is not a path inside the project",
                ));
            }
            None => None,
        };
        let rule = Self {
            id: id.into(),
            state: RuleState::Active,
            app: request.app.map(str::to_string),
            provider: request.provider.to_string(),
            provider_version: request.provider_version.map(str::to_string),
            commands: BTreeSet::from([request.command.to_string()]),
            risk: request.risk,
            folder,
            effects: request.effects.clone(),
            origin: origin.into(),
            created: now,
            last_used: None,
            uses: 0,
            stopped_because: None,
        };
        rule.validate()?;
        Ok(rule)
    }

    fn validate(&self) -> Result<()> {
        let valid = bounded(&self.id, 64)
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            && bounded(&self.provider, MAX_TEXT)
            && self.app.as_deref().is_none_or(|app| bounded(app, MAX_TEXT))
            && self
                .provider_version
                .as_deref()
                .is_none_or(|version| bounded(version, MAX_TEXT))
            && !self.commands.is_empty()
            && self.commands.len() <= MAX_RULE_COMMANDS
            && self
                .commands
                .iter()
                .all(|command| bounded(command, MAX_TEXT))
            && ordinary_rank(self.risk).is_some()
            && self.effects.iter().all(|effect| effect.delegable())
            && self.folder.as_deref().is_none_or(relative)
            && self.origin.len() <= MAX_TEXT
            && !self.origin.chars().any(char::is_control)
            && self
                .stopped_because
                .as_deref()
                .is_none_or(|reason| bounded(reason, MAX_TEXT));
        if valid {
            Ok(())
        } else {
            Err(Error::invalid(
                "A project rule must name exact commands of one provider at an ordinary risk",
            ))
        }
    }

    /// Whether this rule authorizes `request` right now.
    pub fn covers(&self, request: &ProjectRequest<'_>) -> bool {
        let (Some(covered), Some(asked)) = (ordinary_rank(self.risk), ordinary_rank(request.risk))
        else {
            return false;
        };
        self.state == RuleState::Active
            && request.typed
            && asked <= covered
            && self.provider == request.provider
            && self.commands.contains(request.command)
            && self
                .app
                .as_deref()
                .is_none_or(|app| request.app == Some(app))
            && self
                .provider_version
                .as_deref()
                .is_none_or(|version| request.provider_version == Some(version))
            && request.effects.is_subset(&self.effects)
            && self.folder.as_deref().is_none_or(|folder| {
                request
                    .path
                    .is_some_and(|path| relative(path) && within(path, folder))
            })
    }

    /// The exact scope of this rule in words, as shown to the owner before it is saved and in
    /// every later listing. Built only from the fields that decide [`Rule::covers`].
    pub fn describe(&self) -> String {
        let commands = self
            .commands
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        let mut text = format!("{commands} ({})", self.provider);
        match &self.app {
            Some(app) => text.push_str(&format!(" in {app}")),
            None => text.push_str(" in any application"),
        }
        if self.provider_version.is_none() {
            text.push_str(", kept across integration updates");
        }
        match &self.folder {
            Some(folder) => text.push_str(&format!(", only inside {folder}/")),
            None if self.effects.iter().any(|effect| {
                matches!(
                    effect,
                    Effect::CreateFile
                        | Effect::ModifyFile
                        | Effect::OverwriteFile
                        | Effect::Export
                )
            }) =>
            {
                text.push_str(", anywhere in the project")
            }
            None => {}
        }
        if self.effects.is_empty() {
            text.push_str(", with no file or desktop effect");
        } else {
            let effects = self
                .effects
                .iter()
                .map(|effect| effect.label())
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!(", may {effects} and nothing else"));
        }
        text
    }
}

/// A ceiling for one run, below the project policy. It can only narrow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TaskLimit {
    /// When set, only these applications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<BTreeSet<String>>,
    /// When set, file targets only inside these project-relative folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<BTreeSet<String>>,
    /// Refuse everything that changes something.
    #[serde(default)]
    pub read_only: bool,
}

impl TaskLimit {
    /// Both limits at once. The result never allows what either one refuses.
    pub fn narrowed_by(&self, other: &Self) -> Self {
        fn both(
            left: &Option<BTreeSet<String>>,
            right: &Option<BTreeSet<String>>,
        ) -> Option<BTreeSet<String>> {
            match (left, right) {
                (Some(left), Some(right)) => Some(left.intersection(right).cloned().collect()),
                (Some(only), None) | (None, Some(only)) => Some(only.clone()),
                (None, None) => None,
            }
        }
        // Folder limits may nest, so keep every folder of one side that lies inside a folder of
        // the other side.
        let folders = match (&self.folders, &other.folders) {
            (Some(left), Some(right)) => Some(
                left.iter()
                    .filter(|folder| right.iter().any(|outer| within(folder, outer)))
                    .chain(
                        right
                            .iter()
                            .filter(|folder| left.iter().any(|outer| within(folder, outer))),
                    )
                    .cloned()
                    .collect(),
            ),
            (left, right) => both(left, right),
        };
        Self {
            apps: both(&self.apps, &other.apps),
            folders,
            read_only: self.read_only || other.read_only,
        }
    }

    fn refuses(&self, request: &ProjectRequest<'_>) -> Option<&'static str> {
        if self.read_only && request.risk.mutates() {
            return Some("This task is limited to looking; it cannot change anything");
        }
        if let Some(apps) = &self.apps
            && !request.app.is_some_and(|app| apps.contains(app))
        {
            return Some("This task is limited to other applications");
        }
        if let Some(folders) = &self.folders {
            if request.effects.contains(&Effect::OutsideProject) {
                return Some("This task is limited to folders of the project");
            }
            match request.path {
                Some(path) => {
                    if !(relative(path) && folders.iter().any(|folder| within(path, folder))) {
                        return Some("This task is limited to other folders of the project");
                    }
                }
                // A change whose target the broker cannot place inside the allowed folders
                // is refused; looking without a file target is not bound to a folder.
                None if request.risk.mutates() => {
                    return Some(
                        "This task is limited to some folders and the target of this change is not known",
                    );
                }
                None => {}
            }
        }
        None
    }
}

/// Broker-resolved identity of one operation, as the project policy sees it.
#[derive(Debug, Clone, Copy)]
pub struct ProjectRequest<'a> {
    pub command: &'a str,
    pub risk: Risk,
    pub app: Option<&'a str>,
    pub provider: &'a str,
    pub provider_version: Option<&'a str>,
    /// A typed operation of an installed driver. Free-form input, generic UI automation,
    /// imported tools and recipes are not, and keep one question per operation.
    pub typed: bool,
    /// Project-relative target with `/` separators, when the operation has a file target
    /// inside the project.
    pub path: Option<&'a str>,
    pub effects: &'a BTreeSet<Effect>,
}

/// What the project policy says about one operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Ask,
    Deny,
}

/// Which part of the policy produced a verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Never(Never),
    TaskLimit,
    Effect(Effect),
    App(String),
    OtherApps,
    /// A class of operation that asks every time.
    SensitiveClass,
    /// An operation whose effect depends on free-form input.
    FreeForm,
    Rule(String),
    Rows,
    /// The policy is on hold until the owner confirms it again.
    Held,
}

/// A verdict with the reason an owner needs to understand and resolve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub verdict: Verdict,
    pub source: Source,
    pub reason: String,
    /// The smallest change that would let the operation through, when there is one that does
    /// not require turning a protection off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve: Option<String>,
}

impl Outcome {
    fn new(verdict: Verdict, source: Source, reason: impl Into<String>) -> Self {
        Self {
            verdict,
            source,
            reason: reason.into(),
            resolve: None,
        }
    }

    fn resolve(mut self, text: impl Into<String>) -> Self {
        self.resolve = Some(text.into());
        self
    }

    /// The rule that allowed the operation, for audit and usage records.
    pub fn rule(&self) -> Option<&str> {
        match &self.source {
            Source::Rule(id) => Some(id),
            _ => None,
        }
    }
}

/// Current facts a stored policy is checked against before it authorizes anything. An
/// application or provider that is absent from the maps is not running or not installed now:
/// nothing can be done through it, so its rules are left as they are until it is seen again.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Conditions {
    /// Real project folder, after resolving links.
    pub root: String,
    /// Running executable identity per application, where the platform can name one.
    pub executables: BTreeMap<String, String>,
    /// Installed version per provider.
    pub provider_versions: BTreeMap<String, String>,
}

/// A rule that stopped applying during [`ProjectPolicy::revalidate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub rule: String,
    pub state: RuleState,
    pub reason: String,
}

/// One difference between two policies, in words for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub text: String,
    /// The change gives more authority than before. Only the owner may confirm it.
    pub widens: bool,
}

/// The owner's permission policy for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPolicy {
    pub version: u32,
    pub id: String,
    pub name: String,
    /// Real project folder the policy was confirmed for.
    pub root: String,
    #[serde(default)]
    pub apps: BTreeMap<String, AppAccess>,
    /// Applications not listed in `apps`.
    #[serde(default)]
    pub other_apps: AppAccess,
    #[serde(default)]
    pub effects: BTreeMap<Effect, Setting>,
    #[serde(default)]
    pub never: BTreeSet<Never>,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Why the whole policy is on hold. While set, nothing is allowed without a question;
    /// denials still apply. Only the owner can lift it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
}

impl ProjectPolicy {
    /// The policy "Start working" applies: usual work inside the project is allowed, sensitive
    /// changes ask, and deleting, leaving the project, running code, publishing and installing
    /// are denied. `driver_apps` are the applications with an installed driver and files in the
    /// project.
    pub fn start_working(
        id: impl Into<String>,
        name: impl Into<String>,
        root: impl Into<String>,
        driver_apps: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        use Effect::*;
        let open = AppAccess {
            look: Setting::Allow,
            edit: Setting::Allow,
            executable: None,
        };
        let policy = Self {
            version: PROJECT_POLICY_VERSION,
            id: id.into(),
            name: name.into(),
            root: root.into(),
            apps: driver_apps
                .into_iter()
                .map(|app| (app, open.clone()))
                .collect(),
            other_apps: AppAccess::default(),
            effects: [
                (CreateFile, Setting::Allow),
                (Render, Setting::Allow),
                (Export, Setting::Allow),
                (ModifyFile, Setting::Ask),
                (OverwriteFile, Setting::Ask),
                (HandOverImage, Setting::Ask),
                (PointerInput, Setting::Ask),
                (KeyboardInput, Setting::Ask),
                (DeleteFile, Setting::Deny),
                (OutsideProject, Setting::Deny),
                (RunCode, Setting::Deny),
                (Publish, Setting::Deny),
                (Install, Setting::Deny),
                (Clipboard, Setting::Deny),
                (TakeFocus, Setting::Deny),
            ]
            .into(),
            never: BTreeSet::new(),
            rules: Vec::new(),
            held: None,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Structural checks. A policy that fails them authorizes nothing.
    pub fn validate(&self) -> Result<()> {
        let id_ok = bounded(&self.id, 64)
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if self.version != PROJECT_POLICY_VERSION
            || !id_ok
            || !bounded(&self.name, MAX_TEXT)
            || !bounded(&self.root, MAX_ROOT)
            || self.apps.len() > MAX_APPS
            || self.rules.len() > MAX_RULES
            || self.never.len() > MAX_APPS
            || !self.apps.keys().all(|app| bounded(app, MAX_TEXT))
            || !self.apps.values().chain([&self.other_apps]).all(|access| {
                access
                    .executable
                    .as_deref()
                    .is_none_or(|identity| bounded(identity, MAX_ROOT))
            })
            || !self.never.iter().all(|never| match never {
                Never::App(text) | Never::Command(text) => bounded(text, MAX_TEXT),
                _ => true,
            })
        {
            return Err(Error::invalid(
                "Project policy has an unsupported version, identity or size",
            ));
        }
        if self.other_apps.executable.is_some() {
            return Err(Error::invalid(
                "Only a listed application can be tied to one program",
            ));
        }
        if self
            .held
            .as_deref()
            .is_some_and(|reason| !bounded(reason, MAX_TEXT))
        {
            return Err(Error::invalid("Project policy hold reason is too long"));
        }
        if let Some((effect, _)) = self
            .effects
            .iter()
            .find(|(effect, setting)| !effect.delegable() && **setting == Setting::Allow)
        {
            return Err(Error::invalid(format!(
                "A project policy can only ask about or deny operations that {}",
                effect.label()
            )));
        }
        let mut ids = BTreeSet::new();
        for rule in &self.rules {
            rule.validate()?;
            if !ids.insert(&rule.id) {
                return Err(Error::invalid("Project rule identifiers must be unique"));
            }
        }
        Ok(())
    }

    /// Decide one operation under this policy and an optional task limit.
    ///
    /// The verdict still has to be combined with the global policy by [`combine`]; on its own it
    /// grants nothing.
    pub fn evaluate(&self, request: &ProjectRequest<'_>, task: Option<&TaskLimit>) -> Outcome {
        let outcome = self.evaluate_parts(request, task);
        match &self.held {
            Some(reason) if outcome.verdict == Verdict::Allow => Outcome::new(
                Verdict::Ask,
                Source::Held,
                format!("This project's permissions are on hold: {reason}"),
            )
            .resolve("Confirm the project's permissions again"),
            _ => outcome,
        }
    }

    /// An application this policy keeps the project away from, by its row or by a negative
    /// rule, and which of them does.
    pub fn kept_away(&self) -> Option<(&str, Source)> {
        self.never
            .iter()
            .find_map(|never| match never {
                Never::App(app) => Some((app.as_str(), Source::Never(never.clone()))),
                _ => None,
            })
            .or_else(|| {
                self.apps
                    .iter()
                    .find(|(_, access)| access.look == Setting::Deny)
                    .map(|(app, _)| (app.as_str(), Source::App(app.clone())))
            })
    }

    fn evaluate_parts(&self, request: &ProjectRequest<'_>, task: Option<&TaskLimit>) -> Outcome {
        if let Some(never) = self.never.iter().find(|never| never.forbids(request)) {
            return Outcome::new(
                Verdict::Deny,
                Source::Never(never.clone()),
                format!("This project says: {}", never.label()),
            );
        }
        if let Some(reason) = task.and_then(|limit| limit.refuses(request)) {
            return Outcome::new(Verdict::Deny, Source::TaskLimit, reason)
                .resolve("Run it as a task without that limit");
        }
        // The strictest row decides. Application first, then every effect of the operation.
        let (access, app_source) = match request.app.and_then(|app| self.apps.get_key_value(app)) {
            Some((app, access)) => (access, Source::App(app.clone())),
            None => (&self.other_apps, Source::OtherApps),
        };
        let app_setting = if request.risk.mutates() {
            access.look.max(access.edit)
        } else {
            access.look
        };
        let mut strictest = (app_setting, app_source);
        for effect in request.effects {
            if let Some(setting) = self.effects.get(effect)
                && *setting > strictest.0
            {
                strictest = (*setting, Source::Effect(*effect));
            }
        }
        let (setting, source) = strictest;
        let subject = match &source {
            Source::Effect(effect) => format!("operations that {}", effect.label()),
            Source::App(app) if request.risk.mutates() => format!("changes in {app}"),
            Source::App(app) => format!("looking at {app}"),
            _ if request.risk.mutates() => "changes in applications not listed".to_string(),
            _ => "looking at applications not listed".to_string(),
        };
        if setting == Setting::Deny {
            return Outcome::new(
                Verdict::Deny,
                source,
                format!("This project denies {subject}"),
            );
        }
        if ordinary_rank(request.risk).is_none() {
            return Outcome::new(
                Verdict::Ask,
                Source::SensitiveClass,
                "This class of operation asks every time",
            );
        }
        if let Some(effect) = request.effects.iter().find(|effect| !effect.delegable()) {
            return Outcome::new(
                Verdict::Ask,
                Source::Effect(*effect),
                format!("Operations that {} ask every time", effect.label()),
            );
        }
        if !request.typed && request.risk.mutates() {
            return Outcome::new(
                Verdict::Ask,
                Source::FreeForm,
                "This operation depends on free-form input, so it asks every time",
            );
        }
        if setting == Setting::Allow {
            return Outcome::new(
                Verdict::Allow,
                Source::Rows,
                format!("This project allows {subject}"),
            );
        }
        if let Some(rule) = self.rules.iter().find(|rule| rule.covers(request)) {
            return Outcome::new(
                Verdict::Allow,
                Source::Rule(rule.id.clone()),
                format!("Remembered for this project: {}", rule.describe()),
            );
        }
        let outcome = Outcome::new(
            Verdict::Ask,
            source,
            format!("This project asks about {subject}"),
        );
        if request.typed {
            outcome.resolve("Approve it and choose to remember it for this project")
        } else {
            outcome
        }
    }

    /// Record that `rule` authorized an operation at `now` (Unix seconds).
    pub fn record_use(&mut self, rule: &str, now: u64) {
        self.record_uses(rule, 1, now);
    }

    /// Record `count` uses of `rule`, the latest at `now`.
    pub fn record_uses(&mut self, rule: &str, count: u64, now: u64) {
        if let Some(rule) = self.rules.iter_mut().find(|entry| entry.id == rule) {
            rule.last_used = Some(rule.last_used.map_or(now, |earlier| earlier.max(now)));
            rule.uses = rule.uses.saturating_add(count);
        }
    }

    /// Add a remembered rule. The caller shows [`Rule::describe`] to the owner first.
    pub fn remember(&mut self, rule: Rule) -> Result<()> {
        rule.validate()?;
        if self.rules.len() >= MAX_RULES {
            return Err(Error::invalid(
                "This project has too many remembered rules; review them first",
            ));
        }
        if self.rules.iter().any(|entry| entry.id == rule.id) {
            return Err(Error::invalid("Project rule identifiers must be unique"));
        }
        self.rules.push(rule);
        Ok(())
    }

    /// Tie `app` to the program it is running as, when the owner has not tied it to one yet.
    /// Rules for the application then stop applying if it turns out to be another program.
    /// The application keeps the access it had; this never widens anything.
    pub fn tie_to_program(&mut self, app: &str, program: String) {
        if !bounded(&program, MAX_ROOT) || !bounded(app, MAX_TEXT) {
            return;
        }
        if let Some(access) = self.apps.get_mut(app) {
            if access.executable.is_none() {
                access.executable = Some(program);
            }
        } else if self.apps.len() < MAX_APPS {
            let mut access = self.other_apps.clone();
            access.executable = Some(program);
            self.apps.insert(app.to_string(), access);
        }
    }

    /// Remove a rule for good. The caller must end every session permission issued under the
    /// returned rule in the same step.
    pub fn revoke(&mut self, rule: &str) -> Result<Rule> {
        let index = self
            .rules
            .iter()
            .position(|entry| entry.id == rule)
            .ok_or_else(|| Error::invalid("No such project rule"))?;
        Ok(self.rules.remove(index))
    }

    /// Stop a rule without removing it. As with [`ProjectPolicy::revoke`], session permissions
    /// issued under it must end in the same step.
    pub fn suspend(&mut self, rule: &str, reason: &str) -> Result<()> {
        let entry = self
            .rules
            .iter_mut()
            .find(|entry| entry.id == rule)
            .ok_or_else(|| Error::invalid("No such project rule"))?;
        entry.state = RuleState::Suspended;
        entry.stopped_because = Some(reason.chars().take(MAX_TEXT).collect());
        Ok(())
    }

    /// Stop every rule whose scope depends on something that is no longer true: the project
    /// folder moved, an application is a different executable, or a provider was updated.
    /// Returns what stopped, so the caller can end session permissions and tell the owner.
    pub fn revalidate(&mut self, now: &Conditions) -> Vec<Stopped> {
        let root_moved = self.root != now.root;
        if root_moved && self.held.is_none() {
            self.held = Some("The project folder changed".into());
        }
        let mut stopped = Vec::new();
        for rule in &mut self.rules {
            if rule.state != RuleState::Active {
                continue;
            }
            let executable_changed = rule.app.as_ref().is_some_and(|app| {
                self.apps
                    .get(app)
                    .and_then(|access| access.executable.as_ref())
                    .is_some_and(|pinned| {
                        now.executables
                            .get(app)
                            .is_some_and(|running| running != pinned)
                    })
            });
            let version_changed = rule.provider_version.as_ref().is_some_and(|saved| {
                now.provider_versions
                    .get(&rule.provider)
                    .is_some_and(|installed| installed != saved)
            });
            let (state, reason) = if root_moved {
                (RuleState::Suspended, "The project folder changed")
            } else if executable_changed {
                (
                    RuleState::Suspended,
                    "The application is a different program now",
                )
            } else if version_changed {
                (RuleState::Review, "The integration was updated")
            } else {
                continue;
            };
            rule.state = state;
            rule.stopped_because = Some(reason.into());
            stopped.push(Stopped {
                rule: rule.id.clone(),
                state,
                reason: reason.into(),
            });
        }
        stopped
    }

    /// Active rules that have not been used for `days` days at `now` (Unix seconds).
    pub fn unused_rules(&self, now: u64, days: u64) -> Vec<&Rule> {
        let limit = days.saturating_mul(86_400);
        self.rules
            .iter()
            .filter(|rule| {
                rule.state == RuleState::Active
                    && now.saturating_sub(rule.last_used.unwrap_or(rule.created)) >= limit
            })
            .collect()
    }

    /// Digest of everything that carries authority. Usage counters are left out, so recording a
    /// use never looks like a policy change.
    pub fn digest(&self) -> Result<String> {
        let mut stable = self.clone();
        for rule in &mut stable.rules {
            rule.last_used = None;
            rule.uses = 0;
        }
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&stable)?)))
    }

    /// Differences from `self` (the confirmed policy) to `proposed`, in words, each marked as
    /// widening or not. A change set without a widening entry only removes authority.
    pub fn changes_to(&self, proposed: &Self) -> Vec<Change> {
        let mut changes = Vec::new();
        fn push(changes: &mut Vec<Change>, text: String, widens: bool) {
            changes.push(Change { text, widens });
        }
        fn word(setting: Setting) -> &'static str {
            match setting {
                Setting::Allow => "allow",
                Setting::Ask => "ask",
                Setting::Deny => "deny",
            }
        }
        if self.root != proposed.root {
            push(
                &mut changes,
                format!("Project folder: {} becomes {}", self.root, proposed.root),
                true,
            );
        }
        match (&self.held, &proposed.held) {
            (Some(_), None) => push(
                &mut changes,
                "The project's permissions apply again".into(),
                true,
            ),
            (None, Some(reason)) => push(
                &mut changes,
                format!("The project's permissions are put on hold: {reason}"),
                false,
            ),
            _ => {}
        }
        if self.name != proposed.name {
            push(
                &mut changes,
                format!("Project name: {} becomes {}", self.name, proposed.name),
                false,
            );
        }
        fn row(changes: &mut Vec<Change>, label: String, old: Setting, new: Setting) {
            if old != new {
                push(
                    changes,
                    format!("{label}: {} becomes {}", word(old), word(new)),
                    new < old,
                );
            }
        }
        let apps: BTreeSet<&String> = self.apps.keys().chain(proposed.apps.keys()).collect();
        for app in apps {
            let old = self.apps.get(app).unwrap_or(&self.other_apps);
            let new = proposed.apps.get(app).unwrap_or(&proposed.other_apps);
            row(&mut changes, format!("Look at {app}"), old.look, new.look);
            row(
                &mut changes,
                format!("Change things in {app}"),
                old.edit,
                new.edit,
            );
        }
        row(
            &mut changes,
            "Look at other applications".into(),
            self.other_apps.look,
            proposed.other_apps.look,
        );
        row(
            &mut changes,
            "Change things in other applications".into(),
            self.other_apps.edit,
            proposed.other_apps.edit,
        );
        let effects: BTreeSet<&Effect> =
            self.effects.keys().chain(proposed.effects.keys()).collect();
        for effect in effects {
            // An effect without a row has no opinion, which is weaker than any row.
            match (self.effects.get(effect), proposed.effects.get(effect)) {
                (Some(old), Some(new)) => row(
                    &mut changes,
                    format!("Operations that {}", effect.label()),
                    *old,
                    *new,
                ),
                (Some(old), None) => push(
                    &mut changes,
                    format!(
                        "Operations that {}: {} is removed",
                        effect.label(),
                        word(*old)
                    ),
                    *old != Setting::Allow,
                ),
                (None, Some(new)) => push(
                    &mut changes,
                    format!(
                        "Operations that {}: {} is added",
                        effect.label(),
                        word(*new)
                    ),
                    false,
                ),
                (None, None) => {}
            }
        }
        let identities: BTreeSet<&String> = self.apps.keys().chain(proposed.apps.keys()).collect();
        for app in identities {
            let old = self
                .apps
                .get(app)
                .and_then(|access| access.executable.as_ref());
            let new = proposed
                .apps
                .get(app)
                .and_then(|access| access.executable.as_ref());
            if old != new {
                push(
                    &mut changes,
                    format!("Approved program for {app} changes"),
                    true,
                );
            }
        }
        for never in self.never.difference(&proposed.never) {
            push(&mut changes, format!("Removed: {}", never.label()), true);
        }
        for never in proposed.never.difference(&self.never) {
            push(&mut changes, format!("Added: {}", never.label()), false);
        }
        let authority = |rule: &Rule| {
            let mut stable = rule.clone();
            stable.last_used = None;
            stable.uses = 0;
            stable.stopped_because = None;
            stable
        };
        for old in &self.rules {
            match proposed.rules.iter().find(|rule| rule.id == old.id) {
                None => push(
                    &mut changes,
                    format!("Rule removed: {}", old.describe()),
                    false,
                ),
                Some(new) if authority(new) == authority(old) => {}
                Some(new) => {
                    let mut same_scope = authority(new);
                    same_scope.state = old.state;
                    if same_scope == authority(old) {
                        let resumes = new.state == RuleState::Active;
                        push(
                            &mut changes,
                            format!(
                                "Rule {}: {}",
                                if resumes {
                                    "applies again"
                                } else {
                                    "stops applying"
                                },
                                new.describe()
                            ),
                            resumes,
                        );
                    } else {
                        push(
                            &mut changes,
                            format!(
                                "Rule changed: {} becomes {}",
                                old.describe(),
                                new.describe()
                            ),
                            new.state == RuleState::Active,
                        );
                    }
                }
            }
        }
        for new in &proposed.rules {
            if !self.rules.iter().any(|rule| rule.id == new.id) {
                push(
                    &mut changes,
                    format!("Rule added: {}", new.describe()),
                    new.state == RuleState::Active,
                );
            }
        }
        changes
    }
}

/// Combine the global policy decision with the project verdict. The project layer can remove a
/// repeated question for an ordinary typed operation, exactly as a session permission does; it
/// can never turn a global denial into anything else, and it can always add a question or a
/// denial.
pub fn combine(global: &crate::Decision, project: &Outcome, risk: Risk) -> crate::Decision {
    use crate::Decision;
    match (global, project.verdict) {
        (Decision::Deny(reason), _) => Decision::Deny(reason),
        (_, Verdict::Deny) => Decision::Deny("Denied by the project permission policy"),
        (_, Verdict::Ask) => Decision::RequireConfirmation,
        (Decision::RequireConfirmation, Verdict::Allow) if risk.sensitive() => {
            Decision::RequireConfirmation
        }
        (_, Verdict::Allow) => Decision::Allow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Decision;

    fn policy() -> ProjectPolicy {
        ProjectPolicy::start_working(
            "robotgame",
            "RobotGame",
            "/projects/robotgame",
            [
                "org.blender.Blender".to_string(),
                "org.godotengine.Godot".to_string(),
            ],
        )
        .unwrap()
    }

    fn request<'a>(
        command: &'a str,
        risk: Risk,
        effects: &'a BTreeSet<Effect>,
    ) -> ProjectRequest<'a> {
        ProjectRequest {
            command,
            risk,
            app: Some("org.blender.Blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: None,
            effects,
        }
    }

    fn effects(list: &[Effect]) -> BTreeSet<Effect> {
        list.iter().copied().collect()
    }

    #[test]
    fn usual_work_in_a_listed_application_is_allowed() {
        let none = effects(&[]);
        let outcome =
            policy().evaluate(&request("light.add", Risk::MutatingReversible, &none), None);
        assert_eq!(outcome.verdict, Verdict::Allow);
        assert_eq!(outcome.source, Source::Rows);
    }

    #[test]
    fn an_unlisted_application_asks() {
        let none = effects(&[]);
        let mut asked = request("cell.set", Risk::Mutating, &none);
        asked.app = Some("org.libreoffice.Calc");
        let outcome = policy().evaluate(&asked, None);
        assert_eq!(outcome.verdict, Verdict::Ask);
        assert_eq!(outcome.source, Source::OtherApps);
    }

    #[test]
    fn the_strictest_row_decides() {
        let modify = effects(&[Effect::CreateFile, Effect::ModifyFile]);
        let outcome = policy().evaluate(&request("scene.save", Risk::Mutating, &modify), None);
        assert_eq!(outcome.verdict, Verdict::Ask);
        assert_eq!(outcome.source, Source::Effect(Effect::ModifyFile));
        let outside = effects(&[Effect::Export, Effect::OutsideProject]);
        let outcome = policy().evaluate(&request("mesh.export", Risk::Mutating, &outside), None);
        assert_eq!(outcome.verdict, Verdict::Deny);
        assert_eq!(outcome.source, Source::Effect(Effect::OutsideProject));
    }

    #[test]
    fn sensitive_classes_never_resolve_to_allow() {
        let none = effects(&[]);
        let mut open = policy();
        open.effects.clear();
        for risk in [
            Risk::Destructive,
            Risk::SecretAccess,
            Risk::CodeExecution,
            Risk::PrivilegeSensitive,
        ] {
            let outcome = open.evaluate(&request("object.delete", risk, &none), None);
            assert_eq!(outcome.verdict, Verdict::Ask, "{risk:?}");
            assert_eq!(outcome.source, Source::SensitiveClass);
        }
    }

    #[test]
    fn a_policy_cannot_allow_deleting_running_code_publishing_or_installing() {
        for effect in [
            Effect::DeleteFile,
            Effect::RunCode,
            Effect::Publish,
            Effect::Install,
        ] {
            let mut policy = policy();
            policy.effects.insert(effect, Setting::Allow);
            assert!(policy.validate().is_err(), "{effect:?}");
            policy.effects.insert(effect, Setting::Ask);
            assert!(policy.validate().is_ok());
            let has = effects(&[effect]);
            let outcome = policy.evaluate(&request("x.y", Risk::Mutating, &has), None);
            assert_eq!(outcome.verdict, Verdict::Ask);
        }
    }

    #[test]
    fn free_form_changes_ask_even_where_rows_allow() {
        let none = effects(&[]);
        let mut typing = request("input.type", Risk::Mutating, &none);
        typing.typed = false;
        let outcome = policy().evaluate(&typing, None);
        assert_eq!(outcome.verdict, Verdict::Ask);
        assert_eq!(outcome.source, Source::FreeForm);
        assert!(Rule::from_request(&typing, "r1", "card", 0).is_err());
    }

    #[test]
    fn a_remembered_rule_covers_exactly_what_its_description_says() {
        let export = effects(&[Effect::Export, Effect::ModifyFile]);
        let mut asked = request("mesh.export_glb", Risk::Mutating, &export);
        asked.path = Some("outputs/robot.glb");
        let mut policy = policy();
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        let rule = Rule::from_request(&asked, "r1", "approval card", 10).unwrap();
        assert_eq!(
            rule.describe(),
            "mesh.export_glb (driver:blender) in org.blender.Blender, only inside outputs/, \
             may modify existing files, export and nothing else"
        );
        policy.remember(rule).unwrap();
        let outcome = policy.evaluate(&asked, None);
        assert_eq!(outcome.verdict, Verdict::Allow);
        assert_eq!(outcome.rule(), Some("r1"));

        // Same folder, another file: covered. A sibling folder with the same prefix: not.
        asked.path = Some("outputs/deep/robot2.glb");
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Allow);
        asked.path = Some("outputs2/robot.glb");
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        asked.path = Some("outputs/../secrets/robot.glb");
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        asked.path = None;
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        asked.path = Some("outputs/robot.glb");

        // Another command, application, provider, a higher risk or one more effect: not covered.
        let mut other = asked;
        other.command = "scene.save";
        assert_eq!(policy.evaluate(&other, None).verdict, Verdict::Ask);
        let mut other = asked;
        other.app = Some("org.godotengine.Godot");
        assert_eq!(policy.evaluate(&other, None).verdict, Verdict::Ask);
        let mut other = asked;
        other.provider = "driver:other";
        assert_eq!(policy.evaluate(&other, None).verdict, Verdict::Ask);
        let more = effects(&[Effect::Export, Effect::ModifyFile, Effect::OverwriteFile]);
        let mut other = asked;
        other.effects = &more;
        assert_eq!(policy.evaluate(&other, None).verdict, Verdict::Ask);
        let reversible = effects(&[Effect::ModifyFile]);
        let mut low = request("mesh.export_glb", Risk::MutatingReversible, &reversible);
        low.path = Some("outputs/a.glb");
        let low_rule = Rule::from_request(&low, "r2", "approval card", 10).unwrap();
        let mut high = low;
        high.risk = Risk::Mutating;
        assert!(low_rule.covers(&low));
        assert!(!low_rule.covers(&high));
    }

    #[test]
    fn a_rule_never_overrides_a_denial() {
        let export = effects(&[Effect::Export, Effect::ModifyFile]);
        let mut asked = request("mesh.export_glb", Risk::Mutating, &export);
        asked.path = Some("outputs/robot.glb");
        let mut policy = policy();
        policy
            .remember(Rule::from_request(&asked, "r1", "approval card", 0).unwrap())
            .unwrap();
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Allow);

        let mut denied = policy.clone();
        denied.effects.insert(Effect::Export, Setting::Deny);
        assert_eq!(denied.evaluate(&asked, None).verdict, Verdict::Deny);

        let mut never = policy.clone();
        never.never.insert(Never::Command("mesh.export_glb".into()));
        assert!(matches!(
            never.evaluate(&asked, None).source,
            Source::Never(Never::Command(_))
        ));

        let limit = TaskLimit {
            read_only: true,
            ..Default::default()
        };
        let outcome = policy.evaluate(&asked, Some(&limit));
        assert_eq!(outcome.verdict, Verdict::Deny);
        assert_eq!(outcome.source, Source::TaskLimit);
    }

    #[test]
    fn negative_rules_hold_against_every_permission() {
        let mut policy = policy();
        policy.effects.clear();
        policy.never = [
            Never::Delete,
            Never::Overwrite,
            Never::OutsideProject,
            Never::Publish,
            Never::RunCode,
            Never::Install,
            Never::Clipboard,
            Never::App("org.godotengine.Godot".into()),
        ]
        .into();
        let cases: [(Risk, &[Effect], Option<&str>); 8] = [
            (Risk::Destructive, &[], None),
            (Risk::Mutating, &[Effect::OverwriteFile], None),
            (Risk::Mutating, &[Effect::OutsideProject], None),
            (Risk::Mutating, &[Effect::Publish], None),
            (Risk::CodeExecution, &[], None),
            (Risk::Mutating, &[Effect::Install], None),
            (Risk::ReadOnly, &[Effect::Clipboard], None),
            (Risk::ReadOnly, &[], Some("org.godotengine.Godot")),
        ];
        for (risk, list, app) in cases {
            let list = effects(list);
            let mut asked = request("x.y", risk, &list);
            if let Some(app) = app {
                asked.app = Some(app);
            }
            let outcome = policy.evaluate(&asked, None);
            assert_eq!(outcome.verdict, Verdict::Deny, "{risk:?} {list:?}");
            assert!(matches!(outcome.source, Source::Never(_)));
            // Not even an approval the global policy would accept turns it around.
            assert!(matches!(
                combine(&Decision::Allow, &outcome, risk),
                Decision::Deny(_)
            ));
        }
    }

    #[test]
    fn a_task_limit_only_narrows() {
        let none = effects(&[]);
        let policy = policy();
        let edit = request("light.add", Risk::MutatingReversible, &none);
        let look = request("scene.inspect", Risk::ReadOnly, &none);
        let read_only = TaskLimit {
            read_only: true,
            ..Default::default()
        };
        assert_eq!(
            policy.evaluate(&edit, Some(&read_only)).verdict,
            Verdict::Deny
        );
        assert_eq!(
            policy.evaluate(&look, Some(&read_only)).verdict,
            Verdict::Allow
        );

        let godot_only = TaskLimit {
            apps: Some(["org.godotengine.Godot".to_string()].into()),
            ..Default::default()
        };
        assert_eq!(
            policy.evaluate(&look, Some(&godot_only)).verdict,
            Verdict::Deny
        );

        let renders = TaskLimit {
            folders: Some(["renders".to_string()].into()),
            ..Default::default()
        };
        let create = effects(&[Effect::CreateFile]);
        let mut write = request("render.still", Risk::Mutating, &create);
        write.path = Some("renders/a.png");
        assert_eq!(
            policy.evaluate(&write, Some(&renders)).verdict,
            Verdict::Allow
        );
        write.path = Some("outputs/a.png");
        assert_eq!(
            policy.evaluate(&write, Some(&renders)).verdict,
            Verdict::Deny
        );

        // A limit never allows what the policy asks about or denies.
        let mut calc = look;
        calc.app = Some("org.libreoffice.Calc");
        let calc_only = TaskLimit {
            apps: Some(["org.libreoffice.Calc".to_string()].into()),
            ..Default::default()
        };
        assert_eq!(
            policy.evaluate(&calc, Some(&calc_only)).verdict,
            Verdict::Ask
        );

        let both = read_only.narrowed_by(&godot_only).narrowed_by(&TaskLimit {
            folders: Some(["renders/final".to_string()].into()),
            ..Default::default()
        });
        let both = both.narrowed_by(&renders);
        assert!(both.read_only);
        assert_eq!(both.apps, godot_only.apps);
        assert_eq!(both.folders, Some(["renders/final".to_string()].into()));
        let disjoint = godot_only.narrowed_by(&calc_only);
        assert_eq!(disjoint.apps, Some(BTreeSet::new()));
        assert_eq!(
            policy.evaluate(&look, Some(&disjoint)).verdict,
            Verdict::Deny
        );
    }

    #[test]
    fn revoked_and_suspended_rules_stop_at_the_next_operation() {
        let modify = effects(&[Effect::ModifyFile]);
        let mut asked = request("material.set", Risk::MutatingReversible, &modify);
        asked.path = Some("assets/robot.blend");
        let mut policy = policy();
        policy
            .remember(Rule::from_request(&asked, "r1", "approval card", 0).unwrap())
            .unwrap();
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Allow);
        policy.suspend("r1", "Stopped by the owner").unwrap();
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        let removed = policy.revoke("r1").unwrap();
        assert_eq!(removed.id, "r1");
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);
        assert!(policy.revoke("r1").is_err());
    }

    #[test]
    fn changed_conditions_stop_rules() {
        let modify = effects(&[Effect::ModifyFile]);
        let mut asked = request("material.set", Risk::MutatingReversible, &modify);
        asked.path = Some("assets/robot.blend");
        let mut base = policy();
        base.apps.get_mut("org.blender.Blender").unwrap().executable =
            Some("blender.exe#sha256:aa".into());
        base.remember(Rule::from_request(&asked, "r1", "approval card", 0).unwrap())
            .unwrap();
        let same = Conditions {
            root: "/projects/robotgame".into(),
            executables: [(
                "org.blender.Blender".to_string(),
                "blender.exe#sha256:aa".to_string(),
            )]
            .into(),
            provider_versions: [("driver:blender".to_string(), "1.1.0".to_string())].into(),
        };

        let mut policy = base.clone();
        assert!(policy.revalidate(&same).is_empty());
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Allow);

        let mut moved = same.clone();
        moved.root = "/elsewhere/robotgame".into();
        let mut policy = base.clone();
        let stopped = policy.revalidate(&moved);
        assert_eq!(stopped[0].state, RuleState::Suspended);
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);

        let mut swapped = same.clone();
        swapped
            .executables
            .insert("org.blender.Blender".into(), "blender.exe#sha256:bb".into());
        let mut policy = base.clone();
        assert_eq!(policy.revalidate(&swapped)[0].state, RuleState::Suspended);
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);

        let mut updated = same.clone();
        updated
            .provider_versions
            .insert("driver:blender".into(), "1.2.0".into());
        let mut policy = base.clone();
        assert_eq!(policy.revalidate(&updated)[0].state, RuleState::Review);
        assert_eq!(policy.evaluate(&asked, None).verdict, Verdict::Ask);

        // Even before revalidation runs, a rule saved under another version does not match.
        let mut newer = asked;
        newer.provider_version = Some("1.2.0");
        assert_eq!(base.evaluate(&newer, None).verdict, Verdict::Ask);
    }

    #[test]
    fn use_is_recorded_without_changing_the_digest() {
        let modify = effects(&[Effect::ModifyFile]);
        let mut asked = request("material.set", Risk::MutatingReversible, &modify);
        asked.path = Some("assets/robot.blend");
        let mut policy = policy();
        policy
            .remember(Rule::from_request(&asked, "r1", "approval card", 100).unwrap())
            .unwrap();
        let digest = policy.digest().unwrap();
        assert_eq!(policy.unused_rules(100 + 30 * 86_400, 30).len(), 1);
        policy.record_use("r1", 100 + 29 * 86_400);
        assert_eq!(policy.rules[0].uses, 1);
        assert_eq!(policy.digest().unwrap(), digest);
        assert!(policy.unused_rules(100 + 30 * 86_400, 30).is_empty());
        policy.suspend("r1", "Stopped by the owner").unwrap();
        assert_ne!(policy.digest().unwrap(), digest);
    }

    #[test]
    fn changes_say_whether_they_widen() {
        let old = policy();
        assert!(old.changes_to(&old).is_empty());

        let mut narrower = old.clone();
        narrower.effects.insert(Effect::Export, Setting::Ask);
        narrower.never.insert(Never::Overwrite);
        narrower.apps.get_mut("org.blender.Blender").unwrap().edit = Setting::Ask;
        let changes = old.changes_to(&narrower);
        assert_eq!(changes.len(), 3);
        assert!(changes.iter().all(|change| !change.widens));

        let mut wider = old.clone();
        wider.effects.insert(Effect::ModifyFile, Setting::Allow);
        wider.other_apps.look = Setting::Allow;
        wider.root = "/elsewhere".into();
        wider.effects.remove(&Effect::Clipboard);
        let changes = old.changes_to(&wider);
        assert_eq!(changes.len(), 4);
        assert!(changes.iter().all(|change| change.widens), "{changes:?}");

        let modify = effects(&[Effect::ModifyFile]);
        let mut asked = request("material.set", Risk::MutatingReversible, &modify);
        asked.path = Some("assets/robot.blend");
        let mut with_rule = old.clone();
        with_rule
            .remember(Rule::from_request(&asked, "r1", "approval card", 0).unwrap())
            .unwrap();
        let added = old.changes_to(&with_rule);
        assert!(added.len() == 1 && added[0].widens);
        let removed = with_rule.changes_to(&old);
        assert!(removed.len() == 1 && !removed[0].widens);
        let mut stopped = with_rule.clone();
        stopped.suspend("r1", "Stopped by the owner").unwrap();
        assert!(!with_rule.changes_to(&stopped)[0].widens);
        assert!(stopped.changes_to(&with_rule)[0].widens);
        let mut used = with_rule.clone();
        used.record_use("r1", 5);
        assert!(with_rule.changes_to(&used).is_empty());
        let mut rescoped = with_rule.clone();
        rescoped.rules[0].folder = None;
        assert!(with_rule.changes_to(&rescoped)[0].widens);
    }

    #[test]
    fn the_project_layer_never_lifts_a_global_decision() {
        let allow = Outcome::new(Verdict::Allow, Source::Rows, "");
        let ask = Outcome::new(Verdict::Ask, Source::Rows, "");
        let deny = Outcome::new(Verdict::Deny, Source::Rows, "");
        let globally_denied = Decision::Deny("no capability");
        for outcome in [&allow, &ask, &deny] {
            assert_eq!(
                combine(&globally_denied, outcome, Risk::ReadOnly),
                globally_denied
            );
        }
        // Removes a repeated question for an ordinary operation, as a session permission does.
        assert_eq!(
            combine(&Decision::RequireConfirmation, &allow, Risk::Mutating),
            Decision::Allow
        );
        // Never for a sensitive class, whatever produced the verdict.
        assert_eq!(
            combine(&Decision::RequireConfirmation, &allow, Risk::CodeExecution),
            Decision::RequireConfirmation
        );
        // Adds a question or a denial the global policy did not have.
        assert_eq!(
            combine(&Decision::Allow, &ask, Risk::MutatingReversible),
            Decision::RequireConfirmation
        );
        assert!(matches!(
            combine(&Decision::Allow, &deny, Risk::ReadOnly),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn stored_documents_reject_unknown_fields_and_bad_rules() {
        let mut value = serde_json::to_value(policy()).unwrap();
        let round: ProjectPolicy = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(round, policy());
        value["confirmed"] = serde_json::json!(true);
        assert!(serde_json::from_value::<ProjectPolicy>(value).is_err());

        let none = effects(&[]);
        let mut rule =
            Rule::from_request(&request("a.b", Risk::Mutating, &none), "r1", "card", 0).unwrap();
        rule.risk = Risk::CodeExecution;
        let mut bad = policy();
        bad.rules.push(rule);
        assert!(bad.validate().is_err());

        let mut duplicate = policy();
        for _ in 0..2 {
            duplicate.rules.push(
                Rule::from_request(&request("a.b", Risk::Mutating, &none), "r1", "card", 0)
                    .unwrap(),
            );
        }
        assert!(duplicate.validate().is_err());
        let delete = effects(&[Effect::DeleteFile]);
        assert!(
            Rule::from_request(&request("a.b", Risk::Mutating, &delete), "r1", "card", 0).is_err()
        );
        assert!(
            Rule::from_request(&request("a.b", Risk::Destructive, &none), "r1", "card", 0).is_err()
        );
    }

    #[test]
    fn rules_of_an_integration_that_is_not_present_are_left_alone() {
        let mut policy = policy();
        let modify = effects(&[Effect::ModifyFile]);
        let rule = Rule::from_request(
            &request("material.set", Risk::MutatingReversible, &modify),
            "r1",
            "approval",
            0,
        )
        .unwrap();
        policy.remember(rule).unwrap();
        policy
            .apps
            .get_mut("org.blender.Blender")
            .unwrap()
            .executable = Some("blender-5".into());
        let absent = Conditions {
            root: policy.root.clone(),
            executables: BTreeMap::new(),
            provider_versions: BTreeMap::new(),
        };
        assert!(policy.revalidate(&absent).is_empty());
        assert_eq!(policy.rules[0].state, RuleState::Active);
    }

    #[test]
    fn a_folder_limit_refuses_targets_it_cannot_place() {
        let policy = policy();
        let limit = TaskLimit {
            apps: None,
            folders: Some(["assets".to_string()].into()),
            read_only: false,
        };
        let outside = effects(&[Effect::OutsideProject]);
        let leaving = request("file.export", Risk::MutatingReversible, &outside);
        let outcome = policy.evaluate(&leaving, Some(&limit));
        assert_eq!(
            (outcome.verdict, outcome.source),
            (Verdict::Deny, Source::TaskLimit)
        );

        let none = effects(&[]);
        let unplaced = request("material.set", Risk::MutatingReversible, &none);
        assert_eq!(
            policy.evaluate(&unplaced, Some(&limit)).source,
            Source::TaskLimit
        );
        let looking = request("scene.inspect", Risk::ReadOnly, &none);
        assert_eq!(
            policy.evaluate(&looking, Some(&limit)).verdict,
            Verdict::Allow
        );
        let mut inside = unplaced;
        inside.path = Some("assets/robot.blend");
        assert_eq!(
            policy.evaluate(&inside, Some(&limit)).verdict,
            Verdict::Allow
        );
    }

    #[test]
    fn a_moved_project_folder_puts_the_whole_policy_on_hold() {
        let mut policy = policy();
        let none = effects(&[]);
        let edit = request("material.set", Risk::MutatingReversible, &none);
        assert_eq!(policy.evaluate(&edit, None).verdict, Verdict::Allow);

        let confirmed = policy.clone();
        policy.revalidate(&Conditions {
            root: "/elsewhere/robotgame".into(),
            executables: BTreeMap::new(),
            provider_versions: BTreeMap::new(),
        });
        let outcome = policy.evaluate(&edit, None);
        assert_eq!(
            (outcome.verdict, outcome.source),
            (Verdict::Ask, Source::Held)
        );
        // Denials still hold while the policy waits.
        let delete = effects(&[Effect::DeleteFile]);
        let deleting = request("file.delete", Risk::Destructive, &delete);
        assert_eq!(policy.evaluate(&deleting, None).verdict, Verdict::Deny);

        // Putting it on hold removes authority; lifting the hold is the owner's to confirm.
        assert!(
            confirmed
                .changes_to(&policy)
                .iter()
                .all(|change| !change.widens)
        );
        assert!(
            policy
                .changes_to(&confirmed)
                .iter()
                .any(|change| change.widens)
        );
    }

    #[test]
    fn remembering_needs_the_application_and_the_integration_version() {
        let modify = effects(&[Effect::ModifyFile]);
        let mut unknown_app = request("material.set", Risk::MutatingReversible, &modify);
        unknown_app.app = None;
        assert!(Rule::from_request(&unknown_app, "r1", "approval card", 0).is_err());
        let mut unknown_version = request("material.set", Risk::MutatingReversible, &modify);
        unknown_version.provider_version = None;
        assert!(Rule::from_request(&unknown_version, "r1", "approval card", 0).is_err());

        let mut policy = policy();
        policy.other_apps.executable = Some("sha256:abc".into());
        assert!(policy.validate().is_err());
    }

    #[test]
    fn tying_an_application_to_a_program_keeps_its_access_and_an_earlier_choice() {
        let mut policy = ProjectPolicy::start_working("demo", "Demo", "/work/demo", []).unwrap();
        policy.other_apps.look = Setting::Allow;
        policy.tie_to_program("org.example.Editor", "exe:/opt/editor".into());
        let access = &policy.apps["org.example.Editor"];
        assert_eq!(access.look, Setting::Allow);
        assert_eq!(access.edit, policy.other_apps.edit);
        assert_eq!(access.executable.as_deref(), Some("exe:/opt/editor"));

        policy.tie_to_program("org.example.Editor", "exe:/tmp/editor".into());
        assert_eq!(
            policy.apps["org.example.Editor"].executable.as_deref(),
            Some("exe:/opt/editor")
        );
        assert!(policy.other_apps.executable.is_none());
        policy.validate().unwrap();
    }
}
