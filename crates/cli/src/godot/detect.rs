//! Find the Godot editors on this computer. No build is pinned: every editor found is listed
//! with its version, and the owner can always name one with `--godot`.
use crate::blender::{
    HostOs, UserEnv, is_executable_file, looks_absolute, plain_path, sorted_children,
};
pub use crate::blender::{Series, parse_series};
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Oldest Godot series the add-on loads and connects in.
pub const MIN_SUPPORTED: Series = Series { major: 4, minor: 4 };
/// Godot releases verified end to end. Other supported releases work but are not certified.
pub const CERTIFIED: [(u32, u32, u32); 2] = [(4, 7, 2), (4, 8, 0)];
const VERSION_TIMEOUT: Duration = Duration::from_secs(20);
/// Windows may have to fetch a certificate.
const SIGNATURE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_VERSION_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GodotVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    /// `stable`, `rc1`, `beta3`...
    pub status: String,
    /// The .NET edition, the only one that opens C# projects.
    pub dotnet: bool,
}

impl GodotVersion {
    pub fn series(&self) -> Series {
        Series {
            major: self.major,
            minor: self.minor,
        }
    }
    pub fn supported(&self) -> bool {
        self.series() >= MIN_SUPPORTED && self.major == MIN_SUPPORTED.major
    }
    pub fn certified(&self) -> bool {
        self.stable() && !self.dotnet && CERTIFIED.contains(&self.number())
    }
    fn stable(&self) -> bool {
        self.status == "stable"
    }
    fn number(&self) -> (u32, u32, u32) {
        (self.major, self.minor, self.patch)
    }
    pub fn text(&self) -> String {
        let mut text = format!("{}.{}", self.major, self.minor);
        if self.patch > 0 {
            text += &format!(".{}", self.patch);
        }
        if !self.stable() {
            text += &format!("-{}", self.status);
        }
        if self.dotnet {
            text += " .NET";
        }
        text
    }
}

/// Read a version from its dot-separated parts: `4.7.2.stable.mono.official.ed1daf0bf`.
fn parse_parts<'a>(mut parts: impl Iterator<Item = &'a str>) -> Option<GodotVersion> {
    let number = |part: &str| {
        (part.len() <= 3 && !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let major = number(parts.next()?)?;
    let minor = number(parts.next()?)?;
    let mut next = parts.next()?;
    let patch = match number(next) {
        Some(patch) => {
            next = parts.next()?;
            patch
        }
        None => 0,
    };
    let known = ["stable", "rc", "beta", "alpha", "dev"];
    if next.len() > 16
        || !next.bytes().all(|b| b.is_ascii_alphanumeric())
        || !known.iter().any(|name| next.starts_with(name))
    {
        return None;
    }
    Some(GodotVersion {
        major,
        minor,
        patch,
        status: next.to_owned(),
        dotnet: parts.next() == Some("mono"),
    })
}

/// `godot --version` prints one line such as `4.7.2.stable.official.ed1daf0bf`, sometimes after
/// warnings from the graphics or audio libraries.
pub fn parse_version_output(text: &str) -> Option<GodotVersion> {
    text.lines()
        .find_map(|line| parse_parts(line.trim().split('.')))
}

/// Official downloads carry the version in the file name: `Godot_v4.7.2-stable_mono_win64.exe`.
pub fn version_from_file_name(path: &Path) -> Option<GodotVersion> {
    let name = path.file_name()?.to_str()?;
    let rest = name
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("godot_v"))
        .and_then(|_| name.get(7..))?;
    parse_parts(rest.split(['.', '-', '_']))
}

/// Editors from a downloads folder are listed but never started without the owner's word: any
/// website can put a file with that name there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Explicit,
    Path,
    Steam,
    Flatpak,
    Folder,
    Downloads,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Explicit => "chosen with --godot",
            Self::Path => "PATH",
            Self::Steam => "Steam",
            Self::Flatpak => "Flatpak",
            Self::Folder => "installed folder",
            Self::Downloads => "downloads folder",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Installation {
    pub path: PathBuf,
    pub source: Source,
    pub version: Option<GodotVersion>,
}

impl Installation {
    pub fn view(&self) -> Value {
        let version = self.version.as_ref();
        json!({
            "path": self.path,
            "source": self.source.label(),
            "version": version.map(GodotVersion::text),
            "dotnet": version.map(|version| version.dotnet),
            "supported": version.is_some_and(GodotVersion::supported),
            "certified": version.is_some_and(GodotVersion::certified),
        })
    }
}

/// What a project asks of the editor.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wanted {
    pub series: Option<Series>,
    pub dotnet: bool,
}

/// The editor that fits a project best: one of the project's own series first, so that opening it
/// does not upgrade the project; then a certified one; then the newest. A C# project needs the
/// .NET edition; any other prefers the standard one.
pub fn choose(installations: &[Installation], wanted: Wanted) -> Option<&Installation> {
    installations
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let version = item.version.as_ref()?;
            let fits = version.supported() && (version.dotnet || !wanted.dotnet);
            fits.then(|| {
                let rank = (
                    wanted
                        .series
                        .is_some_and(|series| series == version.series()),
                    version.dotnet == wanted.dotnet,
                    item.source != Source::Downloads,
                    version.stable(),
                    version.certified(),
                    version.number(),
                    std::cmp::Reverse(index),
                );
                (rank, item)
            })
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, item)| item)
}

fn is_editor_name(os: HostOs, path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if !name.starts_with("godot") || name.contains("template") {
        return false;
    }
    match os {
        HostOs::Windows => name.ends_with(".exe") && !name.ends_with("console.exe"),
        _ => {
            let extension = name.rsplit_once('.').map(|(_, extension)| extension);
            extension.is_none_or(|extension| {
                ["x86_64", "arm64", "x86_32", "64"].contains(&extension)
                    || extension.bytes().all(|b| b.is_ascii_digit())
            })
        }
    }
}

/// Editors directly in `folder`, and in its subfolders named after Godot.
fn editors_in(os: HostOs, folder: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    for child in sorted_children(folder) {
        let named = child
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_ascii_lowercase().starts_with("godot"));
        if named && child.is_dir() {
            if depth > 0 {
                editors_in(os, &child, depth - 1, out);
            }
        } else if is_editor_name(os, &child) {
            out.push(child);
        }
    }
}

fn candidates(os: HostOs, env: &UserEnv) -> Vec<(PathBuf, Source)> {
    let mut out = Vec::new();
    let mut folders: Vec<(PathBuf, Source)> = Vec::new();
    let home = env.home.clone().filter(|home| looks_absolute(os, home));
    let name = if os == HostOs::Windows {
        "godot.exe"
    } else {
        "godot"
    };
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            if looks_absolute(os, &directory) {
                for name in [name, "godot4", "godot4.exe", "godot-mono"] {
                    out.push((directory.join(name), Source::Path));
                }
            }
        }
    }
    match os {
        HostOs::Windows => {
            for name in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
                let root = std::env::var_os(name).map(PathBuf::from);
                if let Some(root) = root.filter(|root| looks_absolute(os, root)) {
                    folders.push((
                        root.join(r"Steam\steamapps\common\Godot Engine"),
                        Source::Steam,
                    ));
                    folders.push((root, Source::Folder));
                }
            }
            folders.push((PathBuf::from(r"C:\"), Source::Folder));
            if let Some(local) = env.local_appdata.clone().filter(|p| looks_absolute(os, p)) {
                for package in sorted_children(&local.join(r"Microsoft\WinGet\Packages")) {
                    let winget = package
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("GodotEngine."));
                    if winget {
                        folders.push((package, Source::Folder));
                    }
                }
                folders.push((local.join("Programs"), Source::Folder));
            }
            if let Some(home) = &home {
                for app in ["godot", "godot-mono"] {
                    folders.push((
                        home.join(r"scoop\apps").join(app).join("current"),
                        Source::Folder,
                    ));
                }
                folders.push((home.clone(), Source::Folder));
                folders.push((home.join("Desktop"), Source::Downloads));
                folders.push((home.join("Downloads"), Source::Downloads));
            }
        }
        HostOs::Linux | HostOs::MacOs => {
            let flatpak = "flatpak/exports/bin/org.godotengine.Godot";
            out.push((Path::new("/var/lib").join(flatpak), Source::Flatpak));
            folders.push((PathBuf::from("/opt"), Source::Folder));
            if let Some(home) = &home {
                out.push((home.join(".local/share").join(flatpak), Source::Flatpak));
                for steam in [".steam/steam", ".local/share/Steam"] {
                    folders.push((
                        home.join(steam).join("steamapps/common/Godot Engine"),
                        Source::Steam,
                    ));
                }
                for folder in [".local/bin", "Applications", "bin", ""] {
                    folders.push((home.join(folder), Source::Folder));
                }
                folders.push((home.join("Desktop"), Source::Downloads));
                folders.push((home.join("Downloads"), Source::Downloads));
            }
        }
    }
    for (folder, source) in folders {
        let mut found = Vec::new();
        editors_in(os, &folder, 2, &mut found);
        out.extend(found.into_iter().map(|path| (path, source)));
    }
    out
}

/// On Windows the editor is a windowed program that may print nothing; the console program that
/// ships beside it prints the same version.
fn console_sibling(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_str()?;
    let sibling = path.with_file_name(format!("{stem}_console.exe"));
    sibling.is_file().then_some(sibling)
}

async fn run_version(path: &Path) -> Option<GodotVersion> {
    let mut command = tokio::process::Command::new(path);
    command.arg("--version");
    let output = read_output(command, VERSION_TIMEOUT).await?;
    let bytes = &output[..output.len().min(MAX_VERSION_OUTPUT)];
    parse_version_output(&String::from_utf8_lossy(bytes))
}

async fn read_output(mut command: tokio::process::Command, limit: Duration) -> Option<Vec<u8>> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command.spawn().ok()?;
    let output = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    Some(output.stdout)
}

/// The PowerShell that is part of Windows.
pub fn windows_powershell() -> Option<PathBuf> {
    let system = std::env::var_os("SystemRoot").map(PathBuf::from)?;
    Some(system.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
}

/// Whether the driver sandbox will accept the signature of this Godot.
///
/// On Windows the sandbox verifies signatures without the network, and official Godot files do not
/// carry the certificate that issued theirs. One ordinary verification lets Windows fetch and keep
/// it. An unsigned program is accepted, because the sandbox pins its exact bytes.
pub async fn signature_accepted(path: &Path) -> bool {
    if !cfg!(target_os = "windows") {
        return true;
    }
    let Some(powershell) = windows_powershell() else {
        return false;
    };
    let mut command = tokio::process::Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg("(Get-AuthenticodeSignature -LiteralPath $env:SEMWRIGHT_GODOT_FILE).Status.ToString()")
        .env("SEMWRIGHT_GODOT_FILE", path)
        // Set by a newer PowerShell, it hides the modules of this one.
        .env_remove("PSModulePath");
    read_output(command, SIGNATURE_TIMEOUT)
        .await
        .is_some_and(|status| {
            matches!(
                String::from_utf8_lossy(&status).trim(),
                "Valid" | "NotSigned"
            )
        })
}

/// The version of one editor. A file in a downloads folder is not started to learn it.
pub async fn probe(path: &Path, source: Source) -> Option<GodotVersion> {
    if source == Source::Downloads {
        return version_from_file_name(path);
    }
    if let Some(console) = console_sibling(path)
        && let Some(version) = run_version(&console).await
    {
        return Some(version);
    }
    match run_version(path).await {
        Some(version) => Some(version),
        None => version_from_file_name(path),
    }
}

pub async fn detect(explicit: Option<&Path>) -> Result<Vec<Installation>> {
    let found = match explicit {
        Some(path) => {
            if !is_executable_file(path) {
                return Err(Error::invalid(format!(
                    "--godot is not an executable file: {}",
                    path.display()
                )));
            }
            vec![(std::path::absolute(path)?, Source::Explicit)]
        }
        None => candidates(HostOs::current(), &UserEnv::from_env()),
    };
    let mut seen = Vec::new();
    let mut installations = Vec::new();
    for (path, source) in found {
        if !is_executable_file(&path) {
            continue;
        }
        let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        let version = probe(&path, source).await;
        installations.push(Installation {
            path: plain_path(&path),
            source,
            version,
        });
    }
    Ok(installations)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> GodotVersion {
        parse_version_output(text).unwrap()
    }

    fn at(path: &str, text: &str, source: Source) -> Installation {
        Installation {
            path: path.into(),
            source,
            version: Some(version(text)),
        }
    }

    #[test]
    fn versions_are_read_from_output_and_file_names() {
        let release = version("warning: no audio\n4.7.2.stable.official.ed1daf0bf\n");
        assert_eq!(release.text(), "4.7.2");
        assert!(release.certified());
        assert!(version("4.8.stable.official.x").certified());
        let dotnet = version("4.6.stable.mono.official.89cea1439");
        assert_eq!(dotnet.text(), "4.6 .NET");
        assert!(dotnet.supported() && !dotnet.certified());
        assert_eq!(version("4.8.beta3.custom_build").text(), "4.8-beta3");
        assert!(!version("3.6.stable.official.x").supported());
        assert!(!version("5.0.stable.official.x").supported());
        assert_eq!(parse_version_output("Godot Engine v4.7"), None);

        let from = |name: &str| version_from_file_name(Path::new(name)).map(|v| v.text());
        assert_eq!(from("Godot_v4.7.2-stable_win64.exe").unwrap(), "4.7.2");
        assert_eq!(
            from("Godot_v4.4-stable_mono_win64.exe").unwrap(),
            "4.4 .NET"
        );
        assert_eq!(from("Godot_v4.6.1-rc1_linux.x86_64").unwrap(), "4.6.1-rc1");
        assert_eq!(from("godot"), None);
        assert_eq!(from("Godot_vé"), None);
    }

    #[test]
    fn the_editor_of_the_projects_own_series_wins() {
        let installed = [
            at("/a", "4.7.2.stable.official.x", Source::Path),
            at("/b", "4.6.1.stable.official.x", Source::Folder),
            at("/c", "4.6.2.stable.mono.official.x", Source::Folder),
            at("/d", "4.8.stable.official.x", Source::Folder),
            at("/e", "4.6.3.stable.official.x", Source::Downloads),
        ];
        let pick = |series: Option<&str>, dotnet| {
            choose(
                &installed,
                Wanted {
                    series: series.map(|text| parse_series(text).unwrap()),
                    dotnet,
                },
            )
            .map(|item| item.path.display().to_string())
        };
        assert_eq!(pick(None, false).unwrap(), "/d");
        assert_eq!(pick(Some("4.6"), false).unwrap(), "/b");
        assert_eq!(pick(Some("4.6"), true).unwrap(), "/c");
        assert_eq!(pick(Some("4.7"), false).unwrap(), "/a");
        assert_eq!(pick(Some("4.5"), true).unwrap(), "/c");
        assert!(
            choose(
                &installed[..1],
                Wanted {
                    series: None,
                    dotnet: true
                }
            )
            .is_none()
        );
    }

    #[test]
    fn only_editors_count_as_editors() {
        let windows = |name: &str| is_editor_name(HostOs::Windows, Path::new(name));
        assert!(windows("Godot_v4.7.2-stable_win64.exe"));
        assert!(windows("godot.windows.opt.tools.64.exe"));
        assert!(!windows("Godot_v4.7.2-stable_win64_console.exe"));
        assert!(!windows("godot.zip"));
        let linux = |name: &str| is_editor_name(HostOs::Linux, Path::new(name));
        assert!(linux("Godot_v4.7.2-stable_linux.x86_64"));
        assert!(linux("godot.x11.opt.tools.64"));
        assert!(linux("godot4"));
        assert!(!linux("Godot_v4.7.2-stable_linux.x86_64.zip"));
        assert!(!linux("godot.linuxbsd.template_release.x86_64"));
        assert!(!linux("notes"));
    }
}
