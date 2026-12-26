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
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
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
    let bytes = semwright_platform_services::read_owner_private_data_file(path, max as u64)?;
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error).into())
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
/// Parsed manifest and exact UTF-8 bytes from one bounded owner-controlled read.
/// This is source custody, not a Host profile observation or execution authority.
#[derive(Clone)]
pub struct RetainedDriverManifest {
    manifest: DriverManifest,
    original: Arc<[u8]>,
}
impl RetainedDriverManifest {
    pub fn parsed(&self) -> &DriverManifest {
        &self.manifest
    }
    pub fn into_parts(self) -> (DriverManifest, Arc<[u8]>) {
        (self.manifest, self.original)
    }
}
pub fn retained_driver_manifest(path: &Path) -> Result<RetainedDriverManifest> {
    let original = owner_text(path, 1_048_576)?;
    let manifest: DriverManifest = serde_json::from_str(&original)?;
    manifest.validate()?;
    Ok(RetainedDriverManifest {
        manifest,
        original: Arc::from(original.into_bytes()),
    })
}
pub fn driver_manifest(path: &Path) -> Result<DriverManifest> {
    retained_driver_manifest(path).map(|retained| retained.manifest)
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
/// Set aside `driver_only` grants whose path no longer exists, for example after the owner moved
/// or deleted a connected project, and return their names. Only the drivers that need them stay
/// off; every other missing grant still stops the broker.
pub fn set_aside_missing_driver_grants(config: &mut Config) -> BTreeSet<String> {
    let reserved = &config.policy.driver_only;
    let missing: BTreeSet<String> = config
        .policy
        .filesystem
        .iter()
        .filter(|grant| reserved.contains(&grant.name))
        .filter(|grant| {
            std::fs::symlink_metadata(&grant.path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
        .map(|grant| grant.name.clone())
        .collect();
    config
        .policy
        .filesystem
        .retain(|grant| !missing.contains(&grant.name));
    config
        .policy
        .driver_only
        .retain(|name| !missing.contains(name));
    missing
}

/// The first grant in `missing` that `manifest` needs.
pub fn missing_driver_grant<'a>(
    manifest: &DriverManifest,
    missing: &'a BTreeSet<String>,
) -> Option<&'a str> {
    let needed = manifest
        .mounts
        .iter()
        .map(|mount| &mount.root)
        .chain(manifest.secrets.iter().map(|secret| &secret.root))
        .chain(manifest.tools.iter().map(|tool| &tool.root));
    needed
        .filter_map(|root| missing.get(root))
        .map(String::as_str)
        .next()
}

/// Grants exposed to generic filesystem consumers must be directory-backed and not reserved for
/// application drivers.
pub fn directory_filesystem_grants(
    config: &Config,
) -> Result<Vec<semwright_policy::FilesystemGrant>> {
    let mut grants = Vec::new();
    for grant in &config.policy.filesystem {
        if config.policy.driver_only.contains(&grant.name) {
            continue;
        }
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
        #[cfg(target_os = "windows")]
        let _grant_guard = semwright_platform_services::retain_windows_filesystem_grant(
            &grant.path,
            grant.read,
            grant.write,
        )?;
        let root = canonical_root(&grant.path)?;
        // On Windows the retained grant above already refuses reparse points along the path,
        // and canonicalization may lengthen 8.3 short names, so spelling equality is not required.
        #[cfg(not(target_os = "windows"))]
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

/// Refuse a grant that reaches a folder `driver_only` reserves. Names alone do not reserve one:
/// generic commands could reach it through another grant. Leaving out only the driver would not
/// do, because those commands would still reach it. `file` is the configuration to correct.
pub fn confine_driver_folders(config: &Config, file: Option<&Path>) -> Result<()> {
    if let Some((open, reserved)) = config.policy.opened_driver_grant(canonical_root)? {
        let folder = reserved.path.file_name().unwrap_or_default();
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            format!(
                "Filesystem grant {:?} reaches {:?}, which `driver_only` reserves for application drivers as {:?}. To start again, narrow or remove {:?} in {}",
                open.name,
                folder.to_string_lossy(),
                reserved.name,
                open.name,
                file.map_or_else(
                    || "the broker configuration".into(),
                    |file| file.display().to_string()
                )
            ),
        ));
    }
    Ok(())
}

/// Refuse grants that would expose credential, autostart or PATH locations under `home`.
pub fn confine_sensitive_grants(config: &Config, home: &Path) -> Result<()> {
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    for grant in &config.policy.filesystem {
        if let Some(location) = grant.sensitive_location(&home) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Filesystem grant {:?} covers the sensitive location ~/{location}; grant a separate project directory instead",
                    grant.name
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_driver_folder_is_set_aside_and_any_other_grant_is_kept() {
        let temp = tempfile::tempdir().unwrap();
        let grant = |name: &str, path: PathBuf| semwright_policy::FilesystemGrant {
            name: name.into(),
            path,
            read: true,
            write: false,
        };
        let mut config = Config::default();
        config.policy.filesystem = vec![
            grant("game", temp.path().join("moved")),
            grant("other-game", temp.path().to_path_buf()),
            grant("notes", temp.path().join("gone")),
        ];
        config.policy.driver_only = ["game".into(), "other-game".into()].into();
        let missing = set_aside_missing_driver_grants(&mut config);
        assert_eq!(missing, ["game".to_owned()].into());
        let left: Vec<_> = config.policy.filesystem.iter().map(|g| &g.name).collect();
        assert_eq!(left, ["other-game", "notes"]);
        semwright_policy::Policy::new(config.policy.clone()).unwrap();
        // The other missing folder still stops the broker.
        assert!(directory_filesystem_grants(&config).is_err());

        let manifest = include_str!("../../driver-godot/driver.manifest.example.json")
            .replace("godot-project", "game");
        let manifest: DriverManifest = serde_json::from_str(&manifest).unwrap();
        assert_eq!(missing_driver_grant(&manifest, &missing), Some("game"));
        assert_eq!(missing_driver_grant(&manifest, &BTreeSet::new()), None);
    }

    #[test]
    fn generic_file_commands_do_not_see_driver_only_folders() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        for name in ["game", "notes"] {
            let path = temp.path().join(name);
            std::fs::create_dir(&path).unwrap();
            config
                .policy
                .filesystem
                .push(semwright_policy::FilesystemGrant {
                    name: name.into(),
                    path,
                    read: true,
                    write: true,
                });
        }
        config.policy.driver_only = ["game".into()].into();
        let generic = directory_filesystem_grants(&config).unwrap();
        assert_eq!(generic.len(), 1);
        assert_eq!(generic[0].name, "notes");
    }

    #[test]
    fn no_other_grant_may_open_a_driver_only_folder() {
        let temp = tempfile::tempdir().unwrap();
        let base = canonical_root(temp.path()).unwrap();
        let (private, game) = (base.join("private"), base.join("games").join("game"));
        std::fs::create_dir(&private).unwrap();
        std::fs::create_dir_all(game.join("levels")).unwrap();
        std::fs::create_dir(base.join("games").join("game-notes")).unwrap();
        let refused = |other: &str, reserved: &[&str]| {
            let mut config = Config::default();
            for (name, path) in [
                ("game", game.clone()),
                (
                    "other",
                    other
                        .split('/')
                        .fold(base.clone(), |path, name| path.join(name)),
                ),
            ] {
                config
                    .policy
                    .filesystem
                    .push(semwright_policy::FilesystemGrant {
                        name: name.into(),
                        path,
                        read: true,
                        write: false,
                    });
            }
            config.policy.driver_only = reserved.iter().map(|name| (*name).into()).collect();
            confine_grants(&config, std::slice::from_ref(&private)).unwrap();
            confine_driver_folders(&config, Some(Path::new("owner/daemon.toml")))
                .err()
                .map(|error| {
                    assert_eq!(error.code, ErrorCode::PolicyDenied);
                    error.message
                })
        };
        for overlapping in ["games", "games/game", "games/game/levels"] {
            let message = refused(overlapping, &["game"]).expect(overlapping);
            assert!(message.contains("as \"game\""), "{message}");
            assert!(message.ends_with("remove \"other\" in owner/daemon.toml"));
            // Both reserved, or neither.
            assert_eq!(refused(overlapping, &["game", "other"]), None);
            assert_eq!(refused(overlapping, &[]), None);
        }
        // A name that only starts the same is another folder.
        assert_eq!(refused("games/game-notes", &["game"]), None);
    }

    #[cfg(unix)]
    #[test]
    fn unix_workspace_canonical_preflight_keeps_link_denial() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let parent = std::fs::canonicalize(temp.path()).unwrap();
        let workspace = parent.join("workspace");
        let private = parent.join("private");
        let alias = parent.join("alias");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&private).unwrap();
        symlink(&workspace, &alias).unwrap();
        let mut config = Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "workspace".into(),
                path: std::fs::canonicalize(&workspace).unwrap(),
                read: true,
                write: true,
            });
        confine_grants(&config, std::slice::from_ref(&private)).unwrap();
        config.policy.filesystem[0].path = alias;
        let error = confine_grants(&config, &[private])
            .expect_err("Unix workspace symlink must still be refused");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_workspace_drive_path_passes_preflight_and_confined_read_write() {
        use semwright_backend_api::{Backend, Context};
        use semwright_platform_common::filesystem::Filesystem;
        use tokio_util::sync::CancellationToken;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let private = temp.path().join("private");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&private).unwrap();
        std::fs::write(workspace.join("note.txt"), b"before").unwrap();
        let mut config = Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "workspace".into(),
                path: workspace.clone(),
                read: true,
                write: true,
            });
        let guard =
            semwright_platform_services::retain_windows_filesystem_grant(&workspace, true, true)
                .expect("valid drive path must retain the selected root");
        confine_grants(&config, &[private]).expect("valid drive path must pass preflight");
        let moved = temp.path().join("workspace-moved");
        assert!(
            std::fs::rename(&workspace, &moved).is_err(),
            "workspace must remain bound between preflight and backend open"
        );
        let backend = Filesystem::new(&config.policy.filesystem)
            .unwrap_or_else(|error| panic!("valid drive path must open confined root: {error}"));
        let context = Context {
            session: "workspace-test".into(),
            request_id: "workspace-request".into(),
            cancellation: CancellationToken::new(),
        };
        let read = backend
            .execute(
                &context,
                "filesystem.read",
                &serde_json::json!({"root":"workspace","path":"note.txt"}),
            )
            .await
            .unwrap();
        assert_eq!(read["text"], "before");
        let mut write = serde_json::json!({"root":"workspace","path":"note.txt","text":"after"});
        let existing = backend
            .existing_file(&context, "filesystem.write", &write)
            .await
            .unwrap()
            .unwrap();
        write["_replace"] = existing.fingerprint.into();
        backend
            .execute(&context, "filesystem.write", &write)
            .await
            .unwrap();
        assert_eq!(std::fs::read(workspace.join("note.txt")).unwrap(), b"after");
        drop(backend);
        drop(guard);
        std::fs::rename(&workspace, &moved).unwrap();
        assert_eq!(std::fs::read(moved.join("note.txt")).unwrap(), b"after");
    }

    #[cfg(windows)]
    #[test]
    fn windows_workspace_file_grant_passes_preflight_without_becoming_directory_root() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("owner-file.txt");
        let private = temp.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::write(&file, b"owner bytes").unwrap();
        let mut config = Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "owner-file".into(),
                path: file.clone(),
                read: true,
                write: false,
            });
        let guard =
            semwright_platform_services::retain_windows_filesystem_grant(&file, true, false)
                .expect("valid file grant must be retainable");
        confine_grants(&config, &[private]).expect("valid file grant must pass preflight");
        assert!(directory_filesystem_grants(&config).unwrap().is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), b"owner bytes");
        drop(guard);
    }

    #[cfg(windows)]
    #[test]
    fn windows_workspace_junction_is_rejected_by_preflight_and_confined_open() {
        use semwright_platform_common::filesystem::Filesystem;

        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        let private = temp.path().join("private");
        std::fs::create_dir(&outside).unwrap();
        std::fs::create_dir(&private).unwrap();
        let note = outside.join("keep.txt");
        std::fs::write(&note, b"unchanged").unwrap();
        let link = temp.path().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "fixture junction creation failed");
        let mut config = Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "workspace".into(),
                path: link.clone(),
                read: true,
                write: true,
            });
        let preflight = confine_grants(&config, &[private]);
        let direct_open = Filesystem::new(&config.policy.filesystem);
        std::fs::remove_dir(&link).unwrap();
        assert!(preflight.is_err(), "junction must not pass preflight");
        assert!(
            direct_open.is_err(),
            "junction must not open as a confined root"
        );
        assert_eq!(std::fs::read(note).unwrap(), b"unchanged");
    }

    #[cfg(windows)]
    #[test]
    fn owner_configuration_rejects_untrusted_file_write_acl() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("owner-config");
        semwright_platform_services::private_data_directory(&directory).unwrap();
        let path = directory.join("daemon.toml");
        let bytes = b"[policy]\nprofile = \"observe\"\n";
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(owner_text(&path, 4096).unwrap().as_bytes(), bytes);
        assert!(load(Some(&path)).is_ok());
        let status = std::process::Command::new("icacls")
            .arg(&path)
            .args(["/grant", "*S-1-1-0:(W)"])
            .status()
            .unwrap();
        assert!(status.success(), "fixture ACL modification failed");
        let error = owner_text(&path, 4096)
            .expect_err("owner configuration must reject untrusted file write access");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert_eq!(
            load(Some(&path)).err().unwrap().code,
            ErrorCode::PermissionDenied
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[cfg(windows)]
    #[test]
    fn owner_configuration_rejects_hardlinked_file() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("owner-config");
        semwright_platform_services::private_data_directory(&directory).unwrap();
        let original = directory.join("original.toml");
        std::fs::write(&original, b"[policy]\nprofile = \"observe\"\n").unwrap();
        let linked = directory.join("daemon.toml");
        std::fs::hard_link(&original, &linked).unwrap();
        let error = owner_text(&linked, 4096).expect_err("hardlinked owner config must be refused");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
    }

    #[cfg(windows)]
    #[test]
    fn owner_configuration_accepts_empty_private_file() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("owner-config");
        semwright_platform_services::private_data_directory(&directory).unwrap();
        let path = directory.join("daemon.toml");
        std::fs::write(&path, b"").unwrap();
        assert_eq!(owner_text(&path, 4096).unwrap(), "");
        assert_eq!(owner_text(&path, 0).unwrap(), "");
        assert!(load(Some(&path)).is_ok());

        let manifest_path = directory.join("driver.json");
        let manifest = serde_json::to_vec(&serde_json::json!({
            "manifest_version": 1, "protocol": 1, "id": "fixture", "version": "1",
            "publisher": "tests", "executable": directory.join("driver.exe"),
            "sha256": "a".repeat(64), "application": {"desktop_id": "org.example.Fixture"},
            "transport": "stdio_v1"
        }))
        .unwrap();
        std::fs::write(&manifest_path, &manifest).unwrap();
        let retained = retained_driver_manifest(&manifest_path).unwrap();
        let (_, original) = retained.into_parts();
        assert_eq!(original.as_ref(), manifest.as_slice());
    }

    #[cfg(windows)]
    #[test]
    fn owner_configuration_rejects_junction_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let directory = outside.join("owner-config");
        semwright_platform_services::private_data_directory(&directory).unwrap();
        std::fs::write(
            directory.join("daemon.toml"),
            b"[policy]\nprofile = \"observe\"\n",
        )
        .unwrap();
        let link = temp.path().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "fixture junction creation failed");
        let result = owner_text(&link.join("owner-config").join("daemon.toml"), 4096);
        std::fs::remove_dir(&link).unwrap();
        let error = result.expect_err("junction ancestors must be rejected");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
    }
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
