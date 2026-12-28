//! `semwright blender ...`: find the user's own Blender, install the embedded add-on,
//! prepare an owner-approved workspace and run the first verified task through the broker.
//!
//! Nothing here pins a Blender build, hash or install location. Detection searches the
//! conventional locations of each OS plus `PATH`, reads `blender --version` with a timeout
//! and keeps every result so the owner can see what was found.
use crate::{connect, escape_terminal_text, print_result};
use clap::{Args, Subcommand};
use semwright_protocol as ipc;
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

mod connection;

/// Oldest Blender series the add-on supports.
pub const MIN_SUPPORTED: Series = Series { major: 4, minor: 2 };
/// Blender series verified end to end in CI on Windows, macOS and Linux. Other supported series
/// work too but are not certified.
pub const CERTIFIED: [Series; 2] = [Series { major: 5, minor: 3 }, Series { major: 4, minor: 5 }];
/// Python package name of the add-on, as passed to `blender --addons`.
pub const ADDON_MODULE: &str = "semwright_blender";
/// Name of the filesystem grant `semwright blender setup` adds to the broker config.
pub const WORKSPACE_GRANT: &str = "blender-workspace";
/// Name of the policy preset `semwright blender setup` applies.
pub const POLICY_PRESET: &str = "blender-first-task";
/// Capabilities the preset allows. Destructive Blender commands (open, save, delete) keep
/// their built-in confirmation requirement from the command descriptors.
pub const PRESET_CAPABILITIES: [&str; 2] = ["blender.observe", "blender.modify"];
/// Environment variable the add-on reads for its workspace.
pub const WORKSPACE_ENV: &str = "SEMWRIGHT_BLENDER_WORKSPACE";
/// File the first task opens or creates inside the workspace.
pub const FIRST_TASK_FILE: &str = "semwright-first-task.blend";
pub const FIRST_TASK_OBJECT: &str = "SemwrightCube";
pub const FIRST_TASK_MATERIAL: &str = "SemwrightMaterial";
pub const FIRST_TASK_LOCATION: [f64; 3] = [0.0, 0.0, 1.0];
pub const FIRST_TASK_ROTATION: [f64; 3] = [0.0, 0.0, 0.5];
pub const FIRST_TASK_SCALE: [f64; 3] = [1.5, 1.5, 1.5];
pub const FIRST_TASK_COLOR: [f64; 4] = [0.9, 0.35, 0.1, 1.0];
/// Blender stores transforms and colors as 32-bit floats.
const TOLERANCE: f64 = 1e-4;
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_VERSION_OUTPUT: usize = 64 * 1024;
const MAX_ADDON_JSON: u64 = 4 * 1024;
const MAX_BROKER_CONFIG: u64 = 1_048_576;
const MAX_DIRECTORY_ENTRIES: usize = 256;

/// Add-on package files embedded in the binary, so installation never depends on a source
/// checkout or a download. Keep this list equal to the `.py`, `.json` and `.toml` files of
/// `adapters/blender/semwright_blender/`.
pub const ADDON_FILES: &[(&str, &str)] = &[
    (
        "__init__.py",
        include_str!("../../../adapters/blender/semwright_blender/__init__.py"),
    ),
    (
        "commands.json",
        include_str!("../../../adapters/blender/semwright_blender/commands.json"),
    ),
    (
        "commands.py",
        include_str!("../../../adapters/blender/semwright_blender/commands.py"),
    ),
    (
        "export_scope.py",
        include_str!("../../../adapters/blender/semwright_blender/export_scope.py"),
    ),
    (
        "host.py",
        include_str!("../../../adapters/blender/semwright_blender/host.py"),
    ),
    (
        "validation.py",
        include_str!("../../../adapters/blender/semwright_blender/validation.py"),
    ),
];

#[derive(Subcommand, Debug)]
pub enum BlenderCommand {
    /// Find installed Blender versions and pick the newest supported one (4.2 or newer).
    Detect {
        #[command(flatten)]
        select: Select,
    },
    /// Let agents work on the .blend files of a folder, in a Blender of their own without a
    /// window. Undo it with `semwright blender disconnect`. Linux and Windows.
    Connect(connection::Connect),
    /// Show the connected folder and whether Semwright can use it.
    Status,
    /// Take away the access to the connected folder. Its files stay as they are.
    Disconnect {
        /// Restart a running broker without asking.
        #[arg(long)]
        yes: bool,
    },
    /// For the Blender window you have open: copy the embedded add-on into Blender's user add-on
    /// folder for the detected version. Never touches Blender preferences.
    InstallAddon {
        #[command(flatten)]
        select: Select,
        /// Target this Blender series (for example 4.2) instead of detecting one.
        #[arg(long, value_parser = parse_series)]
        blender_version: Option<Series>,
        /// Replace a different existing add-on folder (it is moved aside, not deleted).
        #[arg(long)]
        force: bool,
        /// Remove the add-on folder instead of installing it.
        #[arg(long)]
        remove: bool,
    },
    /// Create a workspace, point the add-on at it and grant it in the broker config.
    Setup {
        /// Directory the add-on may read and write. Created when missing.
        #[arg(long)]
        workspace: PathBuf,
    },
    /// Start the detected Blender with the add-on enabled for this session only. Does not wait.
    Launch {
        #[command(flatten)]
        select: Select,
        /// A .blend file inside the workspace to open.
        #[arg(long)]
        file: Option<PathBuf>,
        /// Workspace to use instead of the one recorded by `semwright blender setup`.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Create, save, reopen and verify a small scene through the broker.
    FirstTask {
        /// Workspace to use instead of the one recorded by `semwright blender setup`.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

#[derive(Args, Debug, Clone, Default)]
pub struct Select {
    /// Use this Blender executable instead of searching. It is still version-checked.
    #[arg(long, env = "SEMWRIGHT_BLENDER")]
    pub blender: Option<PathBuf>,
}

// ---------------------------------------------------------------------------------------
// Versions

/// A Blender release series (`major.minor`), which names its user configuration folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Series {
    pub major: u32,
    pub minor: u32,
}
impl std::fmt::Display for Series {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

pub fn parse_series(text: &str) -> std::result::Result<Series, String> {
    let (major, minor) = text
        .split_once('.')
        .ok_or_else(|| "expected MAJOR.MINOR, for example 4.2".to_owned())?;
    let parse = |part: &str| {
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err("expected MAJOR.MINOR, for example 4.2".to_owned());
        }
        part.parse::<u32>()
            .map_err(|_| "expected MAJOR.MINOR, for example 4.2".to_owned())
    };
    Ok(Series {
        major: parse(major)?,
        minor: parse(minor)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlenderVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// Release label such as `LTS` or `Alpha`, when Blender prints one.
    pub label: Option<String>,
}
impl BlenderVersion {
    pub fn series(&self) -> Series {
        Series {
            major: self.major,
            minor: self.minor,
        }
    }
    pub fn supported(&self) -> bool {
        self.series() >= MIN_SUPPORTED
    }
    pub fn certified(&self) -> bool {
        CERTIFIED.contains(&self.series())
    }
    fn number(&self) -> (u32, u32, u32) {
        (self.major, self.minor, self.patch)
    }
    pub fn text(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parse `blender --version` output. Blender may print warnings before its banner, so the
/// first line of the form `Blender <major>.<minor>[.<patch>] [label]` wins. Build hashes and
/// dates are deliberately ignored: no build is pinned.
pub fn parse_version_output(text: &str) -> Option<BlenderVersion> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("Blender ") else {
            continue;
        };
        let mut words = rest.split_whitespace();
        let Some(number) = words.next() else {
            continue;
        };
        let parts = number.split('.').collect::<Vec<_>>();
        if !(2..=3).contains(&parts.len())
            || parts
                .iter()
                .any(|p| p.is_empty() || p.len() > 4 || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let value = |index: usize| {
            parts
                .get(index)
                .map_or(Some(0), |part| part.parse::<u32>().ok())
        };
        let (Some(major), Some(minor), Some(patch)) = (value(0), value(1), value(2)) else {
            continue;
        };
        let label = words
            .next()
            .filter(|word| {
                !word.is_empty()
                    && word.len() <= 32
                    && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            .map(str::to_owned);
        return Some(BlenderVersion {
            major,
            minor,
            patch,
            label,
        });
    }
    None
}

// ---------------------------------------------------------------------------------------
// Host and user directories

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Windows,
    MacOs,
    Linux,
}
impl HostOs {
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// The environment values that decide user directories. Captured once so resolution is a
/// pure function that tests can exercise for every OS on any host.
#[derive(Debug, Clone, Default)]
pub struct UserEnv {
    pub home: Option<PathBuf>,
    pub appdata: Option<PathBuf>,
    pub local_appdata: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_state_home: Option<PathBuf>,
    pub blender_user_scripts: Option<PathBuf>,
    pub endpoint_dir: Option<PathBuf>,
}
impl UserEnv {
    pub fn from_env() -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = if cfg!(target_os = "windows") {
            var("USERPROFILE").or_else(|| var("HOME"))
        } else {
            var("HOME")
        };
        Self {
            home,
            appdata: var("APPDATA"),
            local_appdata: var("LOCALAPPDATA"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            xdg_state_home: var("XDG_STATE_HOME"),
            blender_user_scripts: var("BLENDER_USER_SCRIPTS"),
            endpoint_dir: var("SEMWRIGHT_BLENDER_ENDPOINT_DIR"),
        }
    }
}

/// Host-independent absolute-path test, so Windows rules can be checked on Linux and back.
pub fn looks_absolute(os: HostOs, path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    match os {
        HostOs::Windows => {
            let bytes = text.as_bytes();
            text.starts_with(r"\\")
                || (bytes.len() >= 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && matches!(bytes[2], b'\\' | b'/'))
        }
        HostOs::MacOs | HostOs::Linux => text.starts_with('/'),
    }
}

fn required(os: HostOs, value: &Option<PathBuf>, name: &str) -> Result<PathBuf> {
    let path = value
        .clone()
        .ok_or_else(|| Error::unavailable(format!("{name} is not set")))?;
    if !looks_absolute(os, &path) {
        return Err(Error::invalid(format!("{name} must be an absolute path")));
    }
    Ok(path)
}

fn optional(os: HostOs, value: &Option<PathBuf>, name: &str) -> Result<Option<PathBuf>> {
    match value {
        None => Ok(None),
        Some(_) => required(os, value, name).map(Some),
    }
}

fn join_all(base: PathBuf, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base, |path, part| path.join(part))
}

/// Blender's user add-on folder for one series. `BLENDER_USER_SCRIPTS` wins when set, as it
/// does in Blender itself. Flatpak Blender keeps its configuration inside the sandbox home.
pub fn addon_root(os: HostOs, env: &UserEnv, series: Series, flatpak: bool) -> Result<PathBuf> {
    if let Some(scripts) = optional(os, &env.blender_user_scripts, "BLENDER_USER_SCRIPTS")? {
        return Ok(scripts.join("addons"));
    }
    let base = match os {
        HostOs::Windows => join_all(
            required(os, &env.appdata, "APPDATA")?,
            &["Blender Foundation", "Blender"],
        ),
        HostOs::MacOs => join_all(
            required(os, &env.home, "HOME")?,
            &["Library", "Application Support", "Blender"],
        ),
        HostOs::Linux if flatpak => join_all(
            required(os, &env.home, "HOME")?,
            &[".var", "app", "org.blender.Blender", "config", "blender"],
        ),
        HostOs::Linux => match optional(os, &env.xdg_config_home, "XDG_CONFIG_HOME")? {
            Some(config) => config.join("blender"),
            None => join_all(required(os, &env.home, "HOME")?, &[".config", "blender"]),
        },
    };
    Ok(join_all(base, &[&series.to_string(), "scripts", "addons"]))
}

/// Directory of the bridge endpoint file and `addon.json` (shared with the add-on).
pub fn endpoint_directory(os: HostOs, env: &UserEnv) -> Result<PathBuf> {
    if let Some(directory) = optional(os, &env.endpoint_dir, "SEMWRIGHT_BLENDER_ENDPOINT_DIR")? {
        return Ok(directory);
    }
    Ok(match os {
        HostOs::Windows => join_all(
            required(os, &env.local_appdata, "LOCALAPPDATA")?,
            &["Semwright", "blender"],
        ),
        HostOs::MacOs => join_all(
            required(os, &env.home, "HOME")?,
            &["Library", "Application Support", "Semwright", "blender"],
        ),
        HostOs::Linux => match optional(os, &env.xdg_state_home, "XDG_STATE_HOME")? {
            Some(state) => join_all(state, &["semwright", "blender"]),
            None => join_all(
                required(os, &env.home, "HOME")?,
                &[".local", "state", "semwright", "blender"],
            ),
        },
    })
}

/// Windows `canonicalize` returns verbatim (`\\?\`) paths. Blender and Python compare
/// workspaces in their ordinary form, so strip the prefix where it is purely syntactic.
pub fn plain_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// The real path of a folder, also of one that does not exist yet.
pub(crate) fn real_path(path: &Path) -> PathBuf {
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

fn utf8(path: &Path, what: &str) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::invalid(format!("{what} must be valid Unicode")))
}

// ---------------------------------------------------------------------------------------
// Detection

#[derive(Debug, Clone)]
pub struct Installation {
    pub path: PathBuf,
    pub source: &'static str,
    pub version: Option<BlenderVersion>,
    pub error: Option<String>,
}
impl Installation {
    pub fn supported(&self) -> bool {
        self.version.as_ref().is_some_and(BlenderVersion::supported)
    }
    pub fn flatpak(&self) -> bool {
        self.source == "flatpak"
    }
    fn view(&self) -> Value {
        json!({
            "path": self.path,
            "source": self.source,
            "version": self.version.as_ref().map(BlenderVersion::text),
            "series": self.version.as_ref().map(|v| v.series().to_string()),
            "label": self.version.as_ref().and_then(|v| v.label.clone()),
            "supported": self.supported(),
            "certified": self.version.as_ref().is_some_and(BlenderVersion::certified),
            "error": self.error,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct Detection {
    pub installations: Vec<Installation>,
    pub selected: Option<usize>,
    pub searched: Vec<PathBuf>,
}
impl Detection {
    pub fn chosen(&self) -> Option<&Installation> {
        self.selected
            .and_then(|index| self.installations.get(index))
    }
    pub fn view(&self) -> Value {
        json!({
            "schema_version": 1,
            "minimum_supported": MIN_SUPPORTED.to_string(),
            "certified": CERTIFIED.iter().map(Series::to_string).collect::<Vec<_>>(),
            "installations": self.installations.iter().map(Installation::view).collect::<Vec<_>>(),
            "selected": self.chosen().map(Installation::view),
            "searched": self.searched,
            "windows_registry_searched": false,
        })
    }
    fn require(&self) -> Result<&Installation> {
        self.chosen().ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "No supported Blender ({MIN_SUPPORTED} or newer) was found. Install Blender from blender.org, or pass --blender <path to the blender executable>."
                ),
            )
        })
    }
}

/// A certified version wins over an uncertified one, then the newest; on a tie the earliest
/// search location wins.
pub fn select_newest(installations: &[Installation]) -> Option<usize> {
    installations
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            item.version
                .as_ref()
                .filter(|version| version.supported())
                .map(|version| (index, (version.certified(), version.number())))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
        .map(|(index, _)| index)
}

pub(crate) fn sorted_children(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return vec![];
    };
    let mut children = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .take(MAX_DIRECTORY_ENTRIES)
        .collect::<Vec<_>>();
    children.sort();
    children
}

fn name_starts_with(path: &Path, prefix: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().starts_with(prefix))
}

/// Conventional install locations for the host, most specific first. `PATH` comes last.
fn candidate_locations(os: HostOs, env: &UserEnv) -> (Vec<(PathBuf, &'static str)>, Vec<PathBuf>) {
    let mut out = Vec::new();
    let mut searched = Vec::new();
    let home = env.home.clone().filter(|home| looks_absolute(os, home));
    match os {
        HostOs::Windows => {
            let mut roots = Vec::new();
            for name in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
                if let Some(root) = std::env::var_os(name).map(PathBuf::from)
                    && looks_absolute(os, &root)
                    && !roots.contains(&root)
                {
                    roots.push(root);
                }
            }
            for root in roots {
                let foundation = root.join("Blender Foundation");
                for child in sorted_children(&foundation) {
                    out.push((child.join("blender.exe"), "program-files"));
                }
                searched.push(foundation);
                let steam = join_all(root, &["Steam", "steamapps", "common", "Blender"]);
                out.push((steam.join("blender.exe"), "steam"));
                searched.push(steam);
            }
        }
        HostOs::MacOs => {
            let mut folders = vec![PathBuf::from("/Applications")];
            if let Some(home) = &home {
                folders.push(home.join("Applications"));
            }
            for folder in folders {
                for child in sorted_children(&folder) {
                    if name_starts_with(&child, "blender")
                        && child.extension().is_some_and(|ext| ext == "app")
                    {
                        out.push((
                            join_all(child, &["Contents", "MacOS", "Blender"]),
                            "applications",
                        ));
                    }
                }
                searched.push(folder);
            }
            if let Some(home) = &home {
                let steam = join_all(
                    home.clone(),
                    &[
                        "Library",
                        "Application Support",
                        "Steam",
                        "steamapps",
                        "common",
                        "Blender",
                    ],
                );
                out.push((
                    join_all(
                        steam.clone(),
                        &["Blender.app", "Contents", "MacOS", "Blender"],
                    ),
                    "steam",
                ));
                searched.push(steam);
            }
        }
        HostOs::Linux => {
            out.push((PathBuf::from("/snap/bin/blender"), "snap"));
            out.push((
                PathBuf::from("/var/lib/flatpak/exports/bin/org.blender.Blender"),
                "flatpak",
            ));
            if let Some(home) = &home {
                out.push((
                    join_all(
                        home.clone(),
                        &[
                            ".local",
                            "share",
                            "flatpak",
                            "exports",
                            "bin",
                            "org.blender.Blender",
                        ],
                    ),
                    "flatpak",
                ));
            }
            for child in sorted_children(Path::new("/opt")) {
                if name_starts_with(&child, "blender") {
                    out.push((child.join("blender"), "opt"));
                }
            }
            searched.push(PathBuf::from("/opt"));
            if let Some(home) = &home {
                for steam in [
                    join_all(home.clone(), &[".steam", "steam"]),
                    join_all(home.clone(), &[".local", "share", "Steam"]),
                ] {
                    let folder = join_all(steam, &["steamapps", "common", "Blender"]);
                    out.push((folder.join("blender"), "steam"));
                    searched.push(folder);
                }
            }
        }
    }
    let executable = if os == HostOs::Windows {
        "blender.exe"
    } else {
        "blender"
    };
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            if looks_absolute(os, &directory) {
                out.push((directory.join(executable), "path"));
            }
        }
    }
    (out, searched)
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Identity used to drop duplicates. Snap and Flatpak entry points are links to a generic
/// launcher, so for those the literal path is the identity.
fn identity(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(real) if name_starts_with(&real, "blender") => real,
        _ => path.to_path_buf(),
    }
}

async fn probe_version(path: &Path) -> std::result::Result<BlenderVersion, String> {
    let mut command = tokio::process::Command::new(path);
    command
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command
        .spawn()
        .map_err(|error| format!("could not start ({:?})", error.kind()))?;
    let output = tokio::time::timeout(VERSION_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| format!("--version timed out after {}s", VERSION_TIMEOUT.as_secs()))?
        .map_err(|error| format!("could not read --version ({:?})", error.kind()))?;
    let bytes = &output.stdout[..output.stdout.len().min(MAX_VERSION_OUTPUT)];
    parse_version_output(&String::from_utf8_lossy(bytes))
        .ok_or_else(|| "unrecognized --version output".to_owned())
}

pub async fn detect(explicit: Option<&Path>) -> Result<Detection> {
    let os = HostOs::current();
    let env = UserEnv::from_env();
    let (candidates, searched) = match explicit {
        Some(path) => {
            if !is_executable_file(path) {
                return Err(Error::invalid(format!(
                    "--blender is not an executable file: {}",
                    path.display()
                )));
            }
            (vec![(path.to_path_buf(), "explicit")], vec![])
        }
        None => candidate_locations(os, &env),
    };
    let mut seen = Vec::new();
    let mut installations = Vec::new();
    for (path, source) in candidates {
        if !is_executable_file(&path) {
            continue;
        }
        let key = identity(&path);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let path = plain_path(&path);
        let (version, error) = match probe_version(&path).await {
            Ok(version) => (Some(version), None),
            Err(error) => (None, Some(error)),
        };
        let error = error.or_else(|| {
            version
                .as_ref()
                .filter(|version| !version.supported())
                .map(|_| format!("unsupported: Semwright needs Blender {MIN_SUPPORTED} or newer"))
        });
        installations.push(Installation {
            path,
            source,
            version,
            error,
        });
    }
    let selected = select_newest(&installations);
    Ok(Detection {
        installations,
        selected,
        searched,
    })
}

pub fn print_detection(value: &Value, machine: bool) -> Result<()> {
    if machine {
        return print_result(value, true);
    }
    let installations = value["installations"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if installations.is_empty() {
        println!("No Blender installation was found.");
    } else {
        println!("Blender installations:");
    }
    let selected = value.pointer("/selected/path");
    for item in &installations {
        let mark = if item["supported"] == true {
            "✓"
        } else {
            "✗"
        };
        let note = if item["supported"] == true && item["certified"] != true {
            "  (works, not certified)"
        } else {
            ""
        };
        let chosen = if Some(&item["path"]) == selected {
            "  [selected]"
        } else {
            ""
        };
        let version = match (item["version"].as_str(), item["label"].as_str()) {
            (Some(version), Some(label)) => format!("{version} {label}"),
            (Some(version), None) => version.to_owned(),
            _ => "unknown".to_owned(),
        };
        println!(
            "  {mark} {:<14} {} ({}){chosen}{note}",
            escape_terminal_text(&version),
            escape_terminal_text(item["path"].as_str().unwrap_or_default()),
            escape_terminal_text(item["source"].as_str().unwrap_or_default()),
        );
        if let Some(error) = item["error"].as_str() {
            println!("      {}", escape_terminal_text(error));
        }
    }
    if selected.is_none() {
        println!();
        println!(
            "Semwright needs Blender {MIN_SUPPORTED} or newer. Install it from blender.org, or pass --blender <path>."
        );
    } else {
        println!();
        if cfg!(not(target_os = "macos")) {
            println!("Next, for agents that work on files: semwright blender connect <folder>");
            println!("Or, for the Blender window you have open: semwright blender install-addon");
        } else {
            println!("Next: semwright blender install-addon");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Add-on installation

fn embedded(name: &str) -> Option<&'static str> {
    ADDON_FILES
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, content)| *content)
}

/// How an existing add-on folder compares with the embedded package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Absent,
    Identical,
    Different,
}

pub(crate) fn reject_link(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("Refusing to follow a link: {}", path.display()),
        )),
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Compare an installed folder with the embedded files. Python byte-code caches are ignored.
pub fn compare_installed(target: &Path) -> Result<Existing> {
    let Some(metadata) = reject_link(target)? else {
        return Ok(Existing::Absent);
    };
    if !metadata.is_dir() {
        return Ok(Existing::Different);
    }
    let mut found = 0usize;
    for entry in std::fs::read_dir(target)?.take(MAX_DIRECTORY_ENTRIES + 1) {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(Existing::Different);
        };
        let kind = entry.file_type()?;
        if name == "__pycache__" && kind.is_dir() {
            continue;
        }
        let Some(expected) = embedded(name) else {
            return Ok(Existing::Different);
        };
        if !kind.is_file() {
            return Ok(Existing::Different);
        }
        if std::fs::read(entry.path())? != expected.as_bytes() {
            return Ok(Existing::Different);
        }
        found += 1;
    }
    Ok(if found == ADDON_FILES.len() {
        Existing::Identical
    } else {
        Existing::Different
    })
}

pub(crate) fn timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Backups go beside `addons/`, where Blender does not look for add-ons.
fn backup_location(addons: &Path) -> PathBuf {
    let parent = addons.parent().unwrap_or(addons);
    parent.join(format!("{ADDON_MODULE}.semwright-backup-{}", timestamp()))
}

pub(crate) fn write_new_file(path: &Path, content: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(content)?;
    file.sync_all()?;
    Ok(())
}

fn stage_addon(staging: &Path) -> Result<()> {
    std::fs::create_dir(staging)?;
    for (name, content) in ADDON_FILES {
        write_new_file(&staging.join(name), content.as_bytes())?;
    }
    Ok(())
}

/// Install the embedded add-on into `addons/semwright_blender`. Idempotent when identical;
/// a different folder is only replaced with `force`, and then moved aside rather than deleted.
pub fn install_addon_at(addons: &Path, force: bool, dry_run: bool) -> Result<Value> {
    let target = addons.join(ADDON_MODULE);
    let existing = compare_installed(&target)?;
    let files = ADDON_FILES
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>();
    let base = |status: &str, backup: Option<&Path>| {
        json!({
            "schema_version": 1,
            "action": "install",
            "status": status,
            "dry_run": dry_run,
            "target": target,
            "files": files,
            "backup": backup,
            "preferences_modified": false,
        })
    };
    match existing {
        Existing::Identical => return Ok(base("unchanged", None)),
        Existing::Different if !force => {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "A different {ADDON_MODULE} folder already exists at {}. Rerun with --force to move it aside and install this version.",
                    target.display()
                ),
            ));
        }
        _ => {}
    }
    let backup = (existing == Existing::Different).then(|| backup_location(addons));
    if dry_run {
        let status = if backup.is_some() {
            "would-replace"
        } else {
            "would-install"
        };
        return Ok(base(status, backup.as_deref()));
    }
    std::fs::create_dir_all(addons)?;
    let staging = addons
        .parent()
        .unwrap_or(addons)
        .join(format!(".{ADDON_MODULE}.install-{}", std::process::id()));
    if let Err(error) = stage_addon(&staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    if let Some(backup) = &backup
        && let Err(error) = std::fs::rename(&target, backup)
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&staging, &target) {
        if let Some(backup) = &backup {
            let _ = std::fs::rename(backup, &target);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error.into());
    }
    let status = if backup.is_some() {
        "replaced"
    } else {
        "installed"
    };
    Ok(base(status, backup.as_deref()))
}

/// Remove the add-on folder. An identical folder is deleted (it can be reinstalled from this
/// binary); a different one is only moved aside, and only with `force`.
pub fn remove_addon_at(addons: &Path, force: bool, dry_run: bool) -> Result<Value> {
    let target = addons.join(ADDON_MODULE);
    let existing = compare_installed(&target)?;
    let view = |status: &str, backup: Option<&Path>| {
        json!({
            "schema_version": 1,
            "action": "remove",
            "status": status,
            "dry_run": dry_run,
            "target": target,
            "backup": backup,
            "preferences_modified": false,
        })
    };
    match existing {
        Existing::Absent => Ok(view("absent", None)),
        Existing::Identical if dry_run => Ok(view("would-remove", None)),
        Existing::Identical => {
            for (name, _) in ADDON_FILES {
                std::fs::remove_file(target.join(name))?;
            }
            let cache = target.join("__pycache__");
            if reject_link(&cache)?.is_some_and(|metadata| metadata.is_dir()) {
                std::fs::remove_dir_all(&cache)?;
            }
            std::fs::remove_dir(&target)?;
            Ok(view("removed", None))
        }
        Existing::Different if !force => Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "{} differs from the add-on in this Semwright build. Rerun with --force to move it aside (it is not deleted).",
                target.display()
            ),
        )),
        Existing::Different => {
            let backup = backup_location(addons);
            if dry_run {
                return Ok(view("would-move-aside", Some(&backup)));
            }
            std::fs::rename(&target, &backup)?;
            Ok(view("moved-aside", Some(&backup)))
        }
    }
}

// ---------------------------------------------------------------------------------------
// Workspace and broker configuration

fn addon_json_document(workspace: &str) -> Result<String> {
    Ok(serde_json::to_string(&json!({"version": 1, "workspace": workspace}))? + "\n")
}

pub(crate) fn read_small(path: &Path, max: u64) -> Result<Option<String>> {
    let Some(metadata) = reject_link(path)? else {
        return Ok(None);
    };
    if !metadata.is_file() || metadata.len() > max {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            format!(
                "Refusing a non-regular or oversized file: {}",
                path.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != semwright_platform_services::current_uid()
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                format!("File must be owner-only: {}", path.display()),
            ));
        }
    }
    Ok(Some(std::fs::read_to_string(path)?))
}

/// Replace a small private file atomically (temporary file in the same directory + rename).
pub(crate) fn replace_private_file(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("File has no parent directory"))?;
    let temporary = parent.join(format!(
        ".{}.semwright-{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    let result = write_new_file(&temporary, content.as_bytes())
        .and_then(|()| std::fs::rename(&temporary, path).map_err(Error::from));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Workspace recorded in `addon.json`, if any.
pub fn recorded_workspace(endpoint_dir: &Path) -> Result<Option<PathBuf>> {
    let Some(text) = read_small(&endpoint_dir.join("addon.json"), MAX_ADDON_JSON)? else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(&text)?;
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(Error::invalid("addon.json has an unsupported version"));
    }
    Ok(value
        .get("workspace")
        .and_then(Value::as_str)
        .map(PathBuf::from))
}

/// The workspace a command should use: explicit flag, else `addon.json`.
pub fn resolve_workspace(explicit: Option<&Path>) -> Result<PathBuf> {
    let path = match explicit {
        Some(path) => path.to_path_buf(),
        None => {
            let directory = endpoint_directory(HostOs::current(), &UserEnv::from_env())?;
            recorded_workspace(&directory)?.ok_or_else(|| {
                Error::new(
                    ErrorCode::NotFound,
                    "No Blender workspace is configured. Run `semwright blender setup --workspace <dir>` first.",
                )
            })?
        }
    };
    let canonical = std::fs::canonicalize(&path).map_err(|_| {
        Error::new(
            ErrorCode::NotFound,
            format!(
                "Blender workspace does not exist: {}. Run `semwright blender setup --workspace <dir>`.",
                path.display()
            ),
        )
    })?;
    if !canonical.is_dir() {
        return Err(Error::invalid("Blender workspace must be a directory"));
    }
    Ok(plain_path(&canonical))
}

/// Add the `blender-first-task` preset to an owner broker config, preserving every other
/// setting. Returns `None` when the config already contains it (idempotent).
///
/// The broker policy schema has fixed profiles, so the preset is expressed in that schema:
/// `blender.observe` and `blender.modify` in `policy.allow`, plus a read/write filesystem grant
/// named `blender-workspace`. Confirmation for destructive Blender commands comes from their
/// descriptors and is not relaxed.
pub fn merge_broker_config(existing: Option<&str>, grant_path: &str) -> Result<Option<String>> {
    use toml::{Table, Value as Toml};
    let mut table: Table = match existing {
        Some(text) => text.parse().map_err(|_| {
            Error::invalid(
                "The broker configuration is not valid TOML; fix it before running blender setup",
            )
        })?,
        None => Table::new(),
    };
    let mut changed = existing.is_none();
    if !table.contains_key("policy") {
        table.insert("policy".into(), Toml::Table(Table::new()));
    }
    let policy = table
        .get_mut("policy")
        .and_then(Toml::as_table_mut)
        .ok_or_else(|| Error::invalid("`policy` in the broker configuration must be a table"))?;
    if !policy.contains_key("allow") {
        policy.insert("allow".into(), Toml::Array(vec![]));
    }
    let allow = policy
        .get_mut("allow")
        .and_then(Toml::as_array_mut)
        .ok_or_else(|| Error::invalid("`policy.allow` must be an array"))?;
    for capability in PRESET_CAPABILITIES {
        if !allow.iter().any(|item| item.as_str() == Some(capability)) {
            allow.push(Toml::String(capability.into()));
            changed = true;
        }
    }
    if !policy.contains_key("filesystem") {
        policy.insert("filesystem".into(), Toml::Array(vec![]));
    }
    let grants = policy
        .get_mut("filesystem")
        .and_then(Toml::as_array_mut)
        .ok_or_else(|| Error::invalid("`policy.filesystem` must be an array of tables"))?;
    let mut grant = Table::new();
    grant.insert("name".into(), Toml::String(WORKSPACE_GRANT.into()));
    grant.insert("path".into(), Toml::String(grant_path.into()));
    grant.insert("read".into(), Toml::Boolean(true));
    grant.insert("write".into(), Toml::Boolean(true));
    let current = grants.iter_mut().find(|item| {
        item.as_table()
            .and_then(|table| table.get("name"))
            .and_then(Toml::as_str)
            == Some(WORKSPACE_GRANT)
    });
    match current {
        Some(item) if item.as_table() == Some(&grant) => {}
        Some(item) => {
            *item = Toml::Table(grant);
            changed = true;
        }
        None => {
            grants.push(Toml::Table(grant));
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let body = toml::to_string(&table).map_err(|_| {
        Error::new(
            ErrorCode::Internal,
            "Could not serialize the broker configuration",
        )
    })?;
    let text = config_header(existing, PRESET_MARKER) + "\n" + &body;
    validate_policy(&text)?;
    Ok(Some(text))
}

const PRESET_MARKER: &str = "# blender-first-task preset (semwright blender setup): allows blender.observe and blender.modify and grants the Blender workspace. Destructive Blender actions still need approval.";

/// Leading comment block of the existing file, plus the comment that names the preset. Comments elsewhere
/// cannot be kept by a structural rewrite; the caller keeps a backup of the previous file.
pub(crate) fn config_header(existing: Option<&str>, marker: &str) -> String {
    let mut header = String::new();
    match existing {
        Some(text) => {
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with('#') {
                    header.push_str(line);
                    header.push('\n');
                } else if !line.is_empty() {
                    break;
                }
            }
        }
        None => header.push_str(
            "# Owner-controlled broker configuration; agents cannot expand this policy.\n",
        ),
    }
    if !header.contains(marker) {
        header.push_str(marker);
        header.push('\n');
    }
    header
}

#[derive(serde::Deserialize)]
struct PolicyOnly {
    #[serde(default)]
    policy: semwright_policy::PolicyConfig,
}

fn parse_policy(text: &str) -> Result<semwright_policy::PolicyConfig> {
    toml::from_str::<PolicyOnly>(text)
        .map(|parsed| parsed.policy)
        .map_err(|_| Error::invalid("The merged broker policy does not match its schema"))
}

pub(crate) fn validate_policy(text: &str) -> Result<()> {
    semwright_policy::Policy::new(parse_policy(text)?).map(|_| ())
}

pub(crate) fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Create the folder that holds the broker configuration folder. On macOS that is Semwright's
/// state folder (`~/Library/Application Support/Semwright`), which the broker requires to be
/// owner-only, so a missing one is created that way rather than with the process umask.
pub fn create_config_parent(config_dir: &Path) -> Result<()> {
    let Some(parent) = config_dir.parent() else {
        return Ok(());
    };
    if parent.exists() {
        return Ok(());
    }
    if let Some(grandparent) = parent.parent() {
        std::fs::create_dir_all(grandparent)?;
    }
    semwright_platform_services::private_data_directory(parent)
}

/// The broker configuration with `workspace` granted, or `None` when it has that already. Refuses
/// a workspace with which the broker would not start.
fn plan_grant(
    workspace: &Path,
    config_dir: &Path,
    endpoint_dir: &Path,
    env: &UserEnv,
    existing: Option<&str>,
) -> Result<Option<String>> {
    if workspace.parent().is_none() || env.home.as_deref().is_some_and(|home| workspace == home) {
        return Err(Error::invalid(
            "Choose a dedicated project folder for the Blender workspace, not a drive root or your home folder",
        ));
    }
    let mut protected = vec![config_dir.to_path_buf(), endpoint_dir.to_path_buf()];
    if let Ok(paths) = semwright_platform_services::paths() {
        protected.extend([paths.config, paths.state, paths.runtime, paths.cache]);
    }
    if protected
        .iter()
        .any(|private| overlaps(workspace, &real_path(private)))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "The Blender workspace overlaps Semwright configuration, runtime or state; choose a separate project folder",
        ));
    }
    let merged = merge_broker_config(existing, &utf8(workspace, "The workspace path")?)?;
    if let Some(text) = merged.as_deref().or(existing) {
        refuse_opened_folder(text, &config_dir.join("daemon.toml"))?;
    }
    Ok(merged)
}

/// The broker does not start while a grant reaches a folder that `driver_only` reserves, such as
/// a project connected with `semwright godot connect`.
fn refuse_opened_folder(text: &str, config: &Path) -> Result<()> {
    let policy = parse_policy(text)?;
    let Some((open, reserved)) = policy.opened_driver_grant(|path| Ok(real_path(path)))? else {
        return Ok(());
    };
    let message = if open.name == WORKSPACE_GRANT {
        format!(
            "The Blender workspace {} overlaps {}, which is reserved for an application driver (\"{}\" in {}). Choose a separate folder with --workspace",
            open.path.display(),
            reserved.path.display(),
            reserved.name,
            config.display()
        )
    } else {
        format!(
            "The grant \"{}\" ({}) in {} reaches {}, which is reserved for an application driver, so the broker does not start. Narrow or remove that grant first",
            open.name,
            open.path.display(),
            config.display(),
            reserved.path.display()
        )
    };
    Err(Error::new(ErrorCode::PolicyDenied, message))
}

pub fn setup(workspace: &Path, config_dir: &Path, dry_run: bool) -> Result<Value> {
    let os = HostOs::current();
    let env = UserEnv::from_env();
    let endpoint_dir = endpoint_directory(os, &env)?;
    let absolute = if workspace.is_absolute() {
        workspace.to_path_buf()
    } else {
        std::env::current_dir()?.join(workspace)
    };
    let workspace_existed = absolute.is_dir();
    let config = config_dir.join("daemon.toml");
    let existing = read_small(&config, MAX_BROKER_CONFIG)?;
    // Everything that can refuse this folder comes before the first write. The path is in the
    // canonical form of the broker grant (the broker compares canonical paths exactly; on Windows
    // it takes the plain drive form, never the verbatim `\\?\` form).
    let plan = |workspace: &Path| {
        plan_grant(
            workspace,
            config_dir,
            &endpoint_dir,
            &env,
            existing.as_deref(),
        )
    };
    let mut plain = real_path(&absolute);
    let mut merged = plan(&plain)?;
    if !dry_run {
        std::fs::create_dir_all(&plain)?;
        // The system can give a new folder another name, for example without a final dot.
        let created = plain_path(&std::fs::canonicalize(&plain)?);
        if created != plain {
            merged = plan(&created)?;
            plain = created;
        }
    }
    let workspace_text = utf8(&plain, "The workspace path")?;
    let grant_text = workspace_text.clone();

    // addon.json, beside the bridge endpoint file.
    let addon_json = endpoint_dir.join("addon.json");
    let document = addon_json_document(&workspace_text)?;
    let previous = read_small(&addon_json, MAX_ADDON_JSON)?;
    let addon_status = match previous.as_deref() {
        Some(text) if text == document => "kept-existing",
        Some(_) if dry_run => "would-replace",
        None if dry_run => "would-create",
        existing => {
            // The parent is Semwright's own state folder, which the broker requires to be
            // owner-only; create it that way rather than with the process umask.
            if let Some(parent) = endpoint_dir.parent()
                && !parent.exists()
            {
                if let Some(grandparent) = parent.parent() {
                    std::fs::create_dir_all(grandparent)?;
                }
                semwright_platform_services::private_data_directory(parent)?;
            }
            semwright_platform_services::private_data_directory(&endpoint_dir)?;
            replace_private_file(&addon_json, &document)?;
            if existing.is_some() {
                "replaced"
            } else {
                "created"
            }
        }
    };

    // Broker owner configuration.
    let mut backup = None;
    let config_status = match (&merged, existing.is_some(), dry_run) {
        (None, _, _) => "kept-existing",
        (Some(_), true, true) => "would-update",
        (Some(_), false, true) => "would-create",
        (Some(text), existed, false) => {
            create_config_parent(config_dir)?;
            semwright_platform_services::private_directory(config_dir)?;
            backup = connect::write(&config, text, existing.as_deref())?;
            if existed { "updated" } else { "created" }
        }
    };

    Ok(json!({
        "schema_version": 1,
        "dry_run": dry_run,
        "workspace": {
            "path": plain,
            "status": match (workspace_existed, dry_run) {
                (true, _) => "kept-existing",
                (false, true) => "would-create",
                (false, false) => "created",
            },
        },
        "addon_json": {"path": addon_json, "status": addon_status},
        "broker_config": {
            "path": config,
            "status": config_status,
            "backup": backup,
            "preset": POLICY_PRESET,
            "allow": PRESET_CAPABILITIES,
            "filesystem_grant": {"name": WORKSPACE_GRANT, "path": grant_text, "read": true, "write": true},
        },
        "authority_changed": config_status != "kept-existing",
        "next": [
            "Restart the broker so it reads the updated policy.",
            "semwright blender launch",
            "semwright blender first-task",
        ],
    }))
}

// ---------------------------------------------------------------------------------------
// Launch

pub fn launch_arguments(file: Option<&Path>) -> Vec<OsString> {
    let mut args = vec![OsString::from("--addons"), OsString::from(ADDON_MODULE)];
    if let Some(file) = file {
        args.push(file.as_os_str().to_owned());
    }
    args
}

fn resolve_blend_file(workspace: &Path, file: &Path) -> Result<PathBuf> {
    let joined = if file.is_absolute() {
        file.to_path_buf()
    } else {
        workspace.join(file)
    };
    let canonical = std::fs::canonicalize(&joined)
        .map(|path| plain_path(&path))
        .map_err(|_| Error::new(ErrorCode::NotFound, "The .blend file does not exist"))?;
    if !canonical.starts_with(workspace) || canonical == workspace {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "--file must be inside the Blender workspace",
        ));
    }
    if !canonical
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("blend"))
        || !canonical.is_file()
    {
        return Err(Error::invalid("--file must be an existing .blend file"));
    }
    Ok(canonical)
}

pub async fn launch(
    select: &Select,
    file: Option<&Path>,
    workspace: Option<&Path>,
    dry_run: bool,
) -> Result<Value> {
    let workspace = resolve_workspace(workspace)?;
    let file = file
        .map(|file| resolve_blend_file(&workspace, file))
        .transpose()?;
    let detection = detect(select.blender.as_deref()).await?;
    let blender = detection.require()?.clone();
    let series = blender
        .version
        .as_ref()
        .map(BlenderVersion::series)
        .ok_or_else(|| Error::new(ErrorCode::Internal, "Selected Blender has no version"))?;
    let addon_installed = addon_root(
        HostOs::current(),
        &UserEnv::from_env(),
        series,
        blender.flatpak(),
    )
    .map(|root| compare_installed(&root.join(ADDON_MODULE)))
    .ok()
    .and_then(Result::ok);
    let args = launch_arguments(file.as_deref());
    let mut view = json!({
        "schema_version": 1,
        "dry_run": dry_run,
        "executable": blender.path,
        "version": blender.version.as_ref().map(BlenderVersion::text),
        "args": args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "env": {WORKSPACE_ENV: workspace},
        "file": file,
        "addon_installed": addon_installed.map(|state| state != Existing::Absent),
        "addon_current": addon_installed.map(|state| state == Existing::Identical),
        "waits": false,
        "preferences_modified": false,
        "pid": Value::Null,
        "launched": false,
    });
    if blender.flatpak() {
        view["warning"] = json!(
            "Flatpak Blender runs in a sandbox that does not receive this environment or Semwright's state folder; a non-Flatpak Blender is recommended."
        );
    }
    if dry_run {
        return Ok(view);
    }
    let mut command = std::process::Command::new(&blender.path);
    command
        .args(&args)
        .env(WORKSPACE_ENV, &workspace)
        .current_dir(&workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let child = command.spawn()?;
    view["pid"] = json!(child.id());
    view["launched"] = json!(true);
    // The child is intentionally not waited for: Blender keeps running after the CLI exits.
    drop(child);
    Ok(view)
}

// ---------------------------------------------------------------------------------------
// Local command dispatch and printing

/// Run every `semwright blender` command that does not need the broker. Returns `false` for
/// `first-task` outside `--dry-run`, which the caller runs with a broker connection.
pub async fn run_local(
    command: &BlenderCommand,
    config_dir: impl FnOnce() -> Result<PathBuf>,
    machine: bool,
    dry_run: bool,
) -> Result<bool> {
    let context = |config_dir| crate::app_connection::Context {
        machine,
        dry_run,
        config_dir,
    };
    match command {
        BlenderCommand::Connect(options) => {
            connection::refuse_macos()?;
            connection::connect(&context(&config_dir()?), options).await?;
        }
        BlenderCommand::Status => connection::status(&context(&config_dir()?)).await?,
        BlenderCommand::Disconnect { yes } => {
            connection::refuse_macos()?;
            connection::disconnect(&context(&config_dir()?), *yes).await?;
        }
        BlenderCommand::Detect { select } => {
            let detection = detect(select.blender.as_deref()).await?;
            print_detection(&detection.view(), machine)?;
            detection.require()?;
        }
        BlenderCommand::InstallAddon {
            select,
            blender_version,
            force,
            remove,
        } => {
            let (series, flatpak, executable) = match blender_version {
                Some(series) => (*series, false, None),
                None => {
                    let detection = detect(select.blender.as_deref()).await?;
                    let chosen = detection.require()?;
                    let series = chosen
                        .version
                        .as_ref()
                        .map(BlenderVersion::series)
                        .ok_or_else(|| {
                            Error::new(ErrorCode::Internal, "Selected Blender has no version")
                        })?;
                    (series, chosen.flatpak(), Some(chosen.path.clone()))
                }
            };
            if series < MIN_SUPPORTED {
                return Err(Error::invalid(format!(
                    "Blender {series} is not supported; Semwright needs {MIN_SUPPORTED} or newer"
                )));
            }
            let addons = addon_root(HostOs::current(), &UserEnv::from_env(), series, flatpak)?;
            let mut result = if *remove {
                remove_addon_at(&addons, *force, dry_run)?
            } else {
                install_addon_at(&addons, *force, dry_run)?
            };
            result["blender_series"] = json!(series.to_string());
            result["blender"] = json!(executable);
            print_addon(&result, machine)?;
        }
        BlenderCommand::Setup { workspace } => {
            let result = setup(workspace, &config_dir()?, dry_run)?;
            print_setup(&result, machine)?;
        }
        BlenderCommand::Launch {
            select,
            file,
            workspace,
        } => {
            let result = launch(select, file.as_deref(), workspace.as_deref(), dry_run).await?;
            print_launch(&result, machine)?;
        }
        BlenderCommand::FirstTask { workspace } if dry_run => {
            let workspace = resolve_workspace(workspace.as_deref())?;
            print_first_task(&first_task_plan(&workspace), machine)?;
        }
        BlenderCommand::FirstTask { .. } => return Ok(false),
    }
    Ok(true)
}

pub(crate) fn text_at(value: &Value, pointer: &str) -> String {
    escape_terminal_text(
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or("-"),
    )
}

fn print_addon(value: &Value, machine: bool) -> Result<()> {
    if machine {
        return print_result(value, true);
    }
    println!(
        "Semwright Blender add-on ({}) for Blender {}: {}",
        ADDON_MODULE,
        text_at(value, "/blender_series"),
        text_at(value, "/status"),
    );
    println!("  folder: {}", text_at(value, "/target"));
    if value["backup"].is_string() {
        println!("  previous folder moved to: {}", text_at(value, "/backup"));
    }
    println!("  Blender preferences were not modified.");
    if value["action"] == "install" {
        println!();
        println!("Next: semwright blender setup --workspace <project folder>");
    }
    Ok(())
}

fn print_setup(value: &Value, machine: bool) -> Result<()> {
    if machine {
        return print_result(value, true);
    }
    println!("Semwright Blender setup");
    println!(
        "  ✓ workspace: {} ({})",
        text_at(value, "/workspace/path"),
        text_at(value, "/workspace/status")
    );
    println!(
        "  ✓ add-on workspace file: {} ({})",
        text_at(value, "/addon_json/path"),
        text_at(value, "/addon_json/status")
    );
    println!(
        "  ✓ broker policy `{POLICY_PRESET}`: {} ({})",
        text_at(value, "/broker_config/path"),
        text_at(value, "/broker_config/status")
    );
    println!("      allows blender.observe and blender.modify; grants the workspace read/write");
    if value
        .pointer("/broker_config/backup")
        .is_some_and(Value::is_string)
    {
        println!(
            "      previous config kept at {}",
            text_at(value, "/broker_config/backup")
        );
    }
    println!();
    println!("Opening and saving .blend files still asks for approval in Semwright's own window.");
    println!("Next: restart the broker, then `semwright blender launch`.");
    Ok(())
}

fn print_launch(value: &Value, machine: bool) -> Result<()> {
    if machine {
        return print_result(value, true);
    }
    let verb = if value["launched"] == true {
        "Started"
    } else {
        "Would start"
    };
    println!(
        "{verb} Blender {} with the Semwright add-on for this session",
        text_at(value, "/version")
    );
    println!("  executable: {}", text_at(value, "/executable"));
    println!(
        "  workspace:  {}",
        text_at(value, &format!("/env/{WORKSPACE_ENV}"))
    );
    if value["file"].is_string() {
        println!("  file:       {}", text_at(value, "/file"));
    }
    if value["addon_installed"] == false {
        println!(
            "  ! The add-on is not installed for this Blender version. Run `semwright blender install-addon` first."
        );
    } else if value["addon_current"] == false {
        println!(
            "  ! The installed add-on differs from this Semwright build. Run `semwright blender install-addon --force`."
        );
    }
    if let Some(warning) = value["warning"].as_str() {
        println!("  ! {}", escape_terminal_text(warning));
    }
    println!();
    println!("When Blender has opened, run: semwright blender first-task");
    Ok(())
}

// ---------------------------------------------------------------------------------------
// First task

/// One broker round trip. Kept crate-private so tests can drive the task with a fake broker.
pub(crate) trait BrokerCall {
    async fn call(&mut self, command: &str, args: Value) -> Result<Envelope>;
}

impl BrokerCall for ipc::Client {
    async fn call(&mut self, command: &str, args: Value) -> Result<Envelope> {
        self.execute(
            unique_id(),
            ExecuteRequest {
                command: command.into(),
                args,
                dry_run: false,
                backend: None,
            },
        )
        .await
    }
}

struct Step {
    label: &'static str,
    command: &'static str,
    mutation: bool,
}

static STEPS: [Step; 11] = [
    Step {
        label: "status",
        command: "blender.status",
        mutation: false,
    },
    Step {
        label: "find-object",
        command: "blender.object.get",
        mutation: false,
    },
    Step {
        label: "create-object",
        command: "blender.object.create",
        mutation: true,
    },
    Step {
        label: "transform",
        command: "blender.object.transform",
        mutation: true,
    },
    Step {
        label: "find-material",
        command: "blender.material.list",
        mutation: false,
    },
    Step {
        label: "create-material",
        command: "blender.material.create",
        mutation: true,
    },
    Step {
        label: "assign-material",
        command: "blender.material.assign",
        mutation: true,
    },
    Step {
        label: "save-new",
        command: "blender.file.save_new",
        mutation: true,
    },
    Step {
        label: "read-object",
        command: "blender.object.get",
        mutation: false,
    },
    Step {
        label: "read-materials",
        command: "blender.material.list",
        mutation: false,
    },
    Step {
        label: "inspect-file",
        command: "blender.file.inspect",
        mutation: false,
    },
];

fn step(label: &str) -> &'static Step {
    // Every label used below is in STEPS; fall back to the status step defensively.
    STEPS
        .iter()
        .find(|step| step.label == label)
        .unwrap_or(&STEPS[0])
}

fn describe(label: &str) -> &'static str {
    match label {
        "status" => "Check the Blender add-on",
        "find-object" => "Look for the task object",
        "create-object" => "Create the cube",
        "transform" => "Move, rotate and scale it",
        "find-material" => "Look for the task material",
        "create-material" => "Create the colored material",
        "assign-material" => "Assign the material",
        "save-new" => "Save a new .blend copy (never overwrites)",
        "read-object" => "Read the cube back",
        "read-materials" => "Read the material back",
        "inspect-file" => "Read the saved file without opening it",
        _ => "Step",
    }
}

/// First free task file name. Saving never replaces an existing file, so every run writes a
/// new copy and earlier results stay untouched.
fn next_task_file(workspace: &Path) -> Option<String> {
    let stem = FIRST_TASK_FILE.trim_end_matches(".blend");
    (1..=999u32)
        .map(|n| {
            if n == 1 {
                FIRST_TASK_FILE.to_owned()
            } else {
                format!("{stem}-{n}.blend")
            }
        })
        .find(|name| !workspace.join(name).exists())
}

fn first_task_plan(workspace: &Path) -> Value {
    let labels = [
        "status",
        "find-object",
        "create-object",
        "transform",
        "find-material",
        "create-material",
        "assign-material",
        "save-new",
        "read-object",
        "read-materials",
        "inspect-file",
    ];
    json!({
        "schema_version": 1,
        "task": POLICY_PRESET,
        "dry_run": true,
        "ok": true,
        "workspace": workspace,
        "file": next_task_file(workspace),
        "plan": labels.iter().map(|label| {
            let step = step(label);
            json!({"step": step.label, "command": step.command, "mutation": step.mutation, "description": describe(label)})
        }).collect::<Vec<_>>(),
        "note": "find-object and find-material decide at run time whether creation is needed. No step needs approval: nothing is opened over the current scene and no file is overwritten.",
    })
}

struct TaskRun {
    machine: bool,
    steps: Vec<Value>,
    current: Option<&'static Step>,
}

impl TaskRun {
    fn print(&self, line: &str) {
        if !self.machine {
            println!("{line}");
        }
    }

    fn record(&mut self, step: &'static Step, status: &str, detail: Value) {
        let index = self.steps.len() + 1;
        let name = format!("{} ({})", describe(step.label), step.command);
        self.print(&format!("  [{index:>2}] {name:<46} {status}"));
        self.steps.push(json!({
            "step": step.label,
            "command": step.command,
            "mutation": step.mutation,
            "status": status,
            "detail": detail,
        }));
    }

    /// Execute one step. A failed or lost mutation is reported as such and never retried.
    async fn exec<B: BrokerCall>(
        &mut self,
        broker: &mut B,
        label: &str,
        args: Value,
    ) -> Result<Value> {
        let step = step(label);
        self.current = Some(step);
        let result = match broker.call(step.command, args).await {
            Ok(envelope) if envelope.ok => Ok(envelope.data.unwrap_or_else(|| json!({}))),
            Ok(envelope) => Err(envelope.error.unwrap_or_else(|| {
                Error::new(
                    ErrorCode::Internal,
                    "The broker reported a failure without an error",
                )
            })),
            // A transport failure after sending a mutation leaves its outcome unknown.
            Err(error) if step.mutation => Err(error.uncertain()),
            Err(error) => Err(error),
        };
        if let Ok(data) = &result {
            self.record(step, "ok", data.clone());
        }
        result
    }

    /// Read-only lookup where NotFound is an answer, not a failure.
    async fn find<B: BrokerCall>(
        &mut self,
        broker: &mut B,
        label: &str,
        args: Value,
    ) -> Result<Option<Value>> {
        let step = step(label);
        self.current = Some(step);
        match broker.call(step.command, args).await {
            Ok(envelope) if envelope.ok => {
                let data = envelope.data.unwrap_or_else(|| json!({}));
                self.record(step, "found", data.clone());
                Ok(Some(data))
            }
            Ok(envelope)
                if envelope
                    .error
                    .as_ref()
                    .is_some_and(|error| error.code == ErrorCode::NotFound) =>
            {
                self.record(step, "absent", Value::Null);
                Ok(None)
            }
            Ok(envelope) => Err(envelope.error.unwrap_or_else(|| {
                Error::new(
                    ErrorCode::Internal,
                    "The broker reported a failure without an error",
                )
            })),
            Err(error) => Err(error),
        }
    }
}

fn numbers(value: Option<&Value>) -> Option<Vec<f64>> {
    value?.as_array()?.iter().map(Value::as_f64).collect()
}

fn close(actual: Option<&[f64]>, expected: &[f64]) -> bool {
    actual.is_some_and(|actual| {
        actual.len() == expected.len()
            && actual
                .iter()
                .zip(expected)
                .all(|(a, e)| (a - e).abs() <= TOLERANCE)
    })
}

fn check(actual: Option<Vec<f64>>, expected: &[f64]) -> Value {
    json!({"expected": expected, "actual": actual, "ok": close(actual.as_deref(), expected)})
}

fn material_named<'a>(list: &'a Value, name: &str) -> Option<&'a Value> {
    list.get("materials")?
        .as_array()?
        .iter()
        .find(|item| item.get("name").and_then(Value::as_str) == Some(name))
}

async fn first_task_flow<B: BrokerCall>(
    run: &mut TaskRun,
    broker: &mut B,
    workspace: &Path,
) -> Result<Value> {
    let status = run.exec(broker, "status", json!({})).await?;
    if let Some(served) = status.get("workspace").and_then(Value::as_str)
        && plain_path(Path::new(served)) != workspace
    {
        return Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "The running Blender add-on serves a different workspace ({served}). Restart Blender with `semwright blender launch`, or pass --workspace."
            ),
        ));
    }
    let file_name = next_task_file(workspace).ok_or_else(|| {
        Error::new(
            ErrorCode::Conflict,
            "The workspace already holds 999 first-task files; move some away and run first-task again.",
        )
    })?;
    if run
        .find(broker, "find-object", json!({"name": FIRST_TASK_OBJECT}))
        .await?
        .is_none()
    {
        run.exec(
            broker,
            "create-object",
            json!({"name": FIRST_TASK_OBJECT, "primitive": "cube"}),
        )
        .await?;
    }
    run.exec(
        broker,
        "transform",
        json!({
            "name": FIRST_TASK_OBJECT,
            "location": FIRST_TASK_LOCATION,
            "rotation": FIRST_TASK_ROTATION,
            "scale": FIRST_TASK_SCALE,
        }),
    )
    .await?;
    let materials = run.exec(broker, "find-material", json!({})).await?;
    match material_named(&materials, FIRST_TASK_MATERIAL) {
        None => {
            run.exec(
                broker,
                "create-material",
                json!({
                    "name": FIRST_TASK_MATERIAL,
                    "color": FIRST_TASK_COLOR,
                    "roughness": 0.4,
                    "metallic": 0.0,
                }),
            )
            .await?;
        }
        Some(existing) if !close(numbers(existing.get("color")).as_deref(), &FIRST_TASK_COLOR) => {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "A material named {FIRST_TASK_MATERIAL} already exists with a different color. Rename or delete it in Blender, then run first-task again."
                ),
            ));
        }
        Some(_) => {}
    }
    run.exec(
        broker,
        "assign-material",
        json!({"object": FIRST_TASK_OBJECT, "material": FIRST_TASK_MATERIAL}),
    )
    .await?;
    let saved = run
        .exec(broker, "save-new", json!({"path": file_name}))
        .await?;
    let object = run
        .exec(broker, "read-object", json!({"name": FIRST_TASK_OBJECT}))
        .await?;
    let materials = run.exec(broker, "read-materials", json!({})).await?;
    let inspected = run
        .exec(broker, "inspect-file", json!({"path": file_name}))
        .await?;

    let object = object.get("object").cloned().unwrap_or(Value::Null);
    let material = material_named(&materials, FIRST_TASK_MATERIAL);
    let slot_ok = object
        .get("materials")
        .and_then(Value::as_array)
        .is_some_and(|slots| {
            slots.iter().any(|slot| {
                slot.as_str() == Some(FIRST_TASK_MATERIAL)
                    || slot.get("name").and_then(Value::as_str) == Some(FIRST_TASK_MATERIAL)
            })
        });
    let lists = |key: &str, name: &str| {
        inspected
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|names| names.iter().any(|item| item.as_str() == Some(name)))
    };
    let path = workspace.join(&file_name);
    let bytes = std::fs::metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len());
    let saved_sha = saved.get("sha256").and_then(Value::as_str);
    let inspected_sha = inspected.get("sha256").and_then(Value::as_str);
    let verification = json!({
        "object": {
            "name": FIRST_TASK_OBJECT,
            "ok": object.get("name").and_then(Value::as_str) == Some(FIRST_TASK_OBJECT),
            "type": object.get("type"),
        },
        "location": check(numbers(object.get("location")), &FIRST_TASK_LOCATION),
        "rotation": check(numbers(object.get("rotation")), &FIRST_TASK_ROTATION),
        "scale": check(numbers(object.get("scale")), &FIRST_TASK_SCALE),
        "material": {
            "name": FIRST_TASK_MATERIAL,
            "ok": material.is_some_and(|m| close(numbers(m.get("color")).as_deref(), &FIRST_TASK_COLOR)),
            "expected_color": FIRST_TASK_COLOR,
            "actual_color": material.and_then(|m| numbers(m.get("color"))),
        },
        "material_slot": {"ok": slot_ok, "object": FIRST_TASK_OBJECT, "material": FIRST_TASK_MATERIAL},
        "saved_file": {
            "path": path,
            "bytes": bytes,
            "sha256": saved_sha,
            // The file is read back by name lists only, so the check proves what was persisted
            // without replacing the scene that is open in Blender.
            "ok": bytes.is_some_and(|bytes| bytes > 0)
                && saved_sha.is_some()
                && saved_sha == inspected_sha
                && lists("objects", FIRST_TASK_OBJECT)
                && lists("materials", FIRST_TASK_MATERIAL),
            "contains_object": lists("objects", FIRST_TASK_OBJECT),
            "contains_material": lists("materials", FIRST_TASK_MATERIAL),
        },
    });
    Ok(verification)
}

fn all_checks_pass(verification: &Value) -> bool {
    verification
        .as_object()
        .is_some_and(|checks| checks.values().all(|check| check["ok"] == true))
}

fn remediation(error: &Error, step: Option<&Step>, broker_config: Option<&Path>) -> String {
    let broker = match broker_config {
        Some(config) => format!(
            "semwrightd --config \"{}\" --approval-dialog",
            config.display()
        ),
        None => "semwrightd --config <daemon.toml> --approval-dialog".into(),
    };
    if !error.outcome_known && step.is_some_and(|step| step.mutation) {
        return format!(
            "The outcome of {} is unknown. Look at Blender before running first-task again; Semwright did not retry it.",
            step.map_or("the last action", |step| step.command)
        );
    }
    match error.code {
        ErrorCode::Unavailable | ErrorCode::NotFound
            if step.is_none_or(|step| step.label == "status") =>
        {
            "The Blender add-on is not reachable. Install it with `semwright blender install-addon`, start Blender with `semwright blender launch`, wait until it has opened, then run first-task again.".into()
        }
        ErrorCode::PolicyDenied | ErrorCode::PermissionDenied => format!(
            "The broker policy does not allow this Blender command. Run `semwright blender setup --workspace <dir>`, then restart the broker ({broker})."
        ),
        ErrorCode::ConsentRequired => format!(
            "This action needs your approval, and the broker could not ask you or you did not approve it. Start the broker with its approval window ({broker}), run first-task again and answer there."
        ),
        ErrorCode::Unsupported => "The running add-on does not support this command. Run `semwright blender install-addon --force` and restart Blender.".into(),
        ErrorCode::Conflict => "Resolve the conflict described above in Blender, then run first-task again.".into(),
        _ => "Check `semwright doctor` and the Blender window, then run first-task again.".into(),
    }
}

fn error_view(error: &Error) -> Value {
    json!({
        "code": error.code,
        "message": error.message,
        "outcome_known": error.outcome_known,
    })
}

pub(crate) async fn run_first_task<B: BrokerCall>(
    broker: &mut B,
    workspace: &Path,
    broker_config: Option<&Path>,
    machine: bool,
) -> (Value, i32) {
    let mut run = TaskRun {
        machine,
        steps: vec![],
        current: None,
    };
    run.print(&format!(
        "Semwright first Blender task in {}",
        escape_terminal_text(&workspace.display().to_string())
    ));
    let outcome = first_task_flow(&mut run, broker, workspace).await;
    let mut report = json!({
        "schema_version": 1,
        "task": POLICY_PRESET,
        "workspace": workspace,
        "object": FIRST_TASK_OBJECT,
        "material": FIRST_TASK_MATERIAL,
        "retried": false,
    });
    let code = match outcome {
        Ok(verification) => {
            let verified = all_checks_pass(&verification);
            report["ok"] = json!(verified);
            report["verified"] = json!(verified);
            report["verification"] = verification;
            if verified {
                0
            } else {
                report["remediation"] = json!(
                    "The saved file did not match what was written. Inspect the scene and the saved copy in Blender; first-task changed nothing after saving."
                );
                1
            }
        }
        Err(error) => {
            let step = run.current;
            let known = !step.is_some_and(|step| step.mutation) || error.outcome_known;
            if let Some(step) = step {
                run.record(
                    step,
                    if known { "failed" } else { "outcome unknown" },
                    error_view(&error),
                );
            }
            report["ok"] = json!(false);
            report["verified"] = json!(false);
            report["failed_step"] = json!(step.map(|step| step.label));
            report["error"] = error_view(&error);
            report["outcome_known"] = json!(known);
            report["remediation"] = json!(remediation(&error, step, broker_config));
            error.exit_code()
        }
    };
    report["steps"] = json!(run.steps);
    (report, code)
}

pub fn print_first_task(value: &Value, machine: bool) -> Result<()> {
    if machine {
        return print_result(value, true);
    }
    if let Some(plan) = value["plan"].as_array() {
        println!(
            "first-task plan for {} (saves a new copy as {}):",
            text_at(value, "/workspace"),
            text_at(value, "/file")
        );
        for (index, step) in plan.iter().enumerate() {
            println!(
                "  [{:>2}] {:<44} {}",
                index + 1,
                text_at(step, "/description"),
                text_at(step, "/command")
            );
        }
        println!("Nothing was sent to the broker.");
        return Ok(());
    }
    println!();
    if value["ok"] == true {
        println!(
            "✓ {FIRST_TASK_OBJECT} with {FIRST_TASK_MATERIAL} was saved to {} and verified by inspecting the saved file.",
            text_at(value, "/verification/saved_file/path")
        );
        return Ok(());
    }
    if let Some(checks) = value["verification"].as_object() {
        println!("✗ Verification failed:");
        for (name, check) in checks {
            if check["ok"] == true {
                continue;
            }
            if check.get("expected").is_some() {
                println!(
                    "    {name}: expected {}, found {}",
                    escape_terminal_text(&check["expected"].to_string()),
                    escape_terminal_text(&check["actual"].to_string())
                );
            } else {
                println!(
                    "    {name}: failed {}",
                    escape_terminal_text(&check.to_string())
                );
            }
        }
    } else {
        println!(
            "✗ Stopped at `{}`: {}",
            text_at(value, "/failed_step"),
            text_at(value, "/error/message")
        );
        if value["outcome_known"] == false {
            println!("  The outcome of that action is unknown and it was not retried.");
        }
    }
    println!("  What to do: {}", text_at(value, "/remediation"));
    Ok(())
}

/// `semwright blender first-task` with a broker connection (or the error from connecting).
pub async fn first_task(
    connected: Result<ipc::Client>,
    workspace: Option<&Path>,
    broker_config: Option<&Path>,
    machine: bool,
) -> Result<i32> {
    let workspace = resolve_workspace(workspace)?;
    let (report, code) = match connected {
        Ok(mut client) => run_first_task(&mut client, &workspace, broker_config, machine).await,
        Err(error) => {
            let broker = match broker_config {
                Some(config) => format!(
                    "semwrightd --config \"{}\" --approval-dialog",
                    config.display()
                ),
                None => "semwrightd --config <daemon.toml> --approval-dialog".into(),
            };
            let report = json!({
                "schema_version": 1,
                "task": POLICY_PRESET,
                "workspace": workspace,
                "ok": false,
                "verified": false,
                "failed_step": "connect-broker",
                "error": error_view(&error),
                "outcome_known": true,
                "retried": false,
                "remediation": format!("The Semwright broker is not running. Start it in a terminal ({broker}), then run first-task again."),
                "steps": [],
            });
            (report, error.exit_code())
        }
    };
    print_first_task(&report, machine)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLENDER_42: &str = "Blender 4.2.3 LTS\n\tbuild date: 2024-10-14\n\tbuild time: 23:51:24\n\tbuild commit date: 2024-10-14\n\tbuild commit time: 12:33\n\tbuild hash: 2b18cad88b13\n\tbuild branch: blender-v4.2-release\n\tbuild platform: Windows\n\tbuild type: Release\n";
    const BLENDER_45: &str = "Color management: using fallback mode for management\nBlender 4.5.1 LTS\n\tbuild date: 2025-07-29\n\tbuild hash: b0a72b245dcf\n\tbuild branch: blender-v4.5-release\n\tbuild platform: Linux\n";
    const BLENDER_52: &str = "Blender 5.2.0 Alpha\n\tbuild date: 2026-11-30\n\tbuild hash: 0123456789ab\n\tbuild platform: Darwin\n";

    fn version(major: u32, minor: u32, patch: u32) -> Option<BlenderVersion> {
        Some(BlenderVersion {
            major,
            minor,
            patch,
            label: None,
        })
    }

    fn found(path: &str, version: Option<BlenderVersion>) -> Installation {
        Installation {
            path: PathBuf::from(path),
            source: "path",
            version,
            error: None,
        }
    }

    #[test]
    fn a_workspace_never_opens_a_folder_reserved_for_a_driver() {
        let temp = tempfile::tempdir().unwrap();
        let base = plain_path(&temp.path().canonicalize().unwrap());
        let (config_dir, game) = (base.join("owner"), base.join("games").join("game"));
        std::fs::create_dir(&config_dir).unwrap();
        std::fs::create_dir_all(&game).unwrap();
        let config = config_dir.join("daemon.toml");
        let write = |other: Option<&Path>| {
            let mut table = toml::Table::new();
            let grant = |name: &str, path: &Path| semwright_policy::FilesystemGrant {
                name: name.into(),
                path: path.to_path_buf(),
                read: true,
                write: true,
            };
            let policy = semwright_policy::PolicyConfig {
                driver_only: ["connected".to_owned()].into(),
                filesystem: std::iter::once(grant("connected", &game))
                    .chain(other.map(|path| grant("other", path)))
                    .collect(),
                ..Default::default()
            };
            table.insert("policy".into(), toml::Value::try_from(policy).unwrap());
            let _ = std::fs::remove_file(&config);
            write_new_file(&config, table.to_string().as_bytes()).unwrap();
            table.to_string()
        };
        let text = write(None);
        for workspace in [
            base.join("games"),
            game.clone(),
            game.join("models"),
            game.join("new").join("models"),
        ] {
            for dry_run in [true, false] {
                let existed = workspace.exists();
                let error = setup(&workspace, &config_dir, dry_run).unwrap_err();
                assert_eq!(error.code, ErrorCode::PolicyDenied);
                for part in [
                    workspace.to_str().unwrap(),
                    game.to_str().unwrap(),
                    "\"connected\"",
                    "--workspace",
                ] {
                    assert!(error.message.contains(part), "{}", error.message);
                }
                // Nothing was written.
                assert_eq!(workspace.exists(), existed);
                assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
                assert_eq!(std::fs::read_dir(&config_dir).unwrap().count(), 1);
            }
        }
        // A folder beside the game is fine, also when its name starts the same.
        let beside = base.join("games").join("game-models");
        let planned = setup(&beside, &config_dir, true).unwrap();
        assert_eq!(planned["broker_config"]["status"], "would-update");
        // A grant that was already wrong is named instead of the workspace.
        write(Some(&base.join("games")));
        let error = setup(&beside, &config_dir, true).unwrap_err();
        assert!(error.message.contains("\"other\""), "{}", error.message);
        assert!(!beside.exists());
    }

    #[test]
    fn version_output_parses_42_45_and_52_samples() {
        let v42 = parse_version_output(BLENDER_42).unwrap();
        assert_eq!((v42.major, v42.minor, v42.patch), (4, 2, 3));
        assert_eq!(v42.label.as_deref(), Some("LTS"));
        assert!(v42.supported());

        let v45 = parse_version_output(BLENDER_45).unwrap();
        assert_eq!(v45.text(), "4.5.1");
        assert_eq!(v45.series().to_string(), "4.5");
        assert!(v45.supported());

        let v52 = parse_version_output(BLENDER_52).unwrap();
        assert_eq!(v52.text(), "5.2.0");
        assert_eq!(v52.label.as_deref(), Some("Alpha"));
        assert!(v52.supported());
    }

    #[test]
    fn version_output_rejects_noise_and_marks_old_series_unsupported() {
        assert!(parse_version_output("").is_none());
        assert!(parse_version_output("Blender\nsomething else").is_none());
        assert!(parse_version_output("Blender x.y.z").is_none());
        assert!(parse_version_output("Blender 4.2.3.1").is_none());
        let short = parse_version_output("Blender 4.2").unwrap();
        assert_eq!(short.text(), "4.2.0");
        assert!(short.label.is_none());
        let old = parse_version_output("Blender 3.6.5 LTS\n").unwrap();
        assert!(!old.supported());
        assert!(!parse_version_output("Blender 4.1.1\n").unwrap().supported());
    }

    #[test]
    fn newest_supported_installation_is_selected() {
        let list = vec![
            found("/a", version(4, 2, 3)),
            found("/b", None),
            found("/c", version(5, 2, 0)),
            found("/d", version(3, 6, 5)),
            found("/e", version(5, 2, 0)),
        ];
        assert_eq!(select_newest(&list), Some(2));
        // A certified series beats a newer uncertified one; among certified, newest wins.
        let list = vec![
            found("/alpha", version(6, 0, 0)),
            found("/lts", version(4, 5, 17)),
            found("/current", version(5, 3, 1)),
            found("/old-current", version(5, 3, 0)),
        ];
        assert_eq!(select_newest(&list), Some(2));
        assert!(version(5, 3, 1).unwrap().certified());
        assert!(version(4, 5, 17).unwrap().certified());
        assert!(!version(5, 2, 5).unwrap().certified());
        assert_eq!(
            select_newest(&[found("/old", version(3, 6, 0)), found("/x", None)]),
            None
        );
    }

    #[test]
    fn series_flag_parses_major_minor_only() {
        assert_eq!(parse_series("4.2"), Ok(Series { major: 4, minor: 2 }));
        assert!(parse_series("4").is_err());
        assert!(parse_series("4.2.1").is_err());
        assert!(parse_series("a.b").is_err());
    }

    fn env() -> UserEnv {
        UserEnv {
            home: Some(PathBuf::from("/home/user")),
            ..UserEnv::default()
        }
    }

    #[test]
    fn addon_root_resolves_per_os() {
        let series = Series { major: 4, minor: 5 };
        let windows = UserEnv {
            appdata: Some(PathBuf::from(r"C:\Users\user\AppData\Roaming")),
            ..UserEnv::default()
        };
        assert_eq!(
            addon_root(HostOs::Windows, &windows, series, false).unwrap(),
            join_all(
                PathBuf::from(r"C:\Users\user\AppData\Roaming"),
                &["Blender Foundation", "Blender", "4.5", "scripts", "addons"]
            )
        );
        assert_eq!(
            addon_root(HostOs::MacOs, &env(), series, false).unwrap(),
            join_all(
                PathBuf::from("/home/user"),
                &[
                    "Library",
                    "Application Support",
                    "Blender",
                    "4.5",
                    "scripts",
                    "addons"
                ]
            )
        );
        assert_eq!(
            addon_root(HostOs::Linux, &env(), series, false).unwrap(),
            join_all(
                PathBuf::from("/home/user"),
                &[".config", "blender", "4.5", "scripts", "addons"]
            )
        );
        let xdg = UserEnv {
            xdg_config_home: Some(PathBuf::from("/xdg/config")),
            ..env()
        };
        assert_eq!(
            addon_root(HostOs::Linux, &xdg, series, false).unwrap(),
            join_all(
                PathBuf::from("/xdg/config"),
                &["blender", "4.5", "scripts", "addons"]
            )
        );
        assert_eq!(
            addon_root(HostOs::Linux, &env(), series, true).unwrap(),
            join_all(
                PathBuf::from("/home/user"),
                &[
                    ".var",
                    "app",
                    "org.blender.Blender",
                    "config",
                    "blender",
                    "4.5",
                    "scripts",
                    "addons"
                ]
            )
        );
    }

    #[test]
    fn blender_user_scripts_overrides_and_relative_values_are_rejected() {
        let series = Series { major: 4, minor: 2 };
        let custom = UserEnv {
            blender_user_scripts: Some(PathBuf::from("/srv/scripts")),
            ..env()
        };
        for os in [HostOs::MacOs, HostOs::Linux] {
            assert_eq!(
                addon_root(os, &custom, series, false).unwrap(),
                PathBuf::from("/srv/scripts").join("addons")
            );
        }
        let relative = UserEnv {
            blender_user_scripts: Some(PathBuf::from("scripts")),
            ..env()
        };
        assert!(addon_root(HostOs::Linux, &relative, series, false).is_err());
        assert!(addon_root(HostOs::Windows, &UserEnv::default(), series, false).is_err());
        let relative_appdata = UserEnv {
            appdata: Some(PathBuf::from("Roaming")),
            ..UserEnv::default()
        };
        assert!(addon_root(HostOs::Windows, &relative_appdata, series, false).is_err());
    }

    #[test]
    fn endpoint_directory_follows_the_bridge_spec() {
        let windows = UserEnv {
            local_appdata: Some(PathBuf::from(r"C:\Users\user\AppData\Local")),
            ..UserEnv::default()
        };
        assert_eq!(
            endpoint_directory(HostOs::Windows, &windows).unwrap(),
            join_all(
                PathBuf::from(r"C:\Users\user\AppData\Local"),
                &["Semwright", "blender"]
            )
        );
        assert_eq!(
            endpoint_directory(HostOs::MacOs, &env()).unwrap(),
            join_all(
                PathBuf::from("/home/user"),
                &["Library", "Application Support", "Semwright", "blender"]
            )
        );
        assert_eq!(
            endpoint_directory(HostOs::Linux, &env()).unwrap(),
            join_all(
                PathBuf::from("/home/user"),
                &[".local", "state", "semwright", "blender"]
            )
        );
        let state = UserEnv {
            xdg_state_home: Some(PathBuf::from("/xdg/state")),
            ..env()
        };
        assert_eq!(
            endpoint_directory(HostOs::Linux, &state).unwrap(),
            join_all(PathBuf::from("/xdg/state"), &["semwright", "blender"])
        );
        let overridden = UserEnv {
            endpoint_dir: Some(PathBuf::from("/tmp/endpoint")),
            ..env()
        };
        assert_eq!(
            endpoint_directory(HostOs::Linux, &overridden).unwrap(),
            PathBuf::from("/tmp/endpoint")
        );
    }

    #[test]
    fn verbatim_windows_paths_become_plain() {
        assert_eq!(
            plain_path(Path::new(r"\\?\C:\Projects\scene")),
            PathBuf::from(r"C:\Projects\scene")
        );
        assert_eq!(
            plain_path(Path::new(r"\\?\UNC\server\share\scene")),
            PathBuf::from(r"\\server\share\scene")
        );
        assert_eq!(
            plain_path(Path::new("/home/user/scene")),
            PathBuf::from("/home/user/scene")
        );
        assert!(looks_absolute(HostOs::Windows, Path::new(r"D:\work")));
        assert!(!looks_absolute(HostOs::Windows, Path::new("/work")));
        assert!(looks_absolute(HostOs::Linux, Path::new("/work")));
        assert!(!looks_absolute(HostOs::Linux, Path::new(r"D:\work")));
    }

    /// An absolute project folder in this host's syntax (the policy validates grant roots).
    fn project(name: &str) -> String {
        if cfg!(windows) {
            format!(r"C:\projects\{name}")
        } else {
            format!("/projects/{name}")
        }
    }

    #[test]
    fn config_merge_is_idempotent_and_creates_a_valid_policy() {
        let first = merge_broker_config(None, &project("scene"))
            .unwrap()
            .unwrap();
        assert!(first.contains(PRESET_MARKER));
        assert!(validate_policy(&first).is_ok());
        assert_eq!(
            merge_broker_config(Some(first.as_str()), &project("scene")).unwrap(),
            None
        );
        let parsed: PolicyOnly = toml::from_str(&first).unwrap();
        assert!(parsed.policy.allow.contains("blender.observe"));
        assert!(parsed.policy.allow.contains("blender.modify"));
        assert_eq!(parsed.policy.filesystem.len(), 1);
        assert_eq!(parsed.policy.filesystem[0].name, WORKSPACE_GRANT);
        assert!(parsed.policy.filesystem[0].read && parsed.policy.filesystem[0].write);
    }

    #[test]
    fn config_merge_preserves_other_settings_and_moves_the_grant() {
        let existing = format!(
            "# Generated by `semwright setup`. Owner-controlled; agents cannot expand this policy.\nblender_socket = \"/run/user/1000/custom.sock\"\nplugin_network = false\n\n[policy]\nprofile = \"desktop\"\nallow = [\"app.launch\", \"blender.observe\"]\nconfirm_mutations = true\n\n[[policy.filesystem]]\nname = \"docs\"\npath = {}\nread = true\n",
            toml::Value::String(project("docs"))
        );
        let merged = merge_broker_config(Some(&existing), &project("scene"))
            .unwrap()
            .unwrap();
        assert!(merged.starts_with("# Generated by `semwright setup`."));
        let table: toml::Table = merged.parse().unwrap();
        assert_eq!(
            table.get("blender_socket").and_then(toml::Value::as_str),
            Some("/run/user/1000/custom.sock")
        );
        assert_eq!(
            table.get("plugin_network").and_then(toml::Value::as_bool),
            Some(false)
        );
        let parsed: PolicyOnly = toml::from_str(&merged).unwrap();
        assert_eq!(parsed.policy.profile, semwright_policy::Profile::Desktop);
        assert!(parsed.policy.confirm_mutations);
        assert_eq!(parsed.policy.allow.len(), 3);
        assert_eq!(parsed.policy.filesystem.len(), 2);
        assert_eq!(parsed.policy.filesystem[0].name, "docs");
        assert!(!parsed.policy.filesystem[0].write);

        // Same workspace again: nothing to do. A new workspace replaces only our grant.
        assert_eq!(
            merge_broker_config(Some(merged.as_str()), &project("scene")).unwrap(),
            None
        );
        let moved = merge_broker_config(Some(merged.as_str()), &project("other"))
            .unwrap()
            .unwrap();
        let parsed: PolicyOnly = toml::from_str(&moved).unwrap();
        assert_eq!(parsed.policy.filesystem.len(), 2);
        assert_eq!(
            parsed.policy.filesystem[1].path,
            PathBuf::from(project("other"))
        );
        assert_eq!(moved.matches(PRESET_MARKER).count(), 1);
    }

    #[test]
    fn config_merge_refuses_invalid_toml_and_wrong_shapes() {
        assert!(merge_broker_config(Some("[policy"), "/p").is_err());
        assert!(merge_broker_config(Some("policy = 1"), "/p").is_err());
        assert!(merge_broker_config(Some("[policy]\nallow = \"x\""), "/p").is_err());
        assert!(merge_broker_config(Some("[policy]\nallow = [\"shell.exec\"]"), "/p").is_err());
    }

    #[test]
    fn addon_install_is_idempotent_and_never_overwrites_silently() {
        let root = tempfile::tempdir().unwrap();
        let addons = root.path().join("scripts").join("addons");
        let planned = install_addon_at(&addons, false, true).unwrap();
        assert_eq!(planned["status"], "would-install");
        assert!(!addons.exists());

        assert_eq!(
            install_addon_at(&addons, false, false).unwrap()["status"],
            "installed"
        );
        let target = addons.join(ADDON_MODULE);
        for (name, content) in ADDON_FILES {
            assert_eq!(
                std::fs::read_to_string(target.join(name)).unwrap(),
                *content
            );
        }
        std::fs::create_dir(target.join("__pycache__")).unwrap();
        assert_eq!(
            install_addon_at(&addons, false, false).unwrap()["status"],
            "unchanged"
        );

        std::fs::write(target.join("extra.py"), "print('other')\n").unwrap();
        assert!(install_addon_at(&addons, false, false).is_err());
        assert!(remove_addon_at(&addons, false, false).is_err());
        let replaced = install_addon_at(&addons, true, false).unwrap();
        assert_eq!(replaced["status"], "replaced");
        let backup = PathBuf::from(replaced["backup"].as_str().unwrap());
        assert!(backup.join("extra.py").is_file());
        assert_eq!(compare_installed(&target).unwrap(), Existing::Identical);

        assert_eq!(
            remove_addon_at(&addons, false, true).unwrap()["status"],
            "would-remove"
        );
        assert!(target.is_dir());
        assert_eq!(
            remove_addon_at(&addons, false, false).unwrap()["status"],
            "removed"
        );
        assert!(!target.exists());
        assert_eq!(
            remove_addon_at(&addons, false, false).unwrap()["status"],
            "absent"
        );
    }

    #[test]
    fn embedded_addon_lists_every_package_file() {
        let package = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../adapters/blender")
            .join(ADDON_MODULE);
        let mut on_disk = std::fs::read_dir(&package)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                [".py", ".json", ".toml"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
                    .then_some(name)
            })
            .collect::<Vec<_>>();
        on_disk.sort();
        let mut embedded = ADDON_FILES
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<Vec<_>>();
        embedded.sort();
        assert_eq!(on_disk, embedded);
    }

    #[test]
    fn launch_enables_only_the_semwright_addon_for_the_session() {
        assert_eq!(
            launch_arguments(None),
            vec![OsString::from("--addons"), OsString::from(ADDON_MODULE)]
        );
        let args = launch_arguments(Some(Path::new("/w/scene.blend")));
        assert_eq!(args.len(), 3);
        assert_eq!(args[2], OsString::from("/w/scene.blend"));
    }

    /// In-memory stand-in for the broker plus add-on. `save`/`open` copy the scene to and
    /// from a "file", and the file is also written to disk for the size check.
    #[derive(Default, Clone)]
    struct Scene {
        objects: serde_json::Map<String, Value>,
        materials: serde_json::Map<String, Value>,
    }
    struct FakeBroker {
        workspace: PathBuf,
        current: Scene,
        saved: Option<Scene>,
        calls: Vec<String>,
        lose: Option<&'static str>,
    }
    impl FakeBroker {
        fn new(workspace: &Path) -> Self {
            Self {
                workspace: workspace.to_path_buf(),
                current: Scene::default(),
                saved: None,
                calls: vec![],
                lose: None,
            }
        }
        fn reply(&mut self, command: &str, args: &Value) -> std::result::Result<Value, Error> {
            let name = args["name"].as_str().unwrap_or_default().to_owned();
            match command {
                "blender.status" => Ok(json!({"connected": true, "version": [4, 5, 1]})),
                "blender.file.save_new" => {
                    let path = self.workspace.join(args["path"].as_str().unwrap());
                    if path.exists() {
                        return Err(Error::new(ErrorCode::Conflict, "exists"));
                    }
                    std::fs::write(&path, b"BLENDER").unwrap();
                    self.saved = Some(self.current.clone());
                    Ok(json!({"path": args["path"], "bytes": 7, "sha256": "ab"}))
                }
                "blender.file.inspect" => {
                    let saved = self
                        .saved
                        .clone()
                        .ok_or_else(|| Error::new(ErrorCode::NotFound, "missing"))?;
                    Ok(json!({
                        "path": args["path"],
                        "sha256": "ab",
                        "objects": saved.objects.keys().cloned().collect::<Vec<_>>(),
                        "materials": saved.materials.keys().cloned().collect::<Vec<_>>(),
                    }))
                }
                "blender.object.get" => self
                    .current
                    .objects
                    .get(&name)
                    .map(|object| json!({"object": object}))
                    .ok_or_else(|| Error::new(ErrorCode::NotFound, "missing").uncertain()),
                "blender.object.create" => {
                    let object = json!({"name": name, "type": "MESH", "location": [0.0, 0.0, 0.0], "rotation": [0.0, 0.0, 0.0], "scale": [1.0, 1.0, 1.0]});
                    self.current.objects.insert(name, object);
                    Ok(json!({"changed": true}))
                }
                "blender.object.transform" => {
                    let object = self.current.objects.get_mut(&name).unwrap();
                    for field in ["location", "rotation", "scale"] {
                        // Blender keeps 32-bit floats.
                        let value = numbers(args.get(field))
                            .unwrap()
                            .iter()
                            .map(|v| f64::from(*v as f32))
                            .collect::<Vec<_>>();
                        object[field] = json!(value);
                    }
                    Ok(json!({"changed": true}))
                }
                "blender.material.list" => Ok(json!({
                    "materials": self.current.materials.values().cloned().collect::<Vec<_>>()
                })),
                "blender.material.create" => {
                    self.current.materials.insert(
                        name.clone(),
                        json!({"name": name, "color": args["color"].clone()}),
                    );
                    Ok(json!({"changed": true}))
                }
                "blender.material.assign" => {
                    let object = args["object"].as_str().unwrap_or_default();
                    let material = args["material"].clone();
                    if let Some(object) = self.current.objects.get_mut(object) {
                        object["materials"] = json!([material]);
                    }
                    Ok(json!({"changed": true}))
                }
                _ => Err(Error::new(ErrorCode::Unsupported, "unknown")),
            }
        }
    }
    impl BrokerCall for FakeBroker {
        async fn call(&mut self, command: &str, args: Value) -> Result<Envelope> {
            self.calls.push(command.to_owned());
            if self.lose == Some(command) {
                return Err(Error::new(ErrorCode::Timeout, "connection lost"));
            }
            let result = self.reply(command, &args);
            Ok(Envelope::finish(
                unique_id(),
                command.into(),
                "blender".into(),
                Duration::from_millis(1),
                false,
                result,
            ))
        }
    }

    #[tokio::test]
    async fn first_task_edits_saves_a_new_copy_and_verifies_without_approval() {
        let workspace = tempfile::tempdir().unwrap();
        let mut broker = FakeBroker::new(workspace.path());
        let (report, code) = run_first_task(&mut broker, workspace.path(), None, true).await;
        assert_eq!(code, 0, "{report}");
        assert_eq!(report["ok"], true);
        assert_eq!(report["verification"]["location"]["ok"], true);
        assert_eq!(report["verification"]["material"]["ok"], true);
        assert_eq!(report["verification"]["material_slot"]["ok"], true);
        assert_eq!(report["verification"]["saved_file"]["ok"], true);
        assert_eq!(
            broker.calls,
            [
                "blender.status",
                "blender.object.get",
                "blender.object.create",
                "blender.object.transform",
                "blender.material.list",
                "blender.material.create",
                "blender.material.assign",
                "blender.file.save_new",
                "blender.object.get",
                "blender.material.list",
                "blender.file.inspect",
            ]
        );
        // No step may need interactive consent; open/save over existing files are never used.
        assert!(
            !broker
                .calls
                .iter()
                .any(|call| call == "blender.file.open" || call == "blender.file.save")
        );

        // A second run reuses the object and material and writes the next free file name.
        broker.calls.clear();
        let (report, code) = run_first_task(&mut broker, workspace.path(), None, true).await;
        assert_eq!(code, 0, "{report}");
        assert!(workspace.path().join(FIRST_TASK_FILE).is_file());
        assert!(
            workspace
                .path()
                .join("semwright-first-task-2.blend")
                .is_file()
        );
        assert!(
            !broker
                .calls
                .iter()
                .any(|call| call == "blender.object.create")
        );
        assert!(
            !broker
                .calls
                .iter()
                .any(|call| call == "blender.material.create")
        );
    }

    #[tokio::test]
    async fn uncertain_mutation_stops_without_retry() {
        let workspace = tempfile::tempdir().unwrap();
        let mut broker = FakeBroker::new(workspace.path());
        broker.lose = Some("blender.object.create");
        let (report, code) = run_first_task(&mut broker, workspace.path(), None, true).await;
        assert_ne!(code, 0);
        assert_eq!(report["ok"], false);
        assert_eq!(report["failed_step"], "create-object");
        assert_eq!(report["outcome_known"], false);
        assert_eq!(report["retried"], false);
        assert_eq!(
            broker
                .calls
                .iter()
                .filter(|call| *call == "blender.object.create")
                .count(),
            1
        );
        assert_eq!(
            broker.calls.last().map(String::as_str),
            Some("blender.object.create")
        );
    }

    #[tokio::test]
    async fn unreachable_addon_reports_actionable_remediation() {
        let workspace = tempfile::tempdir().unwrap();
        let mut broker = FakeBroker::new(workspace.path());
        broker.lose = Some("blender.status");
        let (report, _) = run_first_task(&mut broker, workspace.path(), None, true).await;
        assert_eq!(report["failed_step"], "status");
        assert_eq!(report["outcome_known"], true);
        assert!(
            report["remediation"]
                .as_str()
                .unwrap()
                .contains("semwright")
        );
    }
}
