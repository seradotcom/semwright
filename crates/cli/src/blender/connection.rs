//! `semwright blender connect`: let agents work on the `.blend` files of a folder.
//!
//! The driver runs a Blender of its own, without a window, inside the driver sandbox. This keeps a
//! private copy of the owner's Blender release and of the two driver programs, writes the driver's
//! manifest and its entries in the broker configuration, and starts a real Blender before it says
//! that it worked. `disconnect` takes all of it out and leaves the owner's files as they are.
use super::{
    BlenderVersion, HostOs, Installation, Select, UserEnv, WORKSPACE_GRANT, create_config_parent,
    detect, looks_absolute, plain_path, read_small, real_path, reject_link, sorted_children,
    text_at,
};
use crate::{
    app_connection::{
        BrokerConfig, Context, Entries, FILE_ACCESS, asks_always, keep_program, pretty, program,
        refuse_location, remove_when_released, write_private,
    },
    escape_terminal_text, local_broker as broker, print_result,
};
use clap::Args;
use semwright_driver_sdk::{Manifest, WindowsLpacCapability};
use semwright_policy::FilesystemGrant;
use semwright_protocol::{self as ipc, broker_control};
use semwright_types::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

const DRIVER_ID: &str = "blender";
/// Policy entry that lets agents use the driver.
const DRIVER_AUTHORITY: &str = "driver:blender";
const DRIVER_PROGRAM: &str = "semwright-blender-driver";
const RUNNER_PROGRAM: &str = "semwright-blender-session-runner";
const MANIFEST_TEMPLATE: &str =
    include_str!("../../../driver-blender/driver.manifest.example.json");
const CONFIG_MARKER: &str = "# Blender folder (semwright blender connect): the driver:blender entries and the grants workspace, blender-runtime, scratch, font-config, blender-session-runner and blender-executable belong to that command; `semwright blender disconnect` removes them.";

/// Names of the grants the driver asks for. They are fixed in the driver.
const WORKSPACE: &str = "workspace";
const RUNTIME: &str = "blender-runtime";
const SCRATCH: &str = "scratch";
const FONTS: &str = "font-config";
const RUNNER: &str = "blender-session-runner";
const EXECUTABLE: &str = "blender-executable";
const GRANTS: [&str; 6] = [WORKSPACE, RUNTIME, SCRATCH, FONTS, RUNNER, EXECUTABLE];

const MAX_RECORD: u64 = 1_048_576;
/// Limit of the sandbox on Windows.
const MAX_RELEASE_ENTRIES: usize = 50_000;
/// The driver makes no new file while the disk has less than this.
const SPACE_LEFT: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Args, Debug)]
pub struct Connect {
    /// Folder with the .blend files that agents may work on. Created when missing.
    #[arg(default_value = ".")]
    folder: PathBuf,
    #[command(flatten)]
    select: Select,
    /// Also let generic file commands read and write the folder. Without this, agents use the
    /// Blender commands only.
    #[arg(long)]
    allow_file_access: bool,
    /// Allow what this command shows, and answer yes to its other questions, such as restarting a
    /// running broker.
    #[arg(long)]
    yes: bool,
    /// Use this Blender driver program instead of the one installed with Semwright.
    #[arg(
        long,
        env = "SEMWRIGHT_BLENDER_DRIVER",
        value_name = "FILE",
        hide = true
    )]
    driver: Option<PathBuf>,
    /// Use this session runner instead of the one installed with Semwright.
    #[arg(
        long,
        env = "SEMWRIGHT_BLENDER_RUNNER",
        value_name = "FILE",
        hide = true
    )]
    runner: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Connection {
    folder: PathBuf,
    /// Generic file commands may use the folder too.
    file_access: bool,
    /// The owner's Blender, and the version it had when it was copied.
    blender: PathBuf,
    blender_version: String,
    certified: bool,
    /// Private copy of that release.
    runtime: PathBuf,
    executable_sha256: String,
    driver: PathBuf,
    runner: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    /// `policy.allow` did not name the driver before the first connection.
    added_authority: bool,
    /// When something the broker reads at its start last changed.
    changed_ms: u64,
    connection: Option<Connection>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            version: 1,
            added_authority: false,
            changed_ms: 0,
            connection: None,
        }
    }
}

// ---------------------------------------------------------------------------------------
// The owner's Blender release

const EXECUTABLE_NAME: &str = if cfg!(target_os = "windows") {
    "blender.exe"
} else {
    "blender"
};

/// The folder of a Blender release that holds all it needs, which the sandbox can run: the archive
/// of blender.org and the builds of Steam and Snap. A Linux distribution spreads its own build over
/// the system's folders.
fn release_folder(executable: &Path) -> Option<PathBuf> {
    let snap = Path::new("/snap/blender/current").join(EXECUTABLE_NAME);
    let executable = if executable == Path::new("/snap/bin/blender") {
        &snap
    } else {
        executable
    };
    let executable = plain_path(&std::fs::canonicalize(executable).ok()?);
    if executable.file_name()? != EXECUTABLE_NAME {
        return None;
    }
    let folder = executable.parent()?;
    let mut series = sorted_children(folder).into_iter().filter(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| super::parse_series(name).is_ok())
    });
    let resources = series.next().filter(|_| series.next().is_none())?;
    let complete = ["scripts", "extensions", "datafiles", "python"]
        .iter()
        .all(|name| resources.join(name).is_dir())
        && (cfg!(target_os = "windows") || folder.join("lib").is_dir());
    complete.then(|| folder.to_path_buf())
}

struct Chosen {
    path: PathBuf,
    version: BlenderVersion,
    release: PathBuf,
}

fn choose(found: &[Installation]) -> Result<Chosen> {
    let mut chosen: Option<Chosen> = None;
    let mut left_out = None;
    for item in found.iter().filter(|item| item.supported()) {
        let Some(version) = item.version.clone() else {
            continue;
        };
        let Some(release) = release_folder(&item.path) else {
            left_out.get_or_insert(&item.path);
            continue;
        };
        let rank = |version: &BlenderVersion| (version.certified(), version.number());
        if chosen
            .as_ref()
            .is_none_or(|best| rank(&version) > rank(&best.version))
        {
            chosen = Some(Chosen {
                path: item.path.clone(),
                version,
                release,
            });
        }
    }
    chosen.ok_or_else(|| {
        let install = "Install Blender 5.3 from blender.org, or name the program of a complete release with --blender <file>";
        Error::new(
            ErrorCode::NotFound,
            match left_out {
                Some(path) => format!(
                    "{} cannot run in the driver sandbox, which needs all the files of a release together in one folder. Builds from Linux distributions and Flatpak are not made that way. {install}",
                    path.display()
                ),
                None => format!(
                    "No supported Blender ({} or newer) was found. {install}",
                    super::MIN_SUPPORTED
                ),
            },
        )
    })
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(hex::encode(hasher.finalize())),
            count => hasher.update(&buffer[..count]),
        }
    }
}

enum Entry {
    Folder,
    File(u64),
    /// A link inside the release, as Linux libraries use for their version names.
    #[cfg(unix)]
    Link(PathBuf),
}

/// A link that stays inside the release. A copy of anything else would not be a release.
fn link_entry(release: &Path, path: &Path) -> Result<Entry> {
    #[cfg(unix)]
    if let Ok(target) = std::fs::read_link(path)
        && target.is_relative()
        && std::fs::canonicalize(path)?.starts_with(std::fs::canonicalize(release)?)
    {
        return Ok(Entry::Link(target));
    }
    Err(Error::invalid(format!(
        "{} has a link that leaves its folder, or an entry that is neither a file nor a folder: {}",
        release.display(),
        path.display()
    )))
}

/// Everything in a release, folders before what they hold, by its path inside it.
fn release_entries(release: &Path) -> Result<Vec<(PathBuf, Entry)>> {
    let mut entries = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(folder) = pending.pop() {
        for item in std::fs::read_dir(release.join(&folder))? {
            let item = item?;
            let inside = folder.join(item.file_name());
            // The owner's own settings and add-ons of a portable installation.
            if inside == Path::new("portable") {
                continue;
            }
            let kind = item.file_type()?;
            let entry = if kind.is_dir() {
                pending.push(inside.clone());
                Entry::Folder
            } else if kind.is_file() {
                Entry::File(item.metadata()?.len())
            } else {
                link_entry(release, &item.path())?
            };
            entries.push((inside, entry));
            if entries.len() > MAX_RELEASE_ENTRIES {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    format!(
                        "{} has more files than a Blender release",
                        release.display()
                    ),
                ));
            }
        }
    }
    Ok(entries)
}

fn total_bytes(entries: &[(PathBuf, Entry)]) -> u64 {
    entries
        .iter()
        .map(|(_, entry)| match entry {
            Entry::File(bytes) => *bytes,
            _ => 0,
        })
        .sum()
}

fn copy_entries(release: &Path, entries: &[(PathBuf, Entry)], target: &Path) -> Result<()> {
    std::fs::create_dir(target)?;
    for (inside, entry) in entries {
        let to = target.join(inside);
        match entry {
            Entry::Folder => std::fs::create_dir(&to)?,
            Entry::File(_) => {
                std::fs::copy(release.join(inside), &to)?;
                writable_by_owner(&to)?;
            }
            #[cfg(unix)]
            Entry::Link(link) => std::os::unix::fs::symlink(link, &to)?,
        }
    }
    Ok(())
}

/// The copy must be removable later, and nobody else may change it.
fn writable_by_owner(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        let executable = if mode & 0o111 == 0 { 0 } else { 0o100 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600 | executable))?;
    }
    #[cfg(not(unix))]
    {
        let mut permissions = std::fs::metadata(path)?.permissions();
        if permissions.readonly() {
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "only makes a file writable by everybody on Unix"
            )]
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
        }
    }
    Ok(())
}

fn size_text(bytes: u64) -> String {
    let megabytes = bytes.div_ceil(1024 * 1024);
    if megabytes < 1024 {
        format!("{megabytes} MB")
    } else {
        format!("{:.1} GB", megabytes as f64 / 1024.0)
    }
}

// ---------------------------------------------------------------------------------------
// Private folder

fn private_folder(os: HostOs, env: &UserEnv, xdg_data_home: Option<PathBuf>) -> Result<PathBuf> {
    let absolute = |path: &Option<PathBuf>, name: &str| {
        path.clone()
            .filter(|path| looks_absolute(os, path))
            .ok_or_else(|| Error::unavailable(format!("{name} must be set to an absolute path")))
    };
    Ok(match os {
        // `Semwright\blender` is the add-on's.
        HostOs::Windows => absolute(&env.local_appdata, "LOCALAPPDATA")?
            .join("Semwright")
            .join("blender-driver"),
        HostOs::MacOs => absolute(&env.home, "HOME")?
            .join("Library/Application Support/Semwright/blender-driver"),
        HostOs::Linux => match xdg_data_home.filter(|path| looks_absolute(os, path)) {
            Some(data) => data.join("semwright-blender"),
            None => absolute(&env.home, "HOME")?.join(".local/share/semwright-blender"),
        },
    })
}

struct Store {
    root: PathBuf,
}

impl Store {
    fn open() -> Result<Self> {
        let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        let root = private_folder(HostOs::current(), &UserEnv::from_env(), data)?;
        // Grants need the canonical spelling. The folder may not exist yet.
        Ok(Self {
            root: real_path(&root),
        })
    }

    fn manifest(&self) -> PathBuf {
        self.root.join("manifest.json")
    }
    fn record(&self) -> PathBuf {
        self.root.join("connection.json")
    }
    fn programs(&self) -> PathBuf {
        self.root.join("programs")
    }
    fn releases(&self) -> PathBuf {
        self.root.join("releases")
    }

    /// Create the folders. They hold programs the broker runs, so they are the owner's only.
    fn prepare(&self) -> Result<()> {
        if let Some(parent) = self.root.parent() {
            // On Windows the parent is Semwright's own folder, which the broker requires to be
            // private; on Linux it is the ordinary data folder.
            if !parent.exists() && !cfg!(target_os = "linux") {
                create_config_parent(&self.root)?;
            }
            std::fs::create_dir_all(parent)?;
        }
        semwright_platform_services::private_data_directory(&self.root)?;
        for name in ["programs", "releases", "scratch", "fonts"] {
            semwright_platform_services::private_data_directory(&self.root.join(name))?;
        }
        Ok(())
    }

    /// Held for the whole change, so two commands never write the record at once. `seen` is the
    /// record this command decided from.
    fn lock(&self, seen: &Record) -> Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("lock"))?;
        if file.try_lock().is_err() || self.load()? != *seen {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Another `semwright blender` command is running. Try again when it finishes",
            ));
        }
        Ok(file)
    }

    fn load(&self) -> Result<Record> {
        let Some(text) = read_small(&self.record(), MAX_RECORD)? else {
            return Ok(Record::default());
        };
        serde_json::from_str::<Record>(&text)
            .ok()
            .filter(|record| record.version == 1)
            .ok_or_else(|| {
                Error::invalid(format!(
                    "{} is damaged or was written by a newer Semwright",
                    self.record().display()
                ))
            })
    }

    fn save(&self, record: &Record) -> Result<()> {
        write_private(&self.record(), &pretty(record)?).map(|_| ())
    }

    /// Where the copy of a release goes. Its name says which one it is.
    fn release(&self, version: &BlenderVersion, sha256: &str) -> PathBuf {
        self.releases()
            .join(format!("blender-{}-{}", version.text(), &sha256[..16]))
    }

    /// Copy a release unless it is there already. An unfinished copy never gets the final name.
    fn keep_release(
        &self,
        release: &Path,
        entries: &[(PathBuf, Entry)],
        target: &Path,
        sha256: &str,
    ) -> Result<()> {
        if reject_link(target)?.is_some() {
            if file_sha256(&target.join(EXECUTABLE_NAME)).is_ok_and(|kept| kept == sha256) {
                return Ok(());
            }
            std::fs::remove_dir_all(target)?;
        }
        let partial = self
            .releases()
            .join(format!("partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&partial);
        let result = copy_entries(release, entries, &partial).and_then(|()| {
            if file_sha256(&partial.join(EXECUTABLE_NAME))? != sha256 {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Blender changed while it was being copied. Run the command again",
                ));
            }
            rename_when_released(&partial, target)
        });
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&partial);
        }
        result
    }

    fn driver_manifest(&self, connection: &Connection) -> Result<Manifest> {
        let mut manifest: Manifest = serde_json::from_str(MANIFEST_TEMPLATE)?;
        manifest.version = env!("CARGO_PKG_VERSION").into();
        manifest.executable = connection.driver.clone();
        manifest.sha256 = file_sha256(&connection.driver)?;
        manifest.application.supported_versions = vec![connection.blender_version.clone()];
        let runner = file_sha256(&connection.runner)?;
        for tool in &mut manifest.tools {
            if tool.root == RUNNER {
                tool.sha256 = runner.clone();
                if cfg!(target_os = "windows") {
                    // The one extra right Blender has there; see the driver's README.
                    tool.windows_lpac = vec![WindowsLpacCapability::RegistryRead];
                }
            } else {
                tool.sha256 = connection.executable_sha256.clone();
            }
        }
        if cfg!(target_os = "windows") {
            // Blender loads its libraries and its Python from its own folder.
            for mount in manifest.mounts.iter_mut().filter(|m| m.root == RUNTIME) {
                mount.execute = true;
            }
            manifest.resources.open_files = 512;
        }
        manifest.validate()?;
        Ok(manifest)
    }

    /// What the connection needs in the broker configuration.
    fn entries(&self, record: &Record) -> Entries {
        let connection = record.connection.as_ref();
        let mut open = BTreeSet::from([FONTS.to_owned()]);
        if connection.is_some_and(|connection| connection.file_access) {
            open.insert(WORKSPACE.into());
        }
        Entries {
            manifest: self.manifest(),
            authority: DRIVER_AUTHORITY,
            added_authority: record.added_authority,
            grants: connection.map_or_else(Vec::new, |connection| {
                self.grants(connection, &self.root.join("scratch"))
            }),
            open,
            marker: CONFIG_MARKER,
            owns: |name| GRANTS.contains(&name),
        }
    }

    fn grants(&self, connection: &Connection, scratch: &Path) -> Vec<FilesystemGrant> {
        let grant = |name: &str, path: &Path, write| FilesystemGrant {
            name: name.into(),
            path: path.to_path_buf(),
            read: true,
            write,
        };
        // The runner points Blender at the system's font settings, which only Linux has.
        let fonts = std::fs::canonicalize("/etc/fonts")
            .ok()
            .filter(|_| cfg!(target_os = "linux"))
            .unwrap_or_else(|| self.root.join("fonts"));
        vec![
            grant(WORKSPACE, &connection.folder, true),
            grant(RUNTIME, &connection.runtime, false),
            grant(SCRATCH, scratch, true),
            grant(FONTS, &fonts, false),
            grant(RUNNER, &connection.runner, false),
            grant(EXECUTABLE, &connection.runtime.join(EXECUTABLE_NAME), false),
        ]
    }

    /// Start the driver and its Blender once in the real sandbox, before anything the broker reads
    /// changes.
    async fn rehearse(&self, connection: &Connection) -> Result<()> {
        let folder = self.root.join(format!("rehearsal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        semwright_platform_services::private_data_directory(&folder)?;
        let result = async {
            let (scratch, state) = (folder.join("scratch"), folder.join("state"));
            semwright_platform_services::private_data_directory(&scratch)?;
            semwright_platform_services::private_data_directory(&state)?;
            semwright_driver_host::conformance(
                self.driver_manifest(connection)?,
                &state,
                &broker::sandbox_helper()?,
                &self.grants(connection, &scratch),
                false,
            )
            .await
        }
        .await;
        remove_when_released(&folder).await;
        result.map(|_| ())
    }

    /// Write everything the broker reads, and save the record.
    fn publish(&self, record: &mut Record, config: &mut BrokerConfig) -> Result<()> {
        let mut changed = match &record.connection {
            Some(connection) => write_private(
                &self.manifest(),
                &pretty(&self.driver_manifest(connection)?)?,
            )?,
            None => false,
        };
        if let Some(text) = config.merged_with(&self.entries(record))? {
            config.write(text)?;
            changed = true;
        }
        if changed {
            record.changed_ms = broker_control::now_ms();
        }
        self.save(record)
    }

    /// Drop the releases and programs that the connection does not use. One that still runs cannot
    /// be removed on Windows; the next command tries again.
    fn tidy(&self, record: &Record) {
        let used: BTreeSet<&Path> = record
            .connection
            .iter()
            .flat_map(|c| [c.runtime.as_path(), &c.driver, &c.runner])
            .collect();
        for path in sorted_children(&self.programs()) {
            if !used.contains(path.as_path()) {
                let _ = std::fs::remove_file(path);
            }
        }
        for path in sorted_children(&self.releases()) {
            if !used.contains(path.as_path()) {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }

    /// Remove everything once nothing is connected and no broker runs these programs.
    async fn remove(&self) {
        for name in ["manifest.json", "connection.json", "lock"] {
            let _ = std::fs::remove_file(self.root.join(name));
        }
        remove_when_released(&self.root).await;
    }
}

/// Windows can hold a file that was just written for a moment, while it is checked.
fn rename_when_released(from: &Path, to: &Path) -> Result<()> {
    let mut attempts = if cfg!(target_os = "windows") { 40 } else { 1 };
    loop {
        attempts -= 1;
        match std::fs::rename(from, to) {
            Err(error) if attempts > 0 && error.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            result => return Ok(result?),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Refusals

/// The driver's commands and grant names can only belong to one setup.
fn refuse_other_setup(config: &BrokerConfig, store: &Store) -> Result<()> {
    if let Some(path) = config.other_driver(DRIVER_ID, &store.manifest())? {
        return Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "The broker configuration already loads another Blender driver: {}. Remove it from `drivers` in {} to let this command manage the connection",
                path.display(),
                config.path.display()
            ),
        ));
    }
    let table = config.table()?;
    let ours = store.manifest();
    let connected = table
        .get("drivers")
        .and_then(toml::Value::as_array)
        .is_some_and(|drivers| {
            drivers
                .iter()
                .any(|driver| driver.as_str().map(Path::new) == Some(&ours))
        });
    if connected {
        return Ok(());
    }
    let taken = table
        .get("policy")
        .and_then(|policy| policy.get("filesystem"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|grant| grant.get("name").and_then(toml::Value::as_str))
        .find(|name| GRANTS.contains(name));
    match taken {
        Some(name) => Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "{} already has a grant named \"{name}\", a name the Blender driver needs. Give that grant another name, or remove it if you no longer use it",
                config.path.display()
            ),
        )),
        None => Ok(()),
    }
}

/// Refuse while another grant would let generic file commands into what is reserved for the
/// driver. The broker does not start with that configuration.
fn refuse_opened_folder(config: &BrokerConfig, store: &Store, record: &Record) -> Result<()> {
    let policy: semwright_policy::PolicyConfig = config
        .with(&store.entries(record))?
        .remove("policy")
        .map(toml::Value::try_into)
        .transpose()
        .map_err(|_| {
            Error::invalid(format!(
                "`policy` in {} is not valid; fix it before connecting a folder",
                config.path.display()
            ))
        })?
        .unwrap_or_default();
    let Some((open, reserved)) = policy.opened_driver_grant(|path| Ok(real_path(path)))? else {
        return Ok(());
    };
    let message = if reserved.name == WORKSPACE && open.name == WORKSPACE_GRANT {
        format!(
            "{} is the workspace of the Blender add-on (`semwright blender setup`), and generic file commands can reach that one. Connect another folder, or add --allow-file-access to use the folder with both",
            open.path.display()
        )
    } else if reserved.name == WORKSPACE {
        format!(
            "The grant \"{}\" ({}) in {} lets generic file commands reach {}, which is reserved for the Blender driver. Narrow or remove that grant, or add --allow-file-access to accept that",
            open.name,
            open.path.display(),
            config.path.display(),
            reserved.path.display()
        )
    } else {
        format!(
            "The grant \"{}\" ({}) in {} reaches {}, which is reserved for an application driver. Narrow or remove that grant",
            open.name,
            open.path.display(),
            config.path.display(),
            reserved.path.display()
        )
    };
    Err(Error::new(ErrorCode::PolicyDenied, message))
}

pub(super) fn refuse_macos() -> Result<()> {
    if cfg!(target_os = "macos") {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Connecting a folder needs the application driver sandbox, which is not available on macOS yet. Nothing was changed. The add-on works on macOS: start with `semwright blender install-addon`",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Connect

/// What `connect` decided, before it changes anything.
struct Plan {
    connection: Connection,
    release: PathBuf,
    entries: Vec<(PathBuf, Entry)>,
    /// Bytes that have to be copied, or 0 when the copy is there already.
    copy_bytes: u64,
    earlier: Option<PathBuf>,
    /// The owner is asked before every change, not only before the sensitive ones.
    asks_always: bool,
}

impl Plan {
    /// What the owner allows with this connection.
    fn allows(&self) -> String {
        let mut text = if self.asks_always {
            "Agents will be able to change and save the .blend files in this folder. You are asked before each change, as your configuration says (confirm_mutations = true).".to_owned()
        } else {
            "Agents will be able to change and save the .blend files in this folder without asking you each time. Deleting things and saving over another file ask first. To keep a task to its part of a file, start it with `semwright-mcp --part`. To be asked before every change, set confirm_mutations = true under [policy] in daemon.toml.".to_owned()
        };
        if self.connection.file_access {
            text.push_str(FILE_ACCESS);
        }
        text
    }

    fn view(&self, status: &str) -> Value {
        json!({
            "schema_version": 1,
            "action": "connect",
            "status": status,
            "folder": self.connection.folder,
            "earlier_folder": self.earlier,
            "blender": {
                "path": self.connection.blender,
                "version": self.connection.blender_version,
                "certified": self.connection.certified,
            },
            "copy_bytes": self.copy_bytes,
            "asks_before_every_change": self.asks_always,
            "file_access": self.connection.file_access,
        })
    }
}

fn describe(connection: &Connection) -> String {
    let note = if connection.certified {
        ""
    } else {
        " (works, not certified)"
    };
    format!("Blender {}{note}", connection.blender_version)
}

/// The folder as the broker knows it, whether it exists or not.
fn folder_path(folder: &Path) -> Result<PathBuf> {
    let folder = real_path(&std::path::absolute(folder)?);
    if folder.exists() && !folder.is_dir() {
        return Err(Error::invalid(format!(
            "{} is not a folder. Name the folder that holds the .blend files",
            folder.display()
        )));
    }
    Ok(folder)
}

/// A disk that fills up while Blender is copied would stop other programs of the owner too.
fn require_space(plan: &Plan, store: &Store) -> Result<()> {
    let Some(disk) = store.root.ancestors().find(|folder| folder.exists()) else {
        return Ok(());
    };
    let free = semwright_platform_services::free_space(disk)?;
    if plan.copy_bytes == 0 || free >= plan.copy_bytes.saturating_add(SPACE_LEFT) {
        return Ok(());
    }
    Err(Error::new(
        ErrorCode::ResourceExhausted,
        format!(
            "Semwright keeps a private copy of Blender ({}) in {} and leaves {} free, but that disk has {}",
            size_text(plan.copy_bytes),
            store.root.display(),
            size_text(SPACE_LEFT),
            size_text(free)
        ),
    ))
}

pub(super) async fn connect(context: &Context<'_>, options: &Connect) -> Result<()> {
    let store = Store::open()?;
    let folder = folder_path(&options.folder)?;
    refuse_location("folder", &folder, &store.root, context.config_dir)?;
    let seen = store.load()?;
    let mut config = BrokerConfig::read(context.config_dir)?;
    refuse_other_setup(&config, &store)?;

    let driver = program("Blender driver", DRIVER_PROGRAM, options.driver.as_deref())?;
    let runner = program(
        "Blender session runner",
        RUNNER_PROGRAM,
        options.runner.as_deref(),
    )?;
    let chosen = choose(
        &detect(options.select.blender.as_deref())
            .await?
            .installations,
    )?;
    let entries = release_entries(&chosen.release)?;
    let executable_sha256 = file_sha256(&chosen.release.join(EXECUTABLE_NAME))?;
    let runtime = store.release(&chosen.version, &executable_sha256);
    let earlier = seen
        .connection
        .as_ref()
        .map(|earlier| earlier.folder.clone());
    let mut plan = Plan {
        copy_bytes: if runtime.is_dir() {
            0
        } else {
            total_bytes(&entries)
        },
        earlier: earlier.filter(|earlier| *earlier != folder),
        asks_always: asks_always(&config)?,
        connection: Connection {
            folder,
            file_access: options.allow_file_access,
            blender: chosen.path,
            blender_version: chosen.version.text(),
            certified: chosen.version.certified(),
            runtime,
            executable_sha256,
            // The private copies replace these below.
            driver: driver.clone(),
            runner: runner.clone(),
        },
        release: chosen.release,
        entries,
    };
    let mut record = seen.clone();
    if seen.connection.is_none() {
        record.added_authority = !config.allows(DRIVER_AUTHORITY)?;
    }
    record.connection = Some(plan.connection.clone());
    refuse_opened_folder(&config, &store, &record)?;
    require_space(&plan, &store)?;
    if context.dry_run {
        return print_plan(context, &plan, &store, &config);
    }

    context.say(format!(
        "Connecting {} with {}",
        escape_terminal_text(&plan.connection.folder.display().to_string()),
        describe(&plan.connection)
    ));
    if let Some(earlier) = &plan.earlier {
        context.say(format!(
            "  ! Agents work on one folder at a time, so they will no longer reach {}",
            escape_terminal_text(&earlier.display().to_string())
        ));
    }
    // Connecting the same folder again allows nothing new.
    let allowed = seen.connection.as_ref().is_some_and(|earlier| {
        earlier.folder == plan.connection.folder
            && (earlier.file_access || !plan.connection.file_access)
    });
    if !allowed {
        context.consent(&plan.allows(), options.yes)?;
    }
    let created = !plan.connection.folder.exists();
    std::fs::create_dir_all(&plan.connection.folder)?;
    // The system can give a new folder another name, for example without a final dot.
    if folder_path(&plan.connection.folder)? != plan.connection.folder {
        return Err(Error::invalid(
            "The system gave the folder another name. Choose a simpler one",
        ));
    }
    store.prepare()?;
    config.prepare()?;
    let lock = store.lock(&seen)?;
    let prepared = prepare_programs(context, &store, &seen, &mut plan, &driver, &runner).await;
    if let Err(error) = prepared {
        drop(lock);
        if seen.connection.is_none() {
            store.remove().await;
        } else {
            store.tidy(&seen);
        }
        if created {
            let _ = std::fs::remove_dir(&plan.connection.folder);
        }
        return Err(Error::new(
            error.code,
            format!(
                "Blender could not be connected on this computer, so nothing was changed: {}{}",
                error.message.trim_end_matches('.'),
                damaged_copy(&plan)
            ),
        ));
    }
    record.connection = Some(plan.connection.clone());

    let before = Before {
        config: config.text().map(str::to_owned),
        manifest: read_small(&store.manifest(), MAX_RECORD)?,
        record: seen,
        was_running: broker::find(&config.path).await? != broker::Found::Stopped,
    };
    let result = async {
        store.publish(&mut record, &mut config)?;
        let client = context
            .refresh_broker(
                &config,
                DRIVER_ID,
                record.changed_ms,
                options.yes,
                || Ok(()),
            )
            .await?;
        match client {
            Some(_) => ask_blender().await.map(Some),
            None => Ok(None),
        }
    }
    .await;
    let mut view = plan.view("connected");
    match result {
        Ok(Some(summary)) => {
            store.tidy(&record);
            view["blender"]["answered"] = summary["version_string"].clone();
        }
        Ok(None) => view["status"] = json!("restart-needed"),
        Err(error) => {
            let undone = step_back(&store, &mut config, before).await;
            drop(lock);
            if !store.manifest().exists() {
                store.remove().await;
            }
            let outcome = match undone {
                Ok(()) => "The connection was undone".to_owned(),
                Err(problem) => format!(
                    "Not everything could be undone: {}. Run `semwright blender disconnect`",
                    problem.message.trim_end_matches('.')
                ),
            };
            return Err(Error::new(
                error.code,
                format!(
                    "{}. {outcome}{}",
                    error.message.trim_end_matches('.'),
                    damaged_copy(&plan)
                ),
            ));
        }
    }
    if context.machine {
        return print_result(&view, true);
    }
    println!();
    if view["status"] == "restart-needed" {
        println!(
            "Prepared. Restart Semwright (or your AI app) to finish. `semwright blender status` tells how it is."
        );
    } else {
        println!(
            "Connected. Agents work on this folder in a Blender of their own without a window."
        );
        println!("If your AI app does not use Semwright yet, run: semwright connect");
    }
    println!("Undo with: semwright blender disconnect");
    Ok(())
}

/// A copy from before is taken as good when its Blender program is. Another damaged file in it shows
/// only when Blender does not work.
fn damaged_copy(plan: &Plan) -> &'static str {
    if plan.copy_bytes > 0 {
        return "";
    }
    ". If this Blender worked before, Semwright's copy of it may be damaged: run `semwright blender disconnect` and connect again to replace it"
}

/// Make the private copies, and prove that they work together, before anything else changes.
async fn prepare_programs(
    context: &Context<'_>,
    store: &Store,
    seen: &Record,
    plan: &mut Plan,
    driver: &Path,
    runner: &Path,
) -> Result<()> {
    if plan.copy_bytes > 0 {
        context.say(format!(
            "  … Copying Blender ({}). Once for each version",
            size_text(plan.copy_bytes)
        ));
    }
    store.keep_release(
        &plan.release,
        &plan.entries,
        &plan.connection.runtime,
        &plan.connection.executable_sha256,
    )?;
    plan.connection.driver = keep_program(&store.programs(), driver, DRIVER_PROGRAM)?.0;
    plan.connection.runner = keep_program(&store.programs(), runner, RUNNER_PROGRAM)?.0;
    if seen.connection.as_ref() == Some(&plan.connection) {
        return Ok(());
    }
    context.say("  … Starting it in the sandbox");
    store.rehearse(&plan.connection).await?;
    context.say("  ✓ Blender works in the sandbox");
    Ok(())
}

/// Start a Blender through the broker, as an agent would, and close it again.
async fn ask_blender() -> Result<Value> {
    // A session of its own, so that its Blender does not stay open after this command.
    let mut client = ipc::Client::connect(&ipc::default_socket()?, None).await?;
    let summary = broker::ask(&mut client, "driver.blender.introspect.summary", json!({}))
        .await
        .map_err(|error| {
            Error::new(
                error.code,
                format!("Semwright could not start Blender: {}", error.message),
            )
        });
    let _ = client.leave().await;
    summary
}

/// What a connection that does not work has to put back.
struct Before {
    config: Option<String>,
    manifest: Option<String>,
    record: Record,
    was_running: bool,
}

/// Take back a connection that does not work. Other applications depend on the broker, so its
/// working configuration comes first, and a later step that fails does not stop the others.
async fn step_back(store: &Store, config: &mut BrokerConfig, before: Before) -> Result<()> {
    let stopped = match broker::find(&config.path).await {
        Ok(broker::Found::Ours(failed)) => broker::stop(&failed).await,
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    let restored = if config.text() == before.config.as_deref() {
        Ok(())
    } else {
        config.restore(before.config)
    };
    let manifest = match &before.manifest {
        Some(text) => write_private(&store.manifest(), text).map(|_| ()),
        None => std::fs::remove_file(store.manifest()).map_err(Error::from),
    };
    let saved = store.save(&before.record);
    if stopped.is_ok() {
        store.tidy(&before.record);
    }
    let started = if before.was_running {
        match broker::sibling("semwrightd") {
            Ok(daemon) => broker::start(&daemon, &config.path).await.map(|_| ()),
            Err(error) => Err(error),
        }
    } else {
        Ok(())
    };
    restored.and(manifest).and(saved).and(stopped).and(started)
}

fn print_plan(
    context: &Context<'_>,
    plan: &Plan,
    store: &Store,
    config: &BrokerConfig,
) -> Result<()> {
    let view = plan.view("would-connect");
    if context.machine {
        return print_result(&view, true);
    }
    println!(
        "Would connect {} with {}. Nothing was changed.",
        text_at(&view, "/folder"),
        describe(&plan.connection)
    );
    if let Some(earlier) = &plan.earlier {
        println!(
            "  • take away the access to {}",
            escape_terminal_text(&earlier.display().to_string())
        );
    }
    if plan.copy_bytes > 0 {
        println!(
            "  • copy that Blender ({}) to {}",
            size_text(plan.copy_bytes),
            escape_terminal_text(&store.root.display().to_string())
        );
    }
    println!(
        "  • give the Blender driver access to the folder in {}",
        escape_terminal_text(&config.path.display().to_string())
    );
    println!("  • start or restart Semwright, and start Blender once to see that it works");
    println!();
    println!("{}", plan.allows());
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Status and disconnect

pub(super) async fn status(context: &Context<'_>) -> Result<()> {
    let store = Store::open()?;
    let record = store.load()?;
    let config = BrokerConfig::read(context.config_dir)?;
    let found = broker::find(&config.path).await?;
    let connection = record.connection.as_ref();
    let stale = connection.is_some() && found.is_stale(record.changed_ms);
    let problem = match &found {
        broker::Found::Ours(running) if connection.is_some() => {
            broker::driver_problem(running, DRIVER_ID)
        }
        _ => None,
    };
    // A grant the owner added later can keep the broker from starting.
    let refused = connection
        .and_then(|_| refuse_opened_folder(&config, &store, &record).err())
        .map(|error| error.message);
    let view = json!({
        "schema_version": 1,
        "broker_running": found != broker::Found::Stopped,
        "restart_needed": stale,
        "configuration_problem": refused,
        "driver_problem": problem,
        "connection": connection.map(|connection| json!({
            "folder": connection.folder,
            "folder_present": connection.folder.is_dir(),
            "file_access": connection.file_access,
            "blender": connection.blender,
            "blender_version": connection.blender_version,
            "certified": connection.certified,
        })),
    });
    if context.machine {
        return print_result(&view, true);
    }
    let Some(connection) = connection else {
        println!(
            "No folder is connected. Next: semwright blender connect <folder with .blend files>"
        );
        return Ok(());
    };
    println!(
        "  {} ({})",
        text_at(&view, "/connection/folder"),
        describe(connection)
    );
    if !connection.folder.is_dir() {
        println!("  ! The folder is gone. Connect it where it is now, or disconnect it");
    }
    println!(
        "Semwright is {}.",
        match (view["broker_running"] == true, stale) {
            (true, true) => "running, and has to restart to see this connection",
            (true, false) => "running",
            (false, _) => "not running. Your AI app starts it",
        }
    );
    if let Some(problem) = view["configuration_problem"].as_str() {
        println!(
            "Semwright cannot start with this configuration: {}",
            escape_terminal_text(problem)
        );
    }
    if let Some(problem) = view["driver_problem"].as_str() {
        println!(
            "The Blender driver is off: {}",
            escape_terminal_text(problem)
        );
    }
    Ok(())
}

pub(super) async fn disconnect(context: &Context<'_>, yes: bool) -> Result<()> {
    let store = Store::open()?;
    let mut record = store.load()?;
    let folder = record.connection.as_ref().map(|c| c.folder.clone());
    // Without a connection there can still be files that a running broker held.
    if folder.is_none() && !store.root.exists() {
        return Err(Error::new(
            ErrorCode::NotFound,
            "No Blender folder is connected",
        ));
    }
    let mut view = json!({
        "schema_version": 1,
        "action": "disconnect",
        "status": "would-disconnect",
        "folder": folder,
    });
    if context.dry_run {
        if context.machine {
            return print_result(&view, true);
        }
        println!(
            "Would take away the agents' access to {} and remove Semwright's copy of Blender. Nothing was changed.",
            text_at(&view, "/folder")
        );
        return Ok(());
    }
    let mut config = BrokerConfig::read(context.config_dir)?;
    store.prepare()?;
    let lock = store.lock(&record)?;
    if record.connection.take().is_some() {
        store.publish(&mut record, &mut config)?;
    }
    // Restart only a broker that runs; nothing here needs one that does not.
    let refreshed = broker::find(&config.path).await? == broker::Found::Stopped
        || context
            .refresh_broker(&config, DRIVER_ID, record.changed_ms, yes, || Ok(()))
            .await?
            .is_some();
    drop(lock);
    if refreshed {
        store.remove().await;
    }
    view["status"] = json!("disconnected");
    view["broker_restart_needed"] = json!(!refreshed);
    if context.machine {
        return print_result(&view, true);
    }
    match &folder {
        Some(folder) => println!(
            "Disconnected {}. Its files stay as they are.",
            escape_terminal_text(&folder.display().to_string())
        ),
        None => println!("Nothing was connected."),
    }
    if !refreshed {
        println!(
            "  Restart Semwright (or your AI app): until then it keeps the access it started with. Then run this command again to remove its copy of Blender."
        );
    }
    Ok(())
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

    /// A release with the shape that matters here.
    fn release(folder: &Path) -> PathBuf {
        for name in ["scripts", "extensions", "datafiles", "python"] {
            std::fs::create_dir_all(folder.join("5.3").join(name)).unwrap();
        }
        std::fs::create_dir_all(folder.join("lib")).unwrap();
        std::fs::write(folder.join(EXECUTABLE_NAME), "blender").unwrap();
        std::fs::write(folder.join("5.3/scripts/one.py"), "one = 1").unwrap();
        folder.join(EXECUTABLE_NAME)
    }

    fn setup() -> Setup {
        let temp = tempfile::tempdir().unwrap();
        let base = plain_path(&temp.path().canonicalize().unwrap());
        let store = Store {
            root: base.join("private"),
        };
        store.prepare().unwrap();
        let folder = base.join("scenes");
        std::fs::create_dir(&folder).unwrap();
        let blender = release(&base.join("blender"));
        let entries = release_entries(&base.join("blender")).unwrap();
        let executable_sha256 = file_sha256(&blender).unwrap();
        let version = BlenderVersion {
            major: 5,
            minor: 3,
            patch: 1,
            label: None,
        };
        let runtime = store.release(&version, &executable_sha256);
        store
            .keep_release(
                &base.join("blender"),
                &entries,
                &runtime,
                &executable_sha256,
            )
            .unwrap();
        let keep = |name: &str| {
            let source = base.join(name);
            std::fs::write(&source, name).unwrap();
            keep_program(&store.programs(), &source, name).unwrap().0
        };
        let connection = Connection {
            folder,
            file_access: false,
            blender,
            blender_version: version.text(),
            certified: true,
            runtime,
            executable_sha256,
            driver: keep(DRIVER_PROGRAM),
            runner: keep(RUNNER_PROGRAM),
        };
        Setup {
            _temp: temp,
            base,
            store,
            record: Record {
                added_authority: true,
                connection: Some(connection),
                ..Record::default()
            },
        }
    }

    fn config(setup: &Setup, text: Option<&str>) -> BrokerConfig {
        BrokerConfig {
            path: setup.base.join("config").join("daemon.toml"),
            text: text.map(str::to_owned),
        }
    }

    fn granting(name: &str, path: &Path) -> String {
        format!(
            "[[policy.filesystem]]\nname = {name:?}\npath = {:?}\nread = true\nwrite = true\n",
            path.display().to_string()
        )
    }

    fn installation(path: PathBuf, major: u32, minor: u32) -> Installation {
        Installation {
            path,
            source: "path",
            version: Some(BlenderVersion {
                major,
                minor,
                patch: 0,
                label: None,
            }),
            error: None,
        }
    }

    #[test]
    fn a_certified_complete_release_wins_and_a_spread_out_one_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        let spread = base.join("usr").join(EXECUTABLE_NAME);
        std::fs::create_dir(base.join("usr")).unwrap();
        std::fs::write(&spread, "blender").unwrap();
        let newest = release(&base.join("newest"));
        let certified = release(&base.join("certified"));

        let found = [
            installation(spread.clone(), 5, 3),
            installation(newest, 6, 0),
            installation(certified.clone(), 5, 3),
        ];
        assert_eq!(choose(&found).unwrap().path, certified);
        let error = choose(&found[..1]).err().unwrap();
        assert!(error.message.contains("blender.org"), "{}", error.message);
        assert!(error.message.contains(&spread.display().to_string()));
        assert!(choose(&[]).is_err());
    }

    #[test]
    fn the_copy_has_the_release_without_the_owners_settings() {
        let setup = setup();
        let source = setup.base.join("blender");
        let connection = setup.record.connection.as_ref().unwrap();
        assert_eq!(
            std::fs::read_to_string(connection.runtime.join("5.3/scripts/one.py")).unwrap(),
            "one = 1"
        );
        std::fs::create_dir(source.join("portable")).unwrap();
        std::fs::write(source.join("portable/userpref.blend"), "mine").unwrap();
        let entries = release_entries(&source).unwrap();
        assert!(
            entries
                .iter()
                .all(|(path, _)| !path.starts_with("portable"))
        );
        assert_eq!(total_bytes(&entries), 14);

        // A Blender that changes during the copy leaves nothing behind.
        let target = setup.store.releases().join("other");
        let error = setup
            .store
            .keep_release(&source, &entries, &target, "0000")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(sorted_children(&setup.store.releases()).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_kept_only_when_they_stay_inside_the_release() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("blender");
        release(&source);
        std::fs::write(source.join("lib/libone.so.1"), "library").unwrap();
        std::os::unix::fs::symlink("libone.so.1", source.join("lib/libone.so")).unwrap();
        let target = temp.path().join("copy");
        copy_entries(&source, &release_entries(&source).unwrap(), &target).unwrap();
        assert_eq!(
            std::fs::read_link(target.join("lib/libone.so")).unwrap(),
            Path::new("libone.so.1")
        );
        std::fs::write(temp.path().join("secret"), "secret").unwrap();
        std::os::unix::fs::symlink("../secret", source.join("outside")).unwrap();
        assert!(release_entries(&source).is_err());
    }

    #[test]
    fn the_broker_configuration_gains_and_loses_only_our_entries() {
        let setup = setup();
        let docs = granting("docs", &setup.base.join("docs"));
        let original = format!(
            "# Mine\n\nmax_sessions = 12\n\n[policy]\nallow = [\"blender.observe\"]\n\n{docs}"
        );
        let config = config(&setup, Some(&original));
        refuse_other_setup(&config, &setup.store).unwrap();
        refuse_opened_folder(&config, &setup.store, &setup.record).unwrap();
        let connected = config
            .merged_with(&setup.store.entries(&setup.record))
            .unwrap()
            .unwrap();
        assert!(connected.starts_with("# Mine\n"), "{connected}");
        let table: toml::Table = toml::from_str(&connected).unwrap();
        let policy: semwright_policy::PolicyConfig = table["policy"].clone().try_into().unwrap();
        assert_eq!(policy.filesystem.len(), 1 + GRANTS.len());
        assert!(policy.allow.contains(DRIVER_AUTHORITY));
        assert!(policy.driver_only.contains(WORKSPACE));
        assert!(!policy.driver_only.contains("docs"));

        // Connecting again changes nothing, and the names it uses are its own.
        let config = BrokerConfig {
            text: Some(connected),
            ..config
        };
        refuse_other_setup(&config, &setup.store).unwrap();
        let entries = setup.store.entries(&setup.record);
        assert_eq!(config.merged_with(&entries).unwrap(), None);

        let gone = Record {
            connection: None,
            ..setup.record.clone()
        };
        let disconnected = config
            .merged_with(&setup.store.entries(&gone))
            .unwrap()
            .unwrap();
        assert_eq!(
            toml::from_str::<toml::Table>(&disconnected).unwrap(),
            toml::from_str::<toml::Table>(&original).unwrap()
        );
    }

    #[test]
    fn the_owner_reads_what_agents_may_do_without_a_question() {
        let setup = setup();
        let always = |text: Option<&str>| asks_always(&config(&setup, text)).unwrap();
        assert!(!always(None));
        assert!(!always(Some("[policy]\nconfirm_mutations = false\n")));
        assert!(always(Some("[policy]\nconfirm_mutations = true\n")));
    }

    #[test]
    fn a_grant_that_opens_the_folder_or_takes_a_name_is_refused() {
        let mut setup = setup();
        let around = config(&setup, Some(&granting("all", &setup.base)));
        let error = refuse_opened_folder(&around, &setup.store, &setup.record).unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        let scenes = setup.base.join("scenes");
        let addon = config(&setup, Some(&granting(WORKSPACE_GRANT, &scenes)));
        let error = refuse_opened_folder(&addon, &setup.store, &setup.record).unwrap_err();
        assert!(error.message.contains("add-on"), "{}", error.message);
        // With both ways into the folder open, that is what the owner asked for.
        setup.record.connection.as_mut().unwrap().file_access = true;
        refuse_opened_folder(&addon, &setup.store, &setup.record).unwrap();

        let taken = config(&setup, Some(&granting(SCRATCH, &setup.base.join("mine"))));
        let error = refuse_other_setup(&taken, &setup.store).unwrap_err();
        assert!(error.message.contains("\"scratch\""), "{}", error.message);
    }

    #[test]
    fn the_manifest_pins_the_private_copies() {
        let setup = setup();
        let connection = setup.record.connection.as_ref().unwrap();
        let manifest = setup.store.driver_manifest(connection).unwrap();
        assert_eq!(manifest.executable, connection.driver);
        assert_eq!(manifest.sha256, file_sha256(&connection.driver).unwrap());
        let pins: Vec<_> = manifest.tools.iter().map(|tool| &tool.sha256).collect();
        let runner = file_sha256(&connection.runner).unwrap();
        assert_eq!(pins, [&runner, &connection.executable_sha256]);
        // Every grant the manifest asks for exists, under the name it uses.
        let grants = setup.store.grants(connection, &setup.base);
        for root in manifest
            .mounts
            .iter()
            .map(|mount| &mount.root)
            .chain(manifest.system_config.iter().map(|config| &config.root))
            .chain(manifest.tools.iter().map(|tool| &tool.root))
        {
            assert!(grants.iter().any(|grant| grant.name == *root), "{root}");
        }
    }

    #[test]
    fn unused_copies_go_away() {
        let mut setup = setup();
        let old = setup.store.releases().join("blender-4.5.1-old");
        std::fs::create_dir(&old).unwrap();
        setup.store.tidy(&setup.record);
        assert!(!old.exists());
        assert_eq!(sorted_children(&setup.store.releases()).len(), 1);
        assert_eq!(sorted_children(&setup.store.programs()).len(), 2);
        setup.record.connection = None;
        setup.store.tidy(&setup.record);
        assert_eq!(sorted_children(&setup.store.programs()).len(), 0);
    }

    #[test]
    fn the_private_folder_is_not_the_addons() {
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
        let ours = "/home/user/.local/share/semwright-blender";
        assert_eq!(folder(HostOs::Linux, None), ours);
        assert_eq!(folder(HostOs::Linux, Some("relative")), ours);
        assert_eq!(
            folder(HostOs::Linux, Some("/data")),
            "/data/semwright-blender"
        );
        assert_eq!(
            folder(HostOs::Windows, None),
            "C:/Users/user/AppData/Local/Semwright/blender-driver"
        );
        assert!(private_folder(HostOs::Linux, &UserEnv::default(), None).is_err());
    }
}
