use semwright_adapters::chromium::BrowserConfig;
use semwright_driver_sdk::Manifest as DriverManifest;
use semwright_federation::StdioUpstreamConfig;
use semwright_platform_common::{Application, TextRecognition};
use semwright_plugin_sdk::Manifest;
use semwright_policy::PolicyConfig;
#[cfg(unix)]
use semwright_protocol::current_uid;
use semwright_protocol::private_directory;
use semwright_types::*;
use serde::Deserialize;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub applications: BTreeMap<String, Application>,
    #[serde(default)]
    pub browser: BrowserConfig,
    /// Owner-pinned recognizer for `screen.read_elements` on Linux.
    #[serde(default)]
    pub text_recognition: TextRecognition,
    /// Linux-only peer-credentialed Blender socket (protocol 1), used while it exists.
    pub blender_socket: Option<PathBuf>,
    /// Blender add-on loopback endpoint file (protocol 2). Defaults per OS when unset.
    #[serde(default)]
    pub blender_endpoint: Option<PathBuf>,
    /// Trusted executables explicitly selected by the owner. Tool calls remain policy-gated.
    #[serde(default)]
    pub trusted_mcp_stdio_upstreams: Vec<StdioUpstreamConfig>,
    /// Owner opt-in to govern code-running MCP tools through shadow copies, one `[[governed]]`
    /// table per application profile.
    #[serde(default)]
    pub governed: Vec<semwright_core::governed::GovernedProfileConfig>,
    #[serde(default)]
    pub plugins: Vec<PathBuf>,
    #[serde(default)]
    pub drivers: Vec<PathBuf>,
    #[serde(default)]
    pub driver_network: bool,
    /// Owner opt-in to bounded restart of the same verified, sandboxed driver.
    /// Mutations with uncertain outcomes are never replayed automatically.
    #[serde(default)]
    pub driver_recovery: bool,
    /// Owner opt-in; manifests cannot grant NVIDIA device authority on their own.
    #[serde(default)]
    pub driver_nvidia_gpu: bool,
    #[serde(default)]
    pub plugin_network: bool,
    #[serde(default)]
    pub mcp_network: bool,
    #[serde(default = "audit_bytes")]
    pub audit_max_bytes: u64,
    #[serde(default = "retention")]
    pub audit_retention: usize,
    /// Concurrently retained IPC sessions. Connected sessions and sessions with unfinished
    /// work are never evicted, so raising this only helps many simultaneous clients.
    #[serde(default = "max_sessions")]
    pub max_sessions: usize,
}
fn max_sessions() -> usize {
    crate::server::DEFAULT_MAX_SESSIONS
}
fn audit_bytes() -> u64 {
    8 * 1024 * 1024
}
fn retention() -> usize {
    4
}
impl Default for Config {
    fn default() -> Self {
        Self {
            policy: PolicyConfig::default(),
            applications: BTreeMap::new(),
            browser: BrowserConfig::default(),
            text_recognition: TextRecognition::default(),
            blender_socket: None,
            blender_endpoint: None,
            trusted_mcp_stdio_upstreams: vec![],
            governed: Vec::new(),
            plugins: vec![],
            drivers: vec![],
            driver_network: false,
            driver_recovery: false,
            driver_nvidia_gpu: false,
            plugin_network: false,
            mcp_network: false,
            audit_max_bytes: audit_bytes(),
            audit_retention: retention(),
            max_sessions: max_sessions(),
        }
    }
}
#[cfg(unix)]
pub fn owner_text(path: &Path, max: usize) -> Result<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != current_uid()
        || meta.mode() & 0o777 != 0o600
        || meta.nlink() != 1
        || meta.len() > max as u64
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Owner configuration must be a single-link regular file, owned by this user, mode 0600, within the size limit",
        ));
    }
    let mut text = String::new();
    file.take(max as u64 + 1).read_to_string(&mut text)?;
    if text.len() > max {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Configuration grew beyond its budget",
        ));
    }
    Ok(text)
}
#[cfg(target_os = "windows")]
pub fn owner_text(path: &Path, max: usize) -> Result<String> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Owner configuration requires a parent directory"))?;
    private_directory(parent)?;
    let file = std::fs::OpenOptions::new().read(true).open(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > max as u64 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows owner configuration must be a bounded regular non-link file in a private directory",
        ));
    }
    let mut text = String::new();
    file.take(max as u64 + 1).read_to_string(&mut text)?;
    if text.len() > max {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Configuration grew beyond its budget",
        ));
    }
    Ok(text)
}
pub fn load(path: Option<&Path>) -> Result<Config> {
    match path {
        Some(path) => parse(&owner_text(path, 1_048_576)?),
        None => Ok(Config::default()),
    }
}
fn parse(text: &str) -> Result<Config> {
    let config: Config = toml::from_str(text)
        .map_err(|_| Error::invalid("Invalid owner configuration; unknown keys are rejected"))?;
    let range = crate::server::MIN_MAX_SESSIONS..=crate::server::MAX_MAX_SESSIONS;
    if !range.contains(&config.max_sessions) {
        return Err(Error::invalid(format!(
            "max_sessions must be between {} and {}",
            range.start(),
            range.end()
        )));
    }
    Ok(config)
}
pub fn driver_manifest(path: &Path) -> Result<DriverManifest> {
    let manifest: DriverManifest = serde_json::from_str(&owner_text(path, 1_048_576)?)?;
    manifest.validate()?;
    Ok(manifest)
}
pub fn manifest(path: &Path) -> Result<Manifest> {
    let manifest: Manifest = serde_json::from_str(&owner_text(path, 1_048_576)?)?;
    manifest.validate()?;
    Ok(manifest)
}
pub fn state_directory(fake: bool, runtime: &Path) -> Result<PathBuf> {
    if fake {
        let path = runtime.join("fake-state");
        private_directory(&path)?;
        return Ok(path);
    }
    let directory = semwright_platform_services::paths()?.state;
    let base = directory
        .parent()
        .ok_or_else(|| Error::invalid("State directory requires a parent"))?;
    #[cfg(unix)]
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(base)?;
    #[cfg(target_os = "windows")]
    std::fs::create_dir_all(base)?;
    private_directory(&directory)?;
    Ok(directory)
}
/// Grants exposed to generic filesystem consumers must be directory-backed.
pub fn directory_filesystem_grants(
    config: &Config,
) -> Result<Vec<semwright_policy::FilesystemGrant>> {
    let mut grants = Vec::new();
    for grant in &config.policy.filesystem {
        if std::fs::metadata(&grant.path)?.is_dir() {
            grants.push(grant.clone());
        }
    }
    Ok(grants)
}

/// `canonicalize`, in the form grants are written in. On Windows that is the plain drive form
/// (`C:\work`): Windows confinement refuses verbatim `\\?\` roots, and both sides of every
/// comparison below go through this function so they stay comparable.
fn canonical_root(path: &Path) -> Result<PathBuf> {
    let root = std::fs::canonicalize(path)?;
    #[cfg(target_os = "windows")]
    if let Some(rest) = root.to_str().and_then(|text| text.strip_prefix(r"\\?\"))
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return Ok(PathBuf::from(rest));
    }
    Ok(root)
}

pub fn confine_grants(config: &Config, protected: &[PathBuf]) -> Result<()> {
    for grant in &config.policy.filesystem {
        let root = canonical_root(&grant.path)?;
        if root != grant.path {
            return Err(Error::invalid(
                "Filesystem grant must be canonical; links in its path are not accepted",
            ));
        }
        for private in protected {
            let private = canonical_root(private)?;
            if root.starts_with(&private) || private.starts_with(&root) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Filesystem grant overlaps broker configuration, runtime or state; choose a separate project directory",
                ));
            }
        }
        for blocked in ["/proc", "/sys", "/dev", "/run"] {
            if root.starts_with(blocked) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime/device/proc trees cannot be filesystem grant roots",
                ));
            }
        }
    }
    Ok(())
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

/// Refuse grants that would expose credential, autostart or PATH locations under `home`.
/// Write grants may neither sit inside nor contain such a location. Read grants may not
/// cover a whole sensitive location or an ancestor of one; a read-only grant of a single
/// file inside one (for example a driver key file) stays possible.
pub fn confine_sensitive_grants(config: &Config, home: &Path) -> Result<()> {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    for grant in &config.policy.filesystem {
        let root = grant.path.as_path();
        for location in SENSITIVE_HOME_LOCATIONS {
            let sensitive = home.join(location);
            // `contains` includes the location itself as well as every ancestor of it.
            let contains = sensitive.starts_with(root);
            let inside = root.starts_with(&sensitive);
            let directory_inside = inside && !root.is_file();
            if contains || directory_inside || (grant.write && inside) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "Filesystem grant {:?} covers the sensitive location ~/{location}; grant a separate project directory instead",
                        grant.name
                    ),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_config_key_rejected() {
        assert!(toml::from_str::<Config>("enable_everything = true").is_err());
    }
    #[test]
    fn trusted_mcp_upstream_config_is_explicit_and_strict() {
        let parsed: Config = toml::from_str(
            r#"
[policy]
profile = "observe"
allow = ["external-mcp:fixture"]

[[trusted_mcp_stdio_upstreams]]
slug = "fixture"
program = "/usr/bin/true"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
args = ["--fixture"]
expected_name = "fixture-server"
expected_version = "1.0.0"
request_timeout_ms = 2500
"#,
        )
        .unwrap();
        assert_eq!(parsed.trusted_mcp_stdio_upstreams.len(), 1);
        assert_eq!(parsed.trusted_mcp_stdio_upstreams[0].slug, "fixture");
        assert!(parsed.policy.allow.contains("external-mcp:fixture"));
        assert!(
            toml::from_str::<Config>(
                r#"
[[trusted_mcp_stdio_upstreams]]
slug = "fixture"
program = "/usr/bin/true"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
trust_everything = true
"#
            )
            .is_err()
        );
    }

    #[test]
    fn text_recognition_takes_an_owner_pinned_tesseract() {
        let parsed: Config = toml::from_str(
            r#"
[text_recognition.tesseract]
executable = "/opt/ocr/tesseract"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
"#,
        )
        .unwrap();
        let pinned = parsed.text_recognition.tesseract.unwrap();
        assert_eq!(pinned.executable, PathBuf::from("/opt/ocr/tesseract"));
        assert!(
            toml::from_str::<Config>("")
                .unwrap()
                .text_recognition
                .tesseract
                .is_none()
        );
        assert!(
            toml::from_str::<Config>(
                r#"
[text_recognition]
search_path = true
"#
            )
            .is_err()
        );
    }

    #[test]
    fn governed_profiles_are_explicit_and_strict() {
        let parsed: Config = toml::from_str(
            r#"
[[governed]]
name = "blender"
tool = "mcp.blender.execute_blender_code_for_cli"
code_argument = "code"
path_argument = "blend_file"
denied_tools = ["mcp.blender.execute_blender_code"]
root = "blender_workspace"
upstream_shadow_directory = "/workspace/shadow"
document_suffix = ".blend"
semantic_type = "model/3d"
media_type = "application/x-blender"
adapter = "driver.blender"

[[governed]]
name = "notes"
tool = "mcp.notes.run"
code_argument = "script"
path_argument = "file"
root = "notes_workspace"
upstream_shadow_directory = "/workspace/shadow"
document_suffix = ".txt"
"#,
        )
        .unwrap();
        assert_eq!(parsed.governed.len(), 2);
        let blender = &parsed.governed[0];
        assert_eq!(blender.shadow_directory, "semwright-shadow");
        assert_eq!(blender.frozen_directory, "semwright-frozen");
        assert_eq!(blender.adapter.as_deref(), Some("driver.blender"));
        assert!(parsed.governed[1].adapter.is_none());
        assert!(
            parsed
                .governed
                .iter()
                .all(|profile| profile.validate().is_ok())
        );
        assert!(
            toml::from_str::<Config>(
                r#"
[[governed]]
name = "blender"
tool = "mcp.blender.run"
code_argument = "code"
path_argument = "blend_file"
root = "blender_workspace"
upstream_shadow_directory = "/workspace/shadow"
document_suffix = ".blend"
apply_without_approval = true
"#
            )
            .is_err()
        );
    }

    #[test]
    fn driver_configuration_is_explicit_and_strict() {
        let parsed: Config = toml::from_str(
            r#"
drivers = ["/tmp/fixture-driver.json"]
driver_network = false
"#,
        )
        .unwrap();
        assert_eq!(parsed.drivers.len(), 1);
        assert!(!parsed.driver_network);
        assert!(
            toml::from_str::<Config>(
                r#"
drivers = ["/tmp/fixture-driver.json"]
trust_driver_everything = true
"#
            )
            .is_err()
        );
    }
    #[test]
    fn driver_file_grants_are_not_exposed_as_directory_filesystem_roots() {
        let d = tempfile::tempdir().unwrap();
        let workspace = d.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let secret = d.path().join("pairing");
        let tool = d.path().join("godot");
        std::fs::write(&secret, b"secret").unwrap();
        std::fs::write(&tool, b"tool").unwrap();

        let mut c = Config::default();
        for (name, path, write) in [
            ("workspace", workspace, true),
            ("godot-pairing", secret, false),
            ("godot-runtime", tool, false),
        ] {
            c.policy.filesystem.push(semwright_policy::FilesystemGrant {
                name: name.into(),
                path: std::fs::canonicalize(path).unwrap(),
                read: true,
                write,
            });
        }

        let grants = directory_filesystem_grants(&c).unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].name, "workspace");
        assert!(grants[0].path.is_dir());
    }

    #[test]
    fn root_scope_must_not_contain_broker_state() {
        let d = tempfile::tempdir().unwrap();
        let private = d.path().join("private");
        std::fs::create_dir(&private).unwrap();
        let mut c = Config::default();
        c.policy.filesystem.push(semwright_policy::FilesystemGrant {
            name: "bad".into(),
            path: d.path().into(),
            read: true,
            write: true,
        });
        assert!(confine_grants(&c, &[private]).is_err());
    }

    #[test]
    fn nvidia_compute_owner_gate_defaults_closed_and_requires_explicit_opt_in() {
        assert!(!Config::default().driver_nvidia_gpu);
        let baseline: Config = toml::from_str("").unwrap();
        assert!(!baseline.driver_nvidia_gpu);
        let opted_in: Config = toml::from_str("driver_nvidia_gpu = true").unwrap();
        assert!(opted_in.driver_nvidia_gpu);
        assert!(!opted_in.driver_network);
        assert!(!opted_in.plugin_network);
        assert!(!opted_in.mcp_network);
    }

    #[test]
    fn generic_driver_recovery_owner_opt_in_defaults_off() {
        assert!(!Config::default().driver_recovery);
        let baseline: Config = toml::from_str("").unwrap();
        assert!(!baseline.driver_recovery);
        let opted: Config = toml::from_str("driver_recovery = true").unwrap();
        assert!(opted.driver_recovery);
        assert!(!opted.driver_network);
        assert!(!opted.driver_nvidia_gpu);
        assert!(!opted.plugin_network);
        assert!(!opted.mcp_network);
    }

    fn grant(name: &str, path: &Path, write: bool) -> semwright_policy::FilesystemGrant {
        semwright_policy::FilesystemGrant {
            name: name.into(),
            path: path.into(),
            read: true,
            write,
        }
    }

    #[test]
    fn sensitive_home_locations_cannot_be_granted() {
        let home = tempfile::tempdir().unwrap();
        let home_path = std::fs::canonicalize(home.path()).unwrap();
        for directory in [".ssh", ".config/autostart", ".local/bin", "projects/demo"] {
            std::fs::create_dir_all(home_path.join(directory)).unwrap();
        }
        std::fs::write(home_path.join(".ssh/driver_key"), "x").unwrap();
        let check = |grant| {
            let mut config = Config::default();
            config.policy.filesystem.push(grant);
            confine_sensitive_grants(&config, &home_path)
        };
        // Whole sensitive directories, their ancestors and any write inside are refused.
        assert!(check(grant("ssh", &home_path.join(".ssh"), false)).is_err());
        assert!(
            check(grant(
                "autostart",
                &home_path.join(".config/autostart"),
                true
            ))
            .is_err()
        );
        assert!(check(grant("local", &home_path.join(".local"), true)).is_err());
        assert!(check(grant("key", &home_path.join(".ssh/driver_key"), true)).is_err());
        // A read-only grant of one file inside, and ordinary project folders, stay allowed.
        std::fs::create_dir_all(home_path.join(".ssh/nested")).unwrap();
        assert!(check(grant("nested", &home_path.join(".ssh/nested"), false)).is_err());
        assert!(check(grant("key", &home_path.join(".ssh/driver_key"), false)).is_ok());
        assert!(check(grant("project", &home_path.join("projects/demo"), true)).is_ok());
    }

    #[test]
    fn max_sessions_defaults_and_is_bounded() {
        assert_eq!(parse("").unwrap().max_sessions, 32);
        assert_eq!(parse("max_sessions = 64").unwrap().max_sessions, 64);
        for value in [0, 3, 129, 4096] {
            let Err(error) = parse(&format!("max_sessions = {value}")) else {
                panic!("max_sessions = {value} was accepted");
            };
            assert_eq!(error.code, ErrorCode::InvalidArgument);
            assert!(error.message.contains("max_sessions"));
        }
    }
}
