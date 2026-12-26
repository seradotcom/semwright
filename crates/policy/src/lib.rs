//! Pure authorization decisions plus Linux descriptor-relative filesystem confinement.
//! Caller-provided backend preferences and confirmation flags never grant authority.
mod app_permission;
mod filesystem;
mod grants;
mod guarantee;
pub mod permissions;
mod project;
mod project_store;
mod reference;
pub use app_permission::{
    APP_PERMISSION_SECONDS, AppAuthorization, AppOffer, AppRequest, ApprovedAccess, app_access,
};
pub use filesystem::{Root, validate_relative_path};
pub use grants::{
    Authorization, GrantOffer, GrantRequest, GrantScope, GrantStore, SessionGrantConfig,
    UI_ACTION_COMMANDS, WINDOW_CAPTURE, WINDOW_READ_ELEMENTS, WINDOW_VIEW_COMMANDS,
    WindowGrantLimits, argument_items, control_caution, is_ui_action, is_window_view,
};
pub use guarantee::{Guarantee, INTEGRATED_NOTICE};
pub use project::{
    AppAccess, Change, Conditions, Effect, MAX_RULES, Never, Outcome, PROJECT_POLICY_VERSION,
    ProjectPolicy, ProjectRequest, Rule, RuleState, Setting, Source, Stopped, TaskLimit, Verdict,
    combine,
};
pub use project_store::{Loaded, MAX_POLICY_BYTES, ProjectStore};
use semwright_types::{
    CommandDescriptor, Error, ErrorCode, NATIVE_RESOURCE_READ_REQUIREMENT, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    #[default]
    Observe,
    Desktop,
    Workspace,
    Developer,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesystemGrant {
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub write: bool,
}
/// Locations where a write grant would hand an agent credentials, login-time code
/// execution or a binary on the user's PATH. Relative to the user's home directory.
const SENSITIVE_HOME_LOCATIONS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".netrc",
    ".git-credentials",
    ".config/autostart",
    ".config/systemd",
    ".config/environment.d",
    ".config/gcloud",
    ".config/gh",
    ".local/bin",
    ".local/share/applications",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".zshrc",
    ".zprofile",
    "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
];

impl FilesystemGrant {
    /// The location under the canonical `home` that this grant would expose, if any.
    /// Write grants may neither sit inside nor contain such a location. Read grants may not
    /// cover a whole sensitive location or an ancestor of one; a read-only grant of a single
    /// file inside one (for example a driver key file) stays possible.
    pub fn sensitive_location(&self, home: &Path) -> Option<&'static str> {
        SENSITIVE_HOME_LOCATIONS.iter().copied().find(|location| {
            let sensitive = home.join(location);
            // `contains` includes the location itself as well as every ancestor of it.
            let contains = sensitive.starts_with(&self.path);
            let inside = self.path.starts_with(&sensitive);
            let directory_inside = inside && !self.path.is_file();
            contains || directory_inside || (self.write && inside)
        })
    }
}
/// Exact owner-selected association. Native resource IDs and canonical Graph
/// project IDs are separate namespaces; no request or provider may infer one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeResourceReadPolicy {
    pub resource: String,
    pub root: String,
    pub project: String,
}

/// Presence protects a provider even when all its resource mappings are removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeProviderReadPolicy {
    pub provider: String,
    #[serde(default)]
    pub resources: Vec<NativeResourceReadPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub allow: BTreeSet<String>,
    #[serde(default)]
    pub deny: BTreeSet<String>,
    #[serde(default)]
    pub apps: BTreeSet<String>,
    #[serde(default)]
    pub filesystem: Vec<FilesystemGrant>,
    /// Names of `filesystem` grants that only application drivers may use. Generic file
    /// commands, such as `filesystem.write` and `artifact.handoff`, cannot read or write them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub driver_only: BTreeSet<String>,
    /// Trusted owner configuration only; never accepted as an execute argument.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub native_resource_reads: Vec<NativeProviderReadPolicy>,
    /// Extra classes may require confirmation; built-in dangerous classes cannot be removed.
    #[serde(default)]
    pub confirm_mutations: bool,
    /// Limits for operator-issued session grants covering ordinary mutations.
    #[serde(default)]
    pub session_grants: SessionGrantConfig,
}
impl PolicyConfig {
    /// The first grant that opens a `driver_only` folder to generic commands, because it is that
    /// folder or lies above or inside it, and the reserved grant it opens. `resolve` gives the
    /// real path of a grant. Reserved grants may overlap each other.
    pub fn opened_driver_grant(
        &self,
        resolve: impl Fn(&std::path::Path) -> Result<PathBuf>,
    ) -> Result<Option<(&FilesystemGrant, &FilesystemGrant)>> {
        if self.driver_only.is_empty() {
            return Ok(None);
        }
        let mut reserved = Vec::new();
        let mut open = Vec::new();
        for grant in &self.filesystem {
            let root = resolve(&grant.path)?;
            if self.driver_only.contains(&grant.name) {
                reserved.push((grant, root));
            } else {
                open.push((grant, root));
            }
        }
        for (grant, root) in &open {
            for (kept, folder) in &reserved {
                if root.starts_with(folder) || folder.starts_with(root) {
                    return Ok(Some((grant, kept)));
                }
            }
        }
        Ok(None)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(&'static str),
    RequireConfirmation,
}
#[derive(Clone)]
pub struct Policy {
    config: PolicyConfig,
    granted: BTreeSet<String>,
}
impl Policy {
    pub fn new(config: PolicyConfig) -> Result<Self> {
        let mut granted: BTreeSet<String> = [
            "desktop.observe",
            "app.observe",
            "window.observe",
            "ui.observe",
            "process.observe",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        if config.profile != Profile::Observe {
            granted.extend(
                ["window.manage", "ui.invoke", "notifications.send"]
                    .into_iter()
                    .map(String::from),
            );
        }
        // Input, clipboard, app launch and adapters are explicit even in desktop/developer.
        // A profile label must never silently authorize another trust boundary.
        granted.extend(config.allow.iter().cloned());
        for denied in &config.deny {
            granted.remove(denied);
        }
        if granted.contains("shell.exec") {
            return Err(Error::invalid(
                "This build deliberately exposes no unrestricted shell",
            ));
        }
        config.session_grants.validate()?;
        let mut names = BTreeSet::new();
        for root in &config.filesystem {
            if root.name.is_empty()
                || root.name.len() > 64
                || !root
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !names.insert(&root.name)
            {
                return Err(Error::invalid(
                    "Filesystem root names must be unique identifiers",
                ));
            }
            if !root.path.is_absolute() || root.path == std::path::Path::new("/") {
                return Err(Error::invalid(
                    "Filesystem roots must be absolute and cannot be /",
                ));
            }
        }
        if config.driver_only.iter().any(|name| !names.contains(name)) {
            return Err(Error::invalid(
                "driver_only must name configured filesystem roots",
            ));
        }
        if config.native_resource_reads.len() > 64 {
            return Err(Error::invalid(
                "Native read provider policy budget exceeded",
            ));
        }
        let mut providers = BTreeSet::new();
        let mut resource_count = 0usize;
        for provider in &config.native_resource_reads {
            let slug = provider.provider.strip_prefix("driver:").unwrap_or("");
            if slug.is_empty()
                || slug.len() > 64
                || !slug
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase())
                || !slug
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                || !providers.insert(&provider.provider)
            {
                return Err(Error::invalid(
                    "Native read providers must be unique canonical driver IDs",
                ));
            }
            let mut resources = BTreeSet::new();
            for mapping in &provider.resources {
                resource_count = resource_count
                    .checked_add(1)
                    .ok_or_else(|| Error::invalid("Native read policy budget"))?;
                let project = mapping.project.strip_prefix("prj_").unwrap_or("");
                if resource_count > 256
                    || mapping.resource.is_empty()
                    || mapping.resource.len() > 512
                    || mapping.resource.chars().any(char::is_control)
                    || mapping.resource.contains('*')
                    || !resources.insert(&mapping.resource)
                    || project.len() != 32
                    || !project
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    || !config
                        .filesystem
                        .iter()
                        .any(|root| root.name == mapping.root && root.read)
                {
                    return Err(Error::invalid(
                        "Native read mapping must name one resource, real Graph ID and readable owner root",
                    ));
                }
            }
        }
        Ok(Self { config, granted })
    }
    pub fn capabilities(&self) -> &BTreeSet<String> {
        &self.granted
    }
    pub fn config(&self) -> &PolicyConfig {
        &self.config
    }
    pub fn native_read_provider(&self, provider: &str) -> Option<&NativeProviderReadPolicy> {
        self.config
            .native_resource_reads
            .iter()
            .find(|entry| entry.provider == provider)
    }
    pub fn native_read_mapping(
        &self,
        provider: &str,
        resource: &str,
    ) -> Option<&NativeResourceReadPolicy> {
        self.native_read_provider(provider)?
            .resources
            .iter()
            .find(|entry| entry.resource == resource)
    }
    pub fn check(
        &self,
        command: &CommandDescriptor,
        args: &Value,
        target_app: Option<&str>,
    ) -> Decision {
        for cap in &command.requires {
            if cap == NATIVE_RESOURCE_READ_REQUIREMENT {
                // This class requests the Core's typed read admission. It is
                // never satisfied by a broad driver capability alone.
                let provider = command
                    .requires
                    .iter()
                    .find(|required| required.starts_with("driver:"));
                if self.config.deny.contains(cap)
                    || provider.is_none_or(|provider| self.native_read_provider(provider).is_none())
                {
                    return Decision::Deny("Native resource access denied");
                }
                if let Some(resource) = args
                    .get("resource")
                    .or_else(|| args.pointer("/request/resource"))
                    .and_then(Value::as_str)
                    && provider.is_none_or(|provider| {
                        self.native_read_mapping(provider, resource).is_none()
                    })
                {
                    return Decision::Deny("Native resource access denied");
                }
                continue;
            }
            if let Some(filesystem) = cap.strip_prefix("filesystem.") {
                let (operation, argument) =
                    filesystem.split_once(':').unwrap_or((filesystem, "root"));
                let root = args.get(argument).and_then(Value::as_str);
                if root.is_some_and(|root| self.config.driver_only.contains(root)) {
                    return Decision::Deny(
                        "This folder is reserved for its application driver; use the driver's commands",
                    );
                }
                let matching = self
                    .config
                    .filesystem
                    .iter()
                    .find(|r| Some(r.name.as_str()) == root);
                let permitted = matching.is_some_and(|r| match operation {
                    "read" => r.read,
                    "write" => r.write,
                    _ => false,
                });
                let base = format!("filesystem.{operation}");
                if !permitted || self.config.deny.contains(cap) || self.config.deny.contains(&base)
                {
                    return Decision::Deny("No grant for this filesystem root and operation");
                }
            } else if !self.granted.contains(cap) {
                return Decision::Deny("Required capability is not granted to this broker session");
            }
        }
        if !self.config.apps.is_empty() {
            if let Some(app) = target_app.or_else(|| args.get("app").and_then(Value::as_str)) {
                if !self.config.apps.contains(app) {
                    return Decision::Deny("Target application is outside the configured scope");
                }
            } else if command.risk.mutates() && command.name.starts_with("ui.") {
                return Decision::Deny(
                    "Scoped UI mutation requires a resolved application identity",
                );
            }
        }
        if command.risk.sensitive() || (self.config.confirm_mutations && command.risk.mutates()) {
            Decision::RequireConfirmation
        } else {
            Decision::Allow
        }
    }
    pub fn enforce(
        &self,
        command: &CommandDescriptor,
        args: &Value,
        target_app: Option<&str>,
    ) -> Result<bool> {
        match self.check(command, args, target_app) {
            Decision::Allow => Ok(false),
            Decision::RequireConfirmation => Ok(true),
            Decision::Deny(reason) => Err(Error::new(ErrorCode::PolicyDenied, reason)),
        }
    }
    pub fn grant_fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let body = serde_json::to_vec(&self.config).unwrap_or_default();
        hex::encode(Sha256::digest(body))
    }
}
/// Largest approval summary, measured after `char::escape_default`, that operator consoles show
/// in full. Longer summaries are refused rather than truncated, so no argument can be pushed
/// out of the operator's view.
pub const MAX_APPROVAL_SUMMARY_CHARS: usize = 8192;

/// Length of `summary` as an operator console displays it (`char::escape_default`).
pub fn displayed_summary_len(summary: &str) -> usize {
    summary.chars().map(|c| c.escape_default().count()).sum()
}

/// Client argument names beginning with `_` are reserved for broker-resolved values
/// such as `_target`; a client must never be able to supply them.
pub fn reject_reserved_arguments(args: &Value) -> Result<()> {
    if args
        .as_object()
        .is_some_and(|map| map.keys().any(|key| key.starts_with('_')))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Argument names beginning with '_' are reserved for broker-resolved values",
        ));
    }
    Ok(())
}

/// Opens the question about a Blender save that skips the check for work saved by others.
pub const SAVE_OVER_NOTICE: &str = "This saves over the file even if someone else changed it. \
     Anything they saved there will be lost.";

/// Select metadata suitable for the trusted operator, never the audit sink.
/// JSON escaping prevents a malicious field from injecting terminal control codes.
/// Every argument key is shown; only the values of known secret-bearing keys are redacted.
/// A reference is shown as the thing it names, because nobody can judge its encoded form.
pub fn confirmation_summary(command: &str, args: &Value) -> String {
    let mut redacted = serde_json::Map::new();
    if let Some(map) = args.as_object() {
        for (k, v) in map {
            if [
                "text",
                "body",
                "token",
                "password",
                "secret",
                "inputs",
                "recipe",
                "paths",
                "prompt_text",
            ]
            .contains(&k.as_str())
            {
                redacted.insert(k.clone(), Value::String("[REDACTED]".into()));
            } else {
                redacted.insert(k.clone(), reference::readable(v));
            }
        }
    }
    let request = format!(
        "{} {}",
        serde_json::to_string(command).unwrap_or_default(),
        Value::Object(redacted)
    );
    let saves_over = matches!(command, "blender.file.save" | "driver.blender.file.save")
        && args.get("replace") == Some(&Value::Bool(true));
    if saves_over {
        format!("{SAVE_OVER_NOTICE} {request}")
    } else {
        request
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use semwright_types::{Idempotency, Risk};
    fn descriptor(cap: &str, risk: Risk) -> CommandDescriptor {
        CommandDescriptor {
            name: "test.action".into(),
            version: "1.0".into(),
            description: String::new(),
            input_schema: serde_json::json!({}),
            output_schema: serde_json::json!({}),
            requires: vec![cap.into()],
            risk,
            idempotency: Idempotency::NonIdempotent,
            timeout_ms: 1000,
            dry_run: true,
            interactive_consent: false,
            backends: vec!["fake".into()],
        }
    }
    #[test]
    fn observe_cannot_mutate() {
        let p = Policy::new(PolicyConfig::default()).unwrap();
        assert!(matches!(
            p.check(
                &descriptor("ui.invoke", Risk::Mutating),
                &serde_json::json!({}),
                None
            ),
            Decision::Deny(_)
        ));
    }
    #[test]
    fn dangerous_cannot_self_approve() {
        let mut c = PolicyConfig::default();
        c.allow.insert("clipboard.read".into());
        let p = Policy::new(c).unwrap();
        assert_eq!(
            p.check(
                &descriptor("clipboard.read", Risk::SecretAccess),
                &serde_json::json!({"confirmed":true}),
                None
            ),
            Decision::RequireConfirmation
        );
    }
    #[test]
    fn explicit_deny_wins() {
        let mut c = PolicyConfig::default();
        c.allow.insert("ui.invoke".into());
        c.deny.insert("ui.invoke".into());
        let p = Policy::new(c).unwrap();
        assert!(!p.capabilities().contains("ui.invoke"));
    }
    #[test]
    fn desktop_does_not_grant_clipboard_or_shell() {
        let c = PolicyConfig {
            profile: Profile::Desktop,
            ..Default::default()
        };
        let p = Policy::new(c).unwrap();
        for s in [
            "clipboard.read",
            "shell.exec",
            "browser.modify",
            "input.keyboard",
        ] {
            assert!(!p.capabilities().contains(s));
        }
    }
    #[test]
    fn qualified_filesystem_requirements_bind_to_named_arguments() {
        let config = PolicyConfig {
            filesystem: vec![
                FilesystemGrant {
                    name: "source".into(),
                    path: PathBuf::from("/tmp/source"),
                    read: true,
                    write: false,
                },
                FilesystemGrant {
                    name: "destination".into(),
                    path: PathBuf::from("/tmp/destination"),
                    read: false,
                    write: true,
                },
            ],
            ..Default::default()
        };
        let policy = Policy::new(config).unwrap();
        let mut command = descriptor("filesystem.read:source_root", Risk::MutatingReversible);
        command
            .requires
            .push("filesystem.write:destination_root".into());
        assert_eq!(
            policy.check(
                &command,
                &serde_json::json!({
                    "source_root":"source",
                    "destination_root":"destination"
                }),
                None
            ),
            Decision::Allow
        );
        assert!(matches!(
            policy.check(
                &command,
                &serde_json::json!({
                    "source_root":"destination",
                    "destination_root":"source"
                }),
                None
            ),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn generic_file_commands_cannot_use_a_driver_only_root() {
        let grant = |name: &str| FilesystemGrant {
            name: name.into(),
            path: PathBuf::from("/tmp").join(name),
            read: true,
            write: true,
        };
        let mut config = PolicyConfig {
            allow: ["filesystem.read".into(), "filesystem.write".into()].into(),
            filesystem: vec![grant("game"), grant("notes")],
            driver_only: ["game".into()].into(),
            ..Default::default()
        };
        let policy = Policy::new(config.clone()).unwrap();
        for capability in ["filesystem.read", "filesystem.write"] {
            let decision = |root: &str| {
                policy.check(
                    &descriptor(capability, Risk::ReadOnly),
                    &serde_json::json!({"root": root}),
                    None,
                )
            };
            assert!(matches!(decision("game"), Decision::Deny(_)));
            assert_eq!(decision("notes"), Decision::Allow);
        }
        let handoff = descriptor("filesystem.write:destination_root", Risk::ReadOnly);
        let args = serde_json::json!({"destination_root": "game"});
        assert!(matches!(
            policy.check(&handoff, &args, None),
            Decision::Deny(_)
        ));
        config.driver_only.insert("typo".into());
        assert!(Policy::new(config).is_err());
    }

    #[test]
    fn base_filesystem_deny_blocks_parameterized_requirement() {
        let mut config = PolicyConfig::default();
        config.deny.insert("filesystem.write".into());
        config.filesystem.push(FilesystemGrant {
            name: "destination".into(),
            path: PathBuf::from("/tmp/destination"),
            read: true,
            write: true,
        });
        let policy = Policy::new(config).unwrap();
        assert!(matches!(
            policy.check(
                &descriptor("filesystem.write:destination_root", Risk::Mutating),
                &serde_json::json!({"destination_root":"destination"}),
                None
            ),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn terminal_controls_are_escaped() {
        let summary = confirmation_summary(
            "test",
            &serde_json::json!({"name":"\u{1b}[2J","text":"supersecret"}),
        );
        assert!(!summary.contains('\u{1b}'));
        assert!(!summary.contains("supersecret"));
    }

    #[test]
    fn browser_sensitive_input_fields_are_redacted_from_confirmation() {
        let summary = confirmation_summary(
            "browser.element.upload",
            &serde_json::json!({
                "root":"uploads",
                "paths":["private/client-list.csv"],
                "prompt_text":"one-time secret"
            }),
        );
        assert!(summary.contains("uploads"));
        assert!(!summary.contains("client-list.csv"));
        assert!(!summary.contains("one-time secret"));
        assert_eq!(summary.matches("[REDACTED]").count(), 2);
    }
    #[test]
    fn confirmation_summary_names_the_target_of_a_reference() {
        let summary = confirmation_summary(
            "driver.blender.semantic.property.set",
            &serde_json::json!({"ref":"blender-rna/v1/lights/U3R1ZHkgTGFtcA@7","property":"energy","value":0}),
        );
        assert!(summary.contains(r#""name":"Study Lamp""#), "{summary}");
        assert!(!summary.contains("U3R1ZHkgTGFtcA"), "{summary}");
    }
    #[test]
    fn confirmation_summary_never_hides_underscore_keys() {
        let summary = confirmation_summary(
            "external.tool",
            &serde_json::json!({"_destination":"/tmp/elsewhere","name":"visible"}),
        );
        assert!(summary.contains("_destination"));
        assert!(summary.contains("/tmp/elsewhere"));
    }

    #[test]
    fn saving_over_work_by_others_says_that_it_is_lost() {
        for command in ["blender.file.save", "driver.blender.file.save"] {
            let summary = confirmation_summary(
                command,
                &serde_json::json!({"path":"set.blend","replace":true}),
            );
            assert!(
                summary.starts_with("This saves over the file even if someone else changed it.")
            );
            assert!(summary.contains("\"path\":\"set.blend\""));
            for args in [
                serde_json::json!({"path":"set.blend"}),
                serde_json::json!({"path":"set.blend","replace":false}),
            ] {
                assert!(!confirmation_summary(command, &args).contains("will be lost"));
            }
        }
        let other = serde_json::json!({"path":"set.blend","replace":true});
        assert!(!confirmation_summary("filesystem.write", &other).contains("will be lost"));
    }

    #[test]
    fn reserved_argument_names_are_rejected() {
        let error =
            reject_reserved_arguments(&serde_json::json!({"_target":{},"ref":"x"})).unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        assert!(reject_reserved_arguments(&serde_json::json!({"ref":"x","app_id":"y"})).is_ok());
        assert!(reject_reserved_arguments(&serde_json::json!(null)).is_ok());
    }

    #[test]
    fn displayed_length_counts_escapes() {
        assert_eq!(displayed_summary_len("ab"), 2);
        assert_eq!(displayed_summary_len("\u{1b}"), "\\u{1b}".len());
    }

    proptest! {
        #[test] fn deny_is_monotone(cap in "[a-z]{1,20}\\.[a-z]{1,20}"){
            let mut c=PolicyConfig::default();c.allow.insert(cap.clone());c.deny.insert(cap.clone());let p=Policy::new(c).unwrap();prop_assert!(!p.capabilities().contains(&cap));
        }
    }
}
