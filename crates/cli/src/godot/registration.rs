//! Everything `semwright godot` keeps outside the projects: the record of connections, the
//! pairing secrets, the private copies of the driver and of Godot, and the driver's entry in the
//! broker configuration.
use super::{
    detect::{GodotVersion, Series},
    project::{Undo, sha256},
};
use crate::{
    blender::{
        self, HostOs, UserEnv, config_header, create_config_parent, looks_absolute, plain_path,
        read_small, reject_link, replace_private_file, validate_policy,
    },
    connect,
};
use semwright_driver_sdk::{DriverMount, DriverSecretMount, Manifest, WindowsLpacCapability};
use semwright_policy::FilesystemGrant;
use semwright_protocol::broker_control;
use semwright_types::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub const DRIVER_ID: &str = "godot";
/// Policy entry that lets agents use the driver.
const DRIVER_AUTHORITY: &str = "driver:godot";
/// Broker grants this command owns: the folder where the driver looks for its configuration, and
/// everything that starts with the prefix.
const CONFIG_GRANT: &str = "godot-config";
const GRANT_PREFIX: &str = "godot-connect-";
/// Limit of the driver.
const MAX_PROJECTS: usize = 8;
const MAX_CONFIG: u64 = 1_048_576;
const MAX_RECORD: u64 = 1_048_576;
const PORTS: std::ops::Range<u16> = 29_877..29_977;
const CONFIG_MARKER: &str = "# Godot projects (semwright godot connect): the entries named godot-config and godot-connect-* belong to that command; `semwright godot disconnect` removes them.";
const MANIFEST_TEMPLATE: &str = include_str!("../../../driver-godot/driver.manifest.example.json");

/// A private copy of Godot that runs the driver's checks, tests and exports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub path: PathBuf,
    pub sha256: String,
    pub series: String,
    /// Where it was copied from.
    pub source: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub path: PathBuf,
    pub id: String,
    pub name: String,
    pub godot: PathBuf,
    pub godot_version: String,
    pub series: String,
    /// Generic file commands may use the project folder too.
    #[serde(default)]
    pub file_access: bool,
    /// The owner wants checks, tests and exports for this project.
    pub checks: bool,
    pub undo: Undo,
}

impl Connection {
    /// Short name of the project in grants and file names.
    fn slug(&self) -> &str {
        &self.id[..12]
    }
    fn mount(&self) -> String {
        format!("{GRANT_PREFIX}project-{}", self.slug())
    }
    fn secret_name(&self) -> String {
        format!("{GRANT_PREFIX}secret-{}", self.slug())
    }
    /// The project folder is still where it was connected.
    pub fn present(&self) -> bool {
        self.path.join("project.godot").is_file()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub version: u32,
    pub port: u16,
    /// `policy.allow` did not name the driver before the first connection.
    pub added_authority: bool,
    /// When something the broker reads at its start last changed.
    pub changed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<Tool>,
    pub projects: Vec<Connection>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            version: 1,
            port: 0,
            added_authority: false,
            changed_ms: 0,
            driver: None,
            tool: None,
            projects: vec![],
        }
    }
}

impl Record {
    pub fn find(&self, id: &str) -> Option<&Connection> {
        self.projects.iter().find(|project| project.id == id)
    }

    /// The connection of a project that was moved from a folder that is gone.
    pub fn moved_from(&self, name: &str) -> Option<&Connection> {
        let mut gone = self
            .projects
            .iter()
            .filter(|project| !project.present() && project.name == name);
        gone.next().filter(|_| gone.next().is_none())
    }

    /// Projects the driver can serve now. One missing folder must not take the others down.
    fn active(&self) -> impl Iterator<Item = &Connection> {
        self.projects.iter().filter(|project| project.present())
    }

    /// The copy of Godot that runs checks. One engine serves every project, so it is only used
    /// when all of them are of its series.
    pub fn checks(&self) -> Option<&Tool> {
        let tool = self.tool.as_ref()?;
        self.active()
            .all(|project| project.checks && project.series == tool.series)
            .then_some(tool)
    }
}

/// Private folder of this command. Keep in step with `owner_files` in the add-on's `pairing.gd`.
/// It is never inside a project, and apart from the broker's own state and the program files, so
/// neither an upgrade nor an uninstall of Semwright sees unknown files.
pub fn private_folder(
    os: HostOs,
    env: &UserEnv,
    xdg_data_home: Option<PathBuf>,
) -> Result<PathBuf> {
    let absolute = |path: Option<PathBuf>, name: &str| {
        path.filter(|path| looks_absolute(os, path))
            .ok_or_else(|| Error::unavailable(format!("{name} must be set to an absolute path")))
    };
    Ok(match os {
        HostOs::Windows => absolute(env.local_appdata.clone(), "LOCALAPPDATA")?
            .join("Semwright")
            .join("godot"),
        HostOs::MacOs => {
            absolute(env.home.clone(), "HOME")?.join("Library/Application Support/Semwright/godot")
        }
        HostOs::Linux => match xdg_data_home.filter(|path| looks_absolute(os, path)) {
            Some(data) => data.join("semwright-godot"),
            None => absolute(env.home.clone(), "HOME")?.join(".local/share/semwright-godot"),
        },
    })
}

/// 256 random bits as hex.
fn new_secret() -> String {
    let random = [
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    ];
    sha256(
        &random
            .iter()
            .flat_map(|id| id.into_bytes())
            .collect::<Vec<_>>(),
    )
}

fn port_is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn free_port() -> Result<u16> {
    // Start anywhere, so that two people on one computer rarely want the same one.
    let start = usize::from(uuid::Uuid::new_v4().as_bytes()[0]) % PORTS.len();
    PORTS
        .skip(start)
        .chain(PORTS.take(start))
        .find(|port| port_is_free(*port))
        .ok_or_else(|| Error::unavailable("No free local port for the Godot editor connection"))
}

/// Write a file in a private folder only when its content changes. Returns whether it did.
///
/// It keeps the access of its folder. That is how the driver may read its configuration on
/// Windows: the sandbox gives it the folder, and a file with an access list of its own would not
/// follow.
fn write_in_folder(path: &Path, content: &str) -> Result<bool> {
    if read_small(path, MAX_RECORD)?.as_deref() == Some(content) {
        return Ok(false);
    }
    replace_private_file(path, content)?;
    Ok(true)
}

/// The same, for a file that must stay the owner's alone wherever it is.
fn write_private(path: &Path, content: &str) -> Result<bool> {
    let changed = write_in_folder(path, content)?;
    #[cfg(target_os = "windows")]
    if changed {
        semwright_platform_services::protect_owner_only_file(path)?;
    }
    Ok(changed)
}

fn pretty(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}

/// Remove a folder. Windows keeps the files of a program for a moment after it ends.
async fn remove_when_released(folder: &Path) {
    let attempts = if cfg!(target_os = "windows") { 30 } else { 1 };
    for _ in 0..attempts {
        let _ = std::fs::remove_dir_all(folder);
        if !folder.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn open() -> Result<Self> {
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        let root = private_folder(HostOs::current(), &UserEnv::from_env(), data)?;
        // Grants need the canonical spelling. The folder may not exist yet.
        let root = match (root.parent(), root.file_name()) {
            (Some(parent), Some(name)) => std::fs::canonicalize(parent)
                .map(|parent| plain_path(&parent).join(name))
                .unwrap_or_else(|_| root.clone()),
            _ => root,
        };
        Ok(Self { root })
    }

    pub fn folder(&self) -> &Path {
        &self.root
    }
    pub fn manifest(&self) -> PathBuf {
        self.root.join("manifest.json")
    }
    pub fn backups(&self) -> PathBuf {
        self.root.join("backups")
    }
    fn programs(&self) -> PathBuf {
        self.root.join("programs")
    }
    fn driver_config(&self) -> PathBuf {
        self.root.join("driver")
    }
    fn output(&self) -> PathBuf {
        self.root.join("output")
    }
    fn secrets(&self) -> PathBuf {
        self.root.join("secrets")
    }
    fn secret(&self, connection: &Connection) -> PathBuf {
        self.secrets().join(connection.slug())
    }

    /// Create the folders. They hold secrets and programs the broker runs, so they are the
    /// owner's only.
    pub fn prepare(&self) -> Result<()> {
        if let Some(parent) = self.root.parent() {
            // On Windows and macOS the parent is Semwright's own folder, which the broker
            // requires to be private; elsewhere it is the ordinary data folder.
            if !parent.exists() && !cfg!(target_os = "linux") {
                create_config_parent(&self.root)?;
            }
            std::fs::create_dir_all(parent)?;
        }
        semwright_platform_services::private_data_directory(&self.root)?;
        for name in [
            "backups", "programs", "driver", "output", "secrets", "editor",
        ] {
            semwright_platform_services::private_data_directory(&self.root.join(name))?;
        }
        Ok(())
    }

    /// Held for the whole change, so two commands never write the record at once. `seen` is the
    /// record this command decided from.
    pub fn lock(&self, seen: &Record) -> Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        if file.try_lock().is_err() || self.load()? != *seen {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Another `semwright godot` command is running. Try again when it finishes",
            ));
        }
        Ok(file)
    }

    pub fn load(&self) -> Result<Record> {
        let Some(text) = read_small(&self.root.join("connections.json"), MAX_RECORD)? else {
            return Ok(Record::default());
        };
        let record: Record = serde_json::from_str(&text).map_err(|_| {
            Error::invalid(format!(
                "{} is damaged or was written by a newer Semwright",
                self.root.join("connections.json").display()
            ))
        })?;
        if record.version != 1 || record.projects.iter().any(|project| project.id.len() != 64) {
            return Err(Error::invalid(
                "The record of Godot connections has an unsupported version",
            ));
        }
        Ok(record)
    }

    pub fn save(&self, record: &Record) -> Result<()> {
        write_private(&self.root.join("connections.json"), &pretty(record)?).map(|_| ())
    }

    /// Keep a private copy of a program, named by its content. The broker refuses a program that
    /// changed since it was reviewed, so an update of Godot or Semwright must not change this one.
    pub fn keep_program(&self, source: &Path, name: &str) -> Result<(PathBuf, String)> {
        let bytes = std::fs::read(source)?;
        let digest = sha256(&bytes);
        let suffix = std::env::consts::EXE_SUFFIX;
        let path = self
            .programs()
            .join(format!("{name}-{}{suffix}", &digest[..16]));
        let kept = reject_link(&path)?.is_some_and(|metadata| metadata.is_file())
            && std::fs::read(&path).is_ok_and(|kept| sha256(&kept) == digest);
        if !kept {
            let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
            let result = (|| -> Result<()> {
                std::fs::write(&temporary, &bytes)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&temporary, PermissionsExt::from_mode(0o700))?;
                }
                std::fs::rename(&temporary, &path)?;
                Ok(())
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(&temporary);
            }
            result?;
        }
        Ok((path, digest))
    }

    /// Give a connection its secret and port. A project keeps its secret when it reconnects, and
    /// the port changes only when another program took it. `serving` is whether the driver is
    /// using the port now.
    pub fn pair(&self, record: &mut Record, connection: &Connection, serving: bool) -> Result<()> {
        if record.port == 0 || (!serving && !port_is_free(record.port)) {
            record.port = free_port()?;
        }
        let path = self.secret(connection);
        if read_small(&path, 128)?.is_none_or(|secret| secret.trim().len() != 64) {
            write_private(&path, &new_secret())?;
        }
        Ok(())
    }

    /// The file the editor reads to find its secret.
    fn write_pairing(&self, record: &Record) -> Result<()> {
        let mut projects = Vec::new();
        for project in &record.projects {
            let Some(secret) = read_small(&self.secret(project), 128)? else {
                continue;
            };
            projects.push(json!({
                "path": project.path,
                "project": project.id,
                "secret": secret.trim(),
                "port": record.port,
            }));
        }
        write_private(
            &self.root.join("editor").join("pairing.json"),
            &pretty(&json!({"version": 1, "projects": projects}))?,
        )
        .map(|_| ())
    }

    fn driver_document(&self, record: &Record, port: u16) -> Value {
        let projects: Vec<Value> = record
            .active()
            .map(|project| {
                json!({
                    "project": project.id,
                    "mount": project.mount(),
                    "secret_name": project.secret_name(),
                })
            })
            .collect();
        let mut document = json!({"port": port, "projects": projects});
        if record.checks().is_some() {
            document["runner"] = json!({"output_mount": format!("{GRANT_PREFIX}output")});
        }
        document
    }

    fn driver_manifest(&self, record: &Record, port: u16) -> Result<Manifest> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST_TEMPLATE)?;
        let driver = record
            .driver
            .as_ref()
            .ok_or_else(|| Error::unavailable("The Godot driver is not installed"))?;
        manifest.version = env!("CARGO_PKG_VERSION").into();
        manifest.executable = driver.clone();
        manifest.sha256 = sha256(&std::fs::read(driver)?);
        manifest.application.supported_versions = record
            .active()
            .map(|project| project.godot_version.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        manifest.loopback_port = Some(port);
        let mount = |root: String, read_only| DriverMount {
            root,
            read_only,
            execute: false,
        };
        let projects: Vec<String> = record.active().map(Connection::mount).collect();
        let output = format!("{GRANT_PREFIX}output");
        manifest.mounts = vec![mount(CONFIG_GRANT.into(), true)];
        manifest
            .mounts
            .extend(projects.iter().map(|root| mount(root.clone(), false)));
        manifest.secrets = record
            .active()
            .map(|project| DriverSecretMount {
                root: project.secret_name(),
                name: project.secret_name(),
            })
            .collect();
        match (record.checks(), manifest.tools.first_mut()) {
            (Some(tool), Some(slot)) => {
                manifest.mounts.push(mount(output.clone(), false));
                slot.root = format!("{GRANT_PREFIX}runtime");
                slot.sha256 = tool.sha256.clone();
                slot.mounts = projects;
                slot.mounts.push(output);
                if cfg!(target_os = "windows") {
                    // Godot does not start in the Windows sandbox without it.
                    slot.windows_lpac = vec![WindowsLpacCapability::RegistryRead];
                }
            }
            _ => {
                manifest.tools.clear();
                manifest.interfaces.host_tools = false;
            }
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// Broker grants of the driver, with the folders of its configuration and of its secrets.
    fn grants(&self, record: &Record, config: &Path, secrets: &Path) -> Vec<FilesystemGrant> {
        let grant = |name: String, path: &Path, write| FilesystemGrant {
            name,
            path: path.to_path_buf(),
            read: true,
            write,
        };
        let mut grants = vec![grant(CONFIG_GRANT.into(), config, false)];
        if let Some(tool) = record.checks() {
            grants.push(grant(format!("{GRANT_PREFIX}output"), &self.output(), true));
            grants.push(grant(format!("{GRANT_PREFIX}runtime"), &tool.path, false));
        }
        for project in record.active() {
            grants.push(grant(project.mount(), &project.path, true));
            let secret = secrets.join(project.slug());
            grants.push(grant(project.secret_name(), &secret, false));
        }
        grants
    }

    /// Start the driver once in its real sandbox, on another port and with its configuration and
    /// secrets of its own in a temporary folder, before anything the broker reads changes. The
    /// real secrets stay out of it: on Windows a running driver holds them, and a second one is
    /// refused.
    pub async fn rehearse(&self, record: &Record, helper: &Path) -> Result<()> {
        let folder = self.root.join(format!("rehearsal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        semwright_platform_services::private_data_directory(&folder)?;
        let result = async {
            let secrets = folder.join("secrets");
            semwright_platform_services::private_data_directory(&secrets)?;
            for project in record.active() {
                write_private(&secrets.join(project.slug()), &new_secret())?;
            }
            let config = folder.join("driver");
            semwright_platform_services::private_data_directory(&config)?;
            let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
                .local_addr()?
                .port();
            write_in_folder(
                &config.join("config.json"),
                &pretty(&self.driver_document(record, port))?,
            )?;
            let state = folder.join("state");
            semwright_platform_services::private_data_directory(&state)?;
            semwright_driver_host::conformance(
                self.driver_manifest(record, port)?,
                &state,
                helper,
                &self.grants(record, &config, &secrets),
                false,
            )
            .await
        }
        .await;
        remove_when_released(&folder).await;
        result.map(|_| ())
    }

    /// Write everything the editor and the broker read, and save the record.
    pub fn publish(&self, record: &mut Record, config: &mut BrokerConfig) -> Result<()> {
        self.write_pairing(record)?;
        let mut changed = record.active().next().is_some() && self.write_driver(record)?;
        if let Some(text) = config.merged(self, record)? {
            config.write(text)?;
            changed = true;
        }
        if changed {
            record.changed_ms = broker_control::now_ms();
        }
        self.save(record)
    }

    /// Write the driver's configuration and manifest. Returns whether they changed.
    fn write_driver(&self, record: &Record) -> Result<bool> {
        let config = write_in_folder(
            &self.driver_config().join("config.json"),
            &pretty(&self.driver_document(record, record.port))?,
        )?;
        let manifest = write_private(
            &self.manifest(),
            &pretty(&self.driver_manifest(record, record.port)?)?,
        )?;
        Ok(config || manifest)
    }

    /// Drop secrets and programs that no connection uses.
    pub fn tidy(&self, record: &Record) -> Result<()> {
        let secrets: BTreeSet<PathBuf> = record.projects.iter().map(|p| self.secret(p)).collect();
        let programs: BTreeSet<PathBuf> = record
            .driver
            .iter()
            .chain(record.tool.iter().map(|tool| &tool.path))
            .cloned()
            .collect();
        for (folder, used) in [
            (self.root.join("secrets"), secrets),
            (self.programs(), programs),
        ] {
            for path in blender::sorted_children(&folder) {
                if !used.contains(&path) {
                    // A program that is still running cannot be removed on Windows; the next
                    // command tries again.
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        Ok(())
    }

    /// Remove the programs that a broker still ran while the last project was disconnected, now
    /// that it stopped. Another command may have connected a project since; then they are its.
    pub async fn remove_released(&self) -> Result<()> {
        if !self.programs().exists() {
            return Ok(());
        }
        let Ok(_lock) = self.lock(&Record::default()) else {
            return Ok(());
        };
        remove_when_released(&self.programs()).await;
        self.remove()
    }

    /// Give the secrets back to the owner alone. On Windows a driver that was ended abruptly
    /// leaves its own access on them, and then none may read them. Only while no broker runs.
    pub fn protect_secrets(&self, record: &Record) -> Result<()> {
        for secret in record.projects.iter().map(|project| self.secret(project)) {
            if !secret.is_file() {
                continue;
            }
            #[cfg(target_os = "windows")]
            semwright_platform_services::protect_owner_only_file(&secret)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&secret, PermissionsExt::from_mode(0o600))?;
            }
        }
        Ok(())
    }

    /// Remove what is left after the last project is disconnected. Backups stay when an edited
    /// add-on or original was kept in them.
    pub fn remove(&self) -> Result<()> {
        for name in ["secrets", "programs", "driver", "editor"] {
            let _ = std::fs::remove_dir_all(self.root.join(name));
        }
        for name in ["manifest.json", "connections.json", "lock"] {
            let _ = std::fs::remove_file(self.root.join(name));
        }
        for name in ["output", "backups"] {
            let _ = std::fs::remove_dir(self.root.join(name));
        }
        let _ = std::fs::remove_dir(&self.root);
        Ok(())
    }
}

/// The real path of a folder, also of one that does not exist yet.
fn real_path(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|known| {
            let real = plain_path(&std::fs::canonicalize(known).ok()?);
            Some(match path.strip_prefix(known) {
                Ok(rest) if rest.as_os_str().is_empty() => real,
                Ok(rest) => real.join(rest),
                Err(_) => return None,
            })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

pub fn has_room(record: &Record, id: &str) -> Result<()> {
    if record.find(id).is_none() && record.projects.len() >= MAX_PROJECTS {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            format!(
                "{MAX_PROJECTS} projects are connected, the most Semwright serves at once. Run `semwright godot disconnect <project>` for one you no longer use"
            ),
        ));
    }
    Ok(())
}

pub fn series_text(version: &GodotVersion) -> String {
    let Series { major, minor } = version.series();
    format!("{major}.{minor}")
}

// ---------------------------------------------------------------------------------------
// Broker configuration

pub struct BrokerConfig {
    pub path: PathBuf,
    text: Option<String>,
}

fn array<'a>(table: &'a mut toml::Table, key: &str) -> Result<&'a mut Vec<toml::Value>> {
    table
        .entry(key)
        .or_insert_with(|| toml::Value::Array(vec![]))
        .as_array_mut()
        .ok_or_else(|| {
            Error::invalid(format!(
                "`{key}` in the broker configuration must be a list"
            ))
        })
}

impl BrokerConfig {
    pub fn read(config_dir: &Path) -> Result<Self> {
        let path = config_dir.join("daemon.toml");
        let text = read_small(&path, MAX_CONFIG)?;
        Ok(Self { path, text })
    }

    fn table(&self) -> Result<toml::Table> {
        match &self.text {
            Some(text) => text.parse().map_err(|_| {
                Error::invalid(format!(
                    "{} is not valid TOML; fix it before connecting a project",
                    self.path.display()
                ))
            }),
            None => Ok(toml::Table::new()),
        }
    }

    /// A Godot driver the owner configured by hand owns the same commands, so both cannot run.
    pub fn refuse_other_driver(&self, store: &Store) -> Result<()> {
        let mut table = self.table()?;
        let config = store.driver_config();
        let other = table
            .get("policy")
            .and_then(|policy| policy.get("filesystem"))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .find(|grant| grant.get("name").and_then(toml::Value::as_str) == Some(CONFIG_GRANT))
            .and_then(|grant| grant.get("path"))
            .and_then(toml::Value::as_str)
            .filter(|path| Path::new(path) != config);
        if let Some(path) = other {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "{} already grants {path} as {CONFIG_GRANT} for a Godot driver set up by hand. Remove that setup to let this command manage the connection",
                    self.path.display()
                ),
            ));
        }
        let ours = store.manifest();
        for driver in array(&mut table, "drivers")? {
            let Some(path) = driver.as_str().map(Path::new).filter(|path| *path != ours) else {
                continue;
            };
            let id = std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|manifest| manifest["id"].as_str().map(str::to_owned));
            if id.as_deref() == Some(DRIVER_ID) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    format!(
                        "The broker configuration already loads another Godot driver: {}. Remove it from `drivers` in {} to let this command manage the connection",
                        path.display(),
                        self.path.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn allows_driver(&self) -> Result<bool> {
        let table = self.table()?;
        let allow = table
            .get("policy")
            .and_then(|policy| policy.get("allow"))
            .and_then(toml::Value::as_array);
        Ok(allow.is_some_and(|allow| {
            allow
                .iter()
                .any(|item| item.as_str() == Some(DRIVER_AUTHORITY))
        }))
    }

    /// Refuse to connect `connection` while another grant would let generic file commands into a
    /// folder reserved for the driver. The broker does not start with that configuration.
    /// `connecting` is the project of `record` that is being connected, if any.
    pub fn refuse_opened_folders(
        &self,
        store: &Store,
        record: &Record,
        connecting: Option<&str>,
    ) -> Result<()> {
        let policy: semwright_policy::PolicyConfig = self
            .with_entries(store, record)?
            .remove("policy")
            .map(toml::Value::try_into)
            .transpose()
            .map_err(|_| {
                Error::invalid(format!(
                    "`policy` in {} is not valid; fix it before connecting a project",
                    self.path.display()
                ))
            })?
            .unwrap_or_default();
        let Some((open, reserved)) = policy.opened_driver_grant(|path| Ok(real_path(path)))? else {
            return Ok(());
        };
        let project = |grant: &FilesystemGrant| {
            record
                .projects
                .iter()
                .find(|project| project.mount() == grant.name)
        };
        let message = match (project(open), project(reserved)) {
            (Some(open), _) => format!(
                "{} and {} overlap, and only the first has --allow-file-access, so generic file commands would reach both. Connect both with --allow-file-access, or both without it",
                open.path.display(),
                reserved.path.display()
            ),
            (None, kept) => {
                let accept = match kept {
                    Some(kept) if connecting == Some(kept.id.as_str()) => {
                        ", or run again with --allow-file-access to accept that".to_owned()
                    }
                    Some(kept) => format!(
                        ", or run `semwright godot connect \"{}\" --allow-file-access` to accept that",
                        kept.path.display()
                    ),
                    None => String::new(),
                };
                format!(
                    "The grant \"{}\" ({}) in {} lets generic file commands reach {}, which is reserved for the Godot driver. Narrow or remove that grant{accept}",
                    open.name,
                    open.path.display(),
                    self.path.display(),
                    reserved.path.display()
                )
            }
        };
        Err(Error::new(ErrorCode::PolicyDenied, message))
    }

    /// The configuration with exactly the entries `record` needs, or `None` when it has them.
    pub fn merged(&self, store: &Store, record: &Record) -> Result<Option<String>> {
        let table = self.with_entries(store, record)?;
        if table == self.table()? {
            return Ok(None);
        }
        let body = toml::to_string(&table).map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Could not serialize the broker configuration",
            )
        })?;
        let mut text = config_header(self.text.as_deref(), CONFIG_MARKER) + "\n" + &body;
        if record.active().next().is_none() {
            text = text.replace(&format!("{CONFIG_MARKER}\n"), "");
        }
        validate_policy(&text)?;
        Ok(Some(text))
    }

    fn with_entries(&self, store: &Store, record: &Record) -> Result<toml::Table> {
        let mut table = self.table()?;
        let ours = store.manifest();
        let ours = ours
            .to_str()
            .ok_or_else(|| Error::invalid("The Semwright data folder must be valid Unicode"))?;
        let wanted = record.active().next().is_some();
        let drivers = array(&mut table, "drivers")?;
        let loaded = drivers.iter().any(|driver| driver.as_str() == Some(ours));
        if wanted && !loaded {
            drivers.push(ours.into());
        } else if !wanted {
            drivers.retain(|driver| driver.as_str() != Some(ours));
        }
        if drivers.is_empty() {
            table.remove("drivers");
        }
        let policy = table
            .entry("policy")
            .or_insert_with(|| toml::Table::new().into())
            .as_table_mut()
            .ok_or_else(|| {
                Error::invalid("`policy` in the broker configuration must be a table")
            })?;
        let is_ours = |name: Option<&toml::Value>| {
            name.and_then(toml::Value::as_str)
                .is_some_and(|name| name == CONFIG_GRANT || name.starts_with(GRANT_PREFIX))
        };
        let allow = array(policy, "allow")?;
        let allowed = allow
            .iter()
            .any(|item| item.as_str() == Some(DRIVER_AUTHORITY));
        if wanted && !allowed {
            allow.push(DRIVER_AUTHORITY.into());
        } else if !wanted && record.added_authority {
            allow.retain(|item| item.as_str() != Some(DRIVER_AUTHORITY));
        }
        let grants = if wanted {
            store.grants(record, &store.driver_config(), &store.secrets())
        } else {
            vec![]
        };
        let filesystem = array(policy, "filesystem")?;
        filesystem.retain(|grant| !is_ours(grant.get("name")));
        for grant in &grants {
            filesystem.push(toml::Value::try_from(grant).map_err(|_| {
                Error::invalid("The project path cannot be written to the broker configuration")
            })?);
        }
        let shared: BTreeSet<String> = record
            .active()
            .filter(|project| project.file_access)
            .map(Connection::mount)
            .collect();
        let reserved = array(policy, "driver_only")?;
        reserved.retain(|name| !is_ours(Some(name)));
        reserved.extend(
            grants
                .iter()
                .filter(|grant| !shared.contains(&grant.name))
                .map(|grant| toml::Value::from(grant.name.clone())),
        );
        // An empty list means the same as none.
        for key in ["allow", "filesystem", "driver_only"] {
            if array(policy, key)?.is_empty() {
                policy.remove(key);
            }
        }
        Ok(table)
    }

    /// Make sure the folder of the configuration exists and only the owner can use it.
    pub fn prepare(&self) -> Result<()> {
        let folder = self
            .path
            .parent()
            .ok_or_else(|| Error::invalid("The broker configuration has no folder"))?;
        create_config_parent(folder)?;
        semwright_platform_services::private_directory(folder).map_err(|error| {
            Error::new(
                error.code,
                format!("{}: {}", folder.display(), error.message),
            )
        })
    }

    /// Replace the file, keeping a backup of the previous one beside it.
    pub fn write(&mut self, text: String) -> Result<Option<PathBuf>> {
        self.prepare()?;
        let backup = connect::write(&self.path, &text, self.text.as_deref())?;
        self.text = Some(text);
        Ok(backup)
    }

    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// Put back a text returned by [`Self::text`] before a change that did not work.
    pub fn restore(&mut self, text: Option<String>) -> Result<()> {
        match text {
            Some(text) => self.write(text).map(|_| ()),
            None => {
                std::fs::remove_file(&self.path)?;
                self.text = None;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Setup {
        _temp: tempfile::TempDir,
        base: PathBuf,
        store: Store,
        record: Record,
    }

    fn setup() -> Setup {
        let temp = tempfile::tempdir().unwrap();
        let base = plain_path(&temp.path().canonicalize().unwrap());
        let store = Store {
            root: base.join("private"),
        };
        store.prepare().unwrap();
        let driver = base.join("driver-program");
        std::fs::write(&driver, "driver").unwrap();
        let mut record = Record {
            added_authority: true,
            driver: Some(store.keep_program(&driver, "driver").unwrap().0),
            ..Record::default()
        };
        for name in ["one", "two"] {
            let connection = project(&base, name, "4.7");
            store.pair(&mut record, &connection, false).unwrap();
            record.projects.push(connection);
        }
        Setup {
            _temp: temp,
            base,
            store,
            record,
        }
    }

    fn project(base: &Path, name: &str, series: &str) -> Connection {
        let path = base.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("project.godot"), "config_version=5\n").unwrap();
        Connection {
            id: super::super::project::project_id(&path),
            path,
            name: name.into(),
            godot: "/godot".into(),
            godot_version: format!("{series} .NET"),
            series: series.into(),
            file_access: false,
            checks: true,
            undo: Undo::default(),
        }
    }

    fn with_tool(setup: &mut Setup) {
        let program = setup.base.join("godot-program");
        std::fs::write(&program, "godot").unwrap();
        let (path, sha256) = setup.store.keep_program(&program, "godot").unwrap();
        setup.record.tool = Some(Tool {
            path,
            sha256,
            series: "4.7".into(),
            source: program,
        });
    }

    fn config(setup: &Setup, text: Option<&str>) -> BrokerConfig {
        BrokerConfig {
            path: setup.base.join("config").join("daemon.toml"),
            text: text.map(str::to_owned),
        }
    }

    /// The parts of the broker configuration that matter here.
    fn policy(text: &str) -> (Vec<String>, semwright_policy::PolicyConfig) {
        #[derive(Deserialize)]
        struct Parsed {
            #[serde(default)]
            drivers: Vec<String>,
            #[serde(default)]
            policy: semwright_policy::PolicyConfig,
        }
        let parsed: Parsed = toml::from_str(text).unwrap();
        (parsed.drivers, parsed.policy)
    }

    #[test]
    fn the_private_folder_matches_the_addon() {
        let env = UserEnv {
            home: Some("/home/user".into()),
            local_appdata: Some(r"C:\Users\user\AppData\Local".into()),
            ..UserEnv::default()
        };
        let folder = |os, data: Option<&str>| {
            private_folder(os, &env, data.map(PathBuf::from))
                .unwrap()
                .display()
                .to_string()
                .replace('\\', "/")
        };
        assert_eq!(
            folder(HostOs::Linux, None),
            "/home/user/.local/share/semwright-godot"
        );
        assert_eq!(
            folder(HostOs::Linux, Some("/data")),
            "/data/semwright-godot"
        );
        assert_eq!(
            folder(HostOs::Linux, Some("relative")),
            "/home/user/.local/share/semwright-godot"
        );
        assert_eq!(
            folder(HostOs::Windows, None),
            "C:/Users/user/AppData/Local/Semwright/godot"
        );
        assert!(private_folder(HostOs::Linux, &UserEnv::default(), None).is_err());
        let pairing =
            include_str!("../../../../integrations/godot/addons/semwright/ops/pairing.gd");
        for expected in [
            "path_join(\"Semwright/godot\")",
            "path_join(\".local/share/semwright-godot\")",
            "path_join(\"semwright-godot\")",
            "path_join(\"editor/pairing.json\")",
        ] {
            assert!(pairing.contains(expected), "{expected}");
        }
    }

    #[test]
    fn the_broker_configuration_gains_and_loses_only_our_entries() {
        let setup = setup();
        // The policy only takes absolute folders, which on Windows start at a drive.
        let root = if cfg!(windows) { "C:/" } else { "/" };
        let original = "# Mine\n\ndrivers = [\"/drivers/figma.json\"]\nmax_sessions = 12\n\n[policy]\nprofile = \"workspace\"\nallow = [\"blender.observe\"]\n\n[[policy.filesystem]]\nname = \"docs\"\npath = \"/docs\"\nread = true\nwrite = false\n".replace("\"/", &format!("\"{root}"));
        let original = original.as_str();
        let mut config = config(&setup, Some(original));
        assert!(!config.allows_driver().unwrap());
        let connected = config.merged(&setup.store, &setup.record).unwrap().unwrap();
        assert!(connected.starts_with("# Mine\n"));
        let (drivers, granted) = policy(&connected);
        assert_eq!(drivers.len(), 2);
        assert!(granted.allow.contains(DRIVER_AUTHORITY));
        // The folder of the configuration, and a folder and a secret for each project.
        assert_eq!(granted.filesystem.len(), 1 + 1 + 2 * 2);
        assert!(!granted.driver_only.contains("docs"));
        assert_eq!(granted.driver_only.len(), 5);

        config.text = Some(connected.clone());
        assert!(config.allows_driver().unwrap());
        assert_eq!(config.merged(&setup.store, &setup.record).unwrap(), None);
        // Publishing the same thing twice does not ask for another restart.
        let mut again = setup.record.clone();
        config.text = None;
        setup.store.publish(&mut again, &mut config).unwrap();
        assert!(again.changed_ms > 0);
        let published = again.clone();
        setup.store.publish(&mut again, &mut config).unwrap();
        assert_eq!(again, published);
        config.text = Some(connected);
        let empty = Record {
            projects: vec![],
            ..setup.record.clone()
        };
        let disconnected = config.merged(&setup.store, &empty).unwrap().unwrap();
        let parse = |text: &str| text.parse::<toml::Table>().unwrap();
        assert_eq!(parse(&disconnected), parse(original));
        assert!(!disconnected.contains("godot"), "{disconnected}");
    }

    #[test]
    fn authority_the_owner_had_given_stays() {
        let mut setup = setup();
        setup.record.added_authority = false;
        setup.record.projects.clear();
        let config = config(&setup, Some("[policy]\nallow = [\"driver:godot\"]\n"));
        assert_eq!(config.merged(&setup.store, &setup.record).unwrap(), None);
    }

    #[test]
    fn a_project_that_cannot_be_given_back_still_loses_its_access() {
        use super::super::{Plan, give_back, project::*};
        let mut setup = setup();
        let mut config = config(&setup, None);
        let project = Project::open(&setup.record.projects[1].path).unwrap();
        let settings = project.root.join("project.godot");
        let before = std::fs::read(&settings).unwrap();
        let backups = setup.store.backups();
        let change = plan(&project, None, &backups, false).unwrap();
        back_up(&project, &change).unwrap();
        apply(&project, &change, &backups).unwrap();
        setup.record.projects[1].undo = change.undo.clone();
        let connection = setup.record.projects[1].clone();
        let plan = Plan {
            editor: None,
            project,
            connection: connection.clone(),
            change,
        };
        setup.store.publish(&mut setup.record, &mut config).unwrap();
        assert!(config.text().unwrap().contains(&connection.mount()));

        let changed = std::fs::read(&settings).unwrap();
        std::fs::write(&settings, "not a project\n").unwrap();
        give_back(&setup.store, &mut setup.record, &mut config, &plan).unwrap_err();
        let text = config.text().unwrap().to_owned();
        assert!(!text.contains(connection.slug()), "{text}");
        assert!(text.contains(&setup.record.projects[0].mount()));
        // `disconnect` finds what it needs to finish.
        assert_eq!(setup.store.load().unwrap(), setup.record);
        assert_eq!(setup.record.projects[1], connection);

        std::fs::write(&settings, changed).unwrap();
        give_back(&setup.store, &mut setup.record, &mut config, &plan).unwrap();
        assert_eq!(std::fs::read(&settings).unwrap(), before);
        assert_eq!(setup.store.load().unwrap().projects.len(), 1);
    }

    #[test]
    fn a_grant_that_opens_a_project_is_named_before_connecting() {
        let mut setup = setup();
        let games = setup.base.join("games");
        std::fs::create_dir(&games).unwrap();
        let game = project(&games, "game", "4.7");
        std::fs::create_dir(game.path.join("levels")).unwrap();
        setup.record.projects.push(game.clone());
        let check = |setup: &Setup, granted: Option<&Path>, connecting: Option<&Connection>| {
            let text = granted.map(|path| {
                let grant = FilesystemGrant {
                    name: "work".into(),
                    path: path.to_path_buf(),
                    read: true,
                    write: true,
                };
                let policy = semwright_policy::PolicyConfig {
                    filesystem: vec![grant],
                    ..Default::default()
                };
                let mut table = toml::Table::new();
                table.insert("policy".into(), toml::Value::try_from(policy).unwrap());
                table.to_string()
            });
            config(setup, text.as_deref())
                .refuse_opened_folders(
                    &setup.store,
                    &setup.record,
                    connecting.map(|connection| connection.id.as_str()),
                )
                .err()
                .map(|error| error.message)
        };
        assert_eq!(check(&setup, None, Some(&game)), None);
        assert_eq!(
            check(&setup, Some(&setup.base.join("other")), Some(&game)),
            None
        );
        for granted in [&games, &game.path, &game.path.join("levels")] {
            let message = check(&setup, Some(granted), Some(&game)).unwrap();
            assert!(message.contains("\"work\""), "{message}");
            assert!(message.contains("run again with --allow-file-access"));
            // The same with a project that was connected before.
            for connecting in [None, Some(&setup.record.projects[0])] {
                let message = check(&setup, Some(granted), connecting).unwrap();
                assert!(message.contains("game\" --allow-file-access"), "{message}");
            }
        }
        // Nothing accepts a grant on the folder with the secrets.
        let private = setup.store.root.clone();
        let message = check(&setup, Some(&private), Some(&game)).unwrap();
        assert!(!message.contains("--allow-file-access"), "{message}");

        setup.record.projects[2].file_access = true;
        assert_eq!(check(&setup, Some(&games), Some(&game)), None);
        // A project inside another one, and only the outer one has file access.
        let inner = project(&game.path, "inner", "4.7");
        setup.record.projects.push(inner.clone());
        let message = check(&setup, None, Some(&inner)).unwrap();
        assert!(message.contains("or both without it"), "{message}");
        setup.record.projects[3].file_access = true;
        assert_eq!(check(&setup, None, Some(&inner)), None);
    }

    #[test]
    fn file_access_is_given_per_project() {
        let mut setup = setup();
        setup.record.projects[1].file_access = true;
        let text = config(&setup, None)
            .merged(&setup.store, &setup.record)
            .unwrap()
            .unwrap();
        let (_, granted) = policy(&text);
        assert!(
            granted
                .driver_only
                .contains(&setup.record.projects[0].mount())
        );
        assert!(
            !granted
                .driver_only
                .contains(&setup.record.projects[1].mount())
        );
        assert!(
            granted
                .driver_only
                .contains(&setup.record.projects[1].secret_name())
        );
    }

    #[test]
    fn a_driver_set_up_by_hand_is_respected() {
        let setup = setup();
        let manifest = setup.base.join("theirs.json");
        std::fs::write(&manifest, r#"{"id":"godot"}"#).unwrap();
        let by_driver = format!("drivers = [{:?}]\n", manifest.display().to_string());
        let by_grant = "[[policy.filesystem]]\nname = \"godot-config\"\npath = \"/theirs\"\n";
        for text in [by_driver.as_str(), by_grant] {
            let error = config(&setup, Some(text))
                .refuse_other_driver(&setup.store)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
        }
        let ours = config(&setup, None)
            .merged(&setup.store, &setup.record)
            .unwrap();
        config(&setup, ours.as_deref())
            .refuse_other_driver(&setup.store)
            .unwrap();
    }

    #[test]
    fn one_engine_runs_checks_only_when_every_project_uses_its_series() {
        let mut setup = setup();
        assert!(setup.record.checks().is_none());
        with_tool(&mut setup);
        assert!(setup.record.checks().is_some());
        let manifest = setup.store.driver_manifest(&setup.record, 4000).unwrap();
        assert_eq!(manifest.tools.len(), 1);
        assert_eq!(manifest.tools[0].mounts.len(), 3);
        assert_eq!(
            manifest.tools[0].windows_lpac.is_empty(),
            !cfg!(target_os = "windows")
        );
        assert_eq!(manifest.mounts.len(), 4);
        assert_eq!(manifest.loopback_port, Some(4000));

        setup
            .record
            .projects
            .push(project(&setup.base, "old", "4.5"));
        assert!(setup.record.checks().is_none());
        let manifest = setup.store.driver_manifest(&setup.record, 4000).unwrap();
        assert!(manifest.tools.is_empty() && !manifest.interfaces.host_tools);
        assert_eq!(
            setup.store.driver_document(&setup.record, 4000)["runner"],
            Value::Null
        );
        // A project whose folder is gone does not count.
        std::fs::remove_dir_all(setup.base.join("old")).unwrap();
        assert!(setup.record.checks().is_some());
    }

    #[test]
    fn a_missing_project_leaves_the_others_connected() {
        let setup = setup();
        std::fs::remove_dir_all(setup.base.join("one")).unwrap();
        let document = setup.store.driver_document(&setup.record, 4000);
        assert_eq!(document["projects"].as_array().unwrap().len(), 1);
        let text = config(&setup, None)
            .merged(&setup.store, &setup.record)
            .unwrap()
            .unwrap();
        assert_eq!(policy(&text).1.filesystem.len(), 3);
    }

    #[test]
    fn a_project_keeps_its_secret_and_only_its_secret() {
        let mut setup = setup();
        let secrets = |setup: &Setup| {
            setup.store.write_pairing(&setup.record).unwrap();
            let text =
                std::fs::read_to_string(setup.store.root.join("editor/pairing.json")).unwrap();
            let document: Value = serde_json::from_str(&text).unwrap();
            document["projects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|project| project["secret"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let first = secrets(&setup);
        assert_eq!(first.len(), 2);
        assert!(first[0] != first[1] && first.iter().all(|secret| secret.len() == 64));
        let again = setup.record.projects[0].clone();
        let port = setup.record.port;
        let taken = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        setup.store.pair(&mut setup.record, &again, true).unwrap();
        assert_eq!((secrets(&setup), setup.record.port), (first.clone(), port));
        setup.store.pair(&mut setup.record, &again, false).unwrap();
        assert_ne!(setup.record.port, port);
        assert_eq!(secrets(&setup), first);
        drop(taken);

        setup.record.projects.remove(0);
        setup.store.tidy(&setup.record).unwrap();
        assert_eq!(secrets(&setup), first[1..]);
        assert!(!setup.store.secret(&again).exists());
        assert!(setup.record.driver.as_ref().unwrap().is_file());
    }

    #[test]
    fn the_record_survives_and_a_second_command_waits_its_turn() {
        let setup = setup();
        setup.store.save(&setup.record).unwrap();
        assert_eq!(setup.store.load().unwrap(), setup.record);
        assert!(setup.store.lock(&Record::default()).is_err());
        let held = setup.store.lock(&setup.record).unwrap();
        assert!(setup.store.lock(&setup.record).is_err());
        drop(held);
        setup.store.lock(&setup.record).unwrap();
        std::fs::write(setup.store.root.join("connections.json"), "{}").unwrap();
        assert!(setup.store.load().is_err());
    }

    #[test]
    fn a_moved_project_is_found_by_its_name() {
        let setup = setup();
        assert!(setup.record.moved_from("one").is_none());
        std::fs::rename(setup.base.join("one"), setup.base.join("new")).unwrap();
        assert_eq!(
            setup.record.moved_from("one"),
            Some(&setup.record.projects[0])
        );
        assert!(setup.record.moved_from("two").is_none());
    }

    #[test]
    fn there_is_room_for_eight_projects() {
        let mut setup = setup();
        for name in ["c", "d", "e", "f", "g", "h"] {
            has_room(&setup.record, "new").unwrap();
            setup
                .record
                .projects
                .push(project(&setup.base, name, "4.7"));
        }
        assert!(has_room(&setup.record, "new").is_err());
        let known = setup.record.projects[0].id.clone();
        has_room(&setup.record, &known).unwrap();
    }

    /// The sandbox opens the folder to the driver, and only files that follow it are readable.
    #[cfg(target_os = "windows")]
    #[test]
    fn the_driver_configuration_follows_the_access_of_its_folder() {
        let icacls = |path: &Path, arguments: &[&str]| {
            let output = std::process::Command::new("icacls")
                .arg(path)
                .args(arguments)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(output.status.success(), "{text}");
            text
        };
        let setup = setup();
        setup.store.write_driver(&setup.record).unwrap();
        let folder = setup.store.driver_config();
        let secret = setup.store.secret(&setup.record.projects[0]);
        // Everyone stands for the driver, whose identity exists only while it runs.
        for folder in [folder.as_path(), secret.parent().unwrap()] {
            icacls(folder, &["/grant", "*S-1-1-0:(OI)(CI)R"]);
        }
        let config = folder.join("config.json");
        let (folder, config, secret) = (
            icacls(&folder, &[]),
            icacls(&config, &[]),
            icacls(&secret, &[]),
        );
        assert!(config.contains("(I)(R)"), "{folder}{config}");
        assert!(!secret.contains("(I)"), "{secret}");
    }

    #[test]
    fn nothing_private_stays_after_the_last_project() {
        let mut setup = setup();
        with_tool(&mut setup);
        setup.store.save(&setup.record).unwrap();
        setup.store.write_pairing(&setup.record).unwrap();
        setup.store.write_driver(&setup.record).unwrap();
        setup.store.remove().unwrap();
        assert!(!setup.store.root.exists());
    }
}
