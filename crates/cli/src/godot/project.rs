//! What `semwright godot` changes inside a Godot project: the `addons/semwright` folder and one
//! entry in `project.godot`. Both can be undone exactly.
use super::detect::{Series, Wanted, parse_series};
use crate::blender::{plain_path, reject_link, timestamp};
use semwright_types::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};

const SETTINGS: &str = "project.godot";
const MAX_SETTINGS: u64 = 8 * 1024 * 1024;
const MAX_ADDON_FILES: usize = 1024;
const MAX_ADDON_FILE: u64 = 4 * 1024 * 1024;
const PLUGIN: &str = "res://addons/semwright/plugin.cfg";

macro_rules! addon {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../../../integrations/godot/addons/semwright/", $name)))),*]
    };
}
/// The add-on, embedded so that connecting never downloads anything. Keep this list equal to the
/// files of `integrations/godot/addons/semwright/`.
pub const ADDON_FILES: &[(&str, &str)] = addon![
    "ops/adoption_ops.gd",
    "ops/animation_graph_ops.gd",
    "ops/animation_ops.gd",
    "ops/animation_tree_ops.gd",
    "ops/api_ops.gd",
    "ops/asset_ops.gd",
    "ops/audio_ops.gd",
    "ops/editor_ops.gd",
    "ops/export_preset_ops.gd",
    "ops/gridmap_ops.gd",
    "ops/localization_ops.gd",
    "ops/lost_settings_ops.gd",
    "ops/multiplayer_ops.gd",
    "ops/navigation_ops.gd",
    "ops/pairing.gd",
    "ops/particles_ops.gd",
    "ops/path_ops.gd",
    "ops/persistence_ops.gd",
    "ops/physics_ops.gd",
    "ops/project_ops.gd",
    "ops/project_semantics_ops.gd",
    "ops/readback_ops.gd",
    "ops/ref_ops.gd",
    "ops/rendering_ops.gd",
    "ops/resource_ops.gd",
    "ops/scene_save_ops.gd",
    "ops/script_ops.gd",
    "ops/signal_ops.gd",
    "ops/skeleton_ops.gd",
    "ops/tilemap_ops.gd",
    "ops/ui_theme_ops.gd",
    "ops/variant_codec.gd",
    "ops/visual_ops.gd",
    "plugin.cfg",
    "plugin.gd",
];

pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------------------------------
// project.godot

/// One `key=value` of a Godot settings file. The ranges index the file text; a value may span
/// several lines.
#[derive(Debug)]
struct Entry<'a> {
    section: &'a str,
    key: &'a str,
    line: Range<usize>,
    value: Range<usize>,
}

#[derive(Debug, Default)]
struct Settings<'a> {
    /// Section name, and where its header line starts and ends.
    sections: Vec<(&'a str, Range<usize>)>,
    entries: Vec<Entry<'a>>,
}

/// End of the line that starts or continues at `from`, including its line break.
fn line_end(text: &str, from: usize) -> usize {
    text[from..]
        .find('\n')
        .map_or(text.len(), |offset| from + offset + 1)
}

/// End of the value that starts at `from`: the first line break outside quotes and brackets.
fn value_end(text: &str, from: usize) -> Option<usize> {
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for (offset, byte) in text.as_bytes()[from..].iter().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if quoted => escaped = true,
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
            b'\n' if depth == 0 => return Some(from + offset),
            _ => {}
        }
    }
    (!quoted && depth == 0).then_some(text.len())
}

fn parse_settings(text: &str) -> Result<Settings<'_>> {
    let unreadable = || Error::invalid("project.godot cannot be read as a Godot project file");
    let mut settings = Settings::default();
    let mut section = "";
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    while at < text.len() {
        let end = line_end(text, at);
        let line = text[at..end].trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = &line[1..line.len() - 1];
            settings.sections.push((section, at..end));
        } else if !line.is_empty() && !line.starts_with(';') {
            let equals = text[at..end].find('=').ok_or_else(unreadable)?;
            let from = at + equals + 1;
            let until = value_end(text, from).ok_or_else(unreadable)?;
            settings.entries.push(Entry {
                section,
                key: text[at..at + equals].trim(),
                line: at..line_end(text, until),
                value: from..until,
            });
            at = line_end(text, until);
            continue;
        }
        at = end;
    }
    Ok(settings)
}

impl Settings<'_> {
    fn entry(&self, section: &str, key: &str) -> Option<&Entry<'_>> {
        self.entries
            .iter()
            .find(|entry| entry.section == section && entry.key == key)
    }
}

/// Strings of `PackedStringArray("a", "b")`. Anything else is `None`.
fn string_array(value: &str) -> Option<Vec<String>> {
    let inner = value
        .trim()
        .strip_prefix("PackedStringArray(")?
        .strip_suffix(')')?;
    // Godot escapes these strings the way JSON does.
    serde_json::from_str(&format!("[{inner}]")).ok()
}

fn write_string_array(items: &[String]) -> String {
    let items: Vec<String> = items
        .iter()
        .map(|item| serde_json::Value::String(item.clone()).to_string())
        .collect();
    format!("PackedStringArray({})", items.join(", "))
}

/// Turn the add-on on in the text of `project.godot`, changing nothing else. `None` when it is
/// on already.
fn enable_plugin(text: &str) -> Result<Option<String>> {
    let settings = parse_settings(text)?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    if let Some(entry) = settings.entry("editor_plugins", "enabled") {
        let mut plugins = string_array(&text[entry.value.clone()]).ok_or_else(|| {
            Error::invalid("The list of enabled plugins in project.godot has an unexpected form")
        })?;
        if plugins.iter().any(|plugin| plugin == PLUGIN) {
            return Ok(None);
        }
        // Godot keeps this list sorted.
        let position = plugins
            .iter()
            .position(|plugin| plugin.as_str() > PLUGIN)
            .unwrap_or(plugins.len());
        plugins.insert(position, PLUGIN.into());
        let carriage = if text[entry.value.clone()].ends_with('\r') {
            "\r"
        } else {
            ""
        };
        let mut out = text.to_owned();
        out.replace_range(
            entry.value.clone(),
            &(write_string_array(&plugins) + carriage),
        );
        return Ok(Some(out));
    }
    let line = format!("enabled={}", write_string_array(&[PLUGIN.into()]));
    let existing = settings
        .sections
        .iter()
        .find(|(name, _)| *name == "editor_plugins");
    let mut out = text.to_owned();
    if let Some((_, header)) = existing {
        out.insert_str(header.end, &format!("{newline}{line}{newline}"));
        return Ok(Some(out));
    }
    // Godot writes sections in alphabetical order.
    let block = format!("[editor_plugins]{newline}{newline}{line}{newline}");
    match settings
        .sections
        .iter()
        .find(|(name, _)| *name > "editor_plugins")
    {
        Some((_, header)) => out.insert_str(header.start, &format!("{block}{newline}")),
        None => {
            if !out.ends_with('\n') {
                out += newline;
            }
            out += &format!("{newline}{block}");
        }
    }
    Ok(Some(out))
}

/// Turn the add-on off in a `project.godot` that has changed since it was turned on.
fn disable_plugin(text: &str) -> Result<Option<String>> {
    let settings = parse_settings(text)?;
    let Some(entry) = settings.entry("editor_plugins", "enabled") else {
        return Ok(None);
    };
    let Some(mut plugins) = string_array(&text[entry.value.clone()]) else {
        return Ok(None);
    };
    let before = plugins.len();
    plugins.retain(|plugin| plugin != PLUGIN);
    if plugins.len() == before {
        return Ok(None);
    }
    let mut out = text.to_owned();
    if !plugins.is_empty() {
        out.replace_range(entry.value.clone(), &write_string_array(&plugins));
        return Ok(Some(out));
    }
    let alone = settings
        .entries
        .iter()
        .filter(|other| other.section == "editor_plugins")
        .count()
        == 1;
    let header = settings
        .sections
        .iter()
        .find(|(name, _)| *name == "editor_plugins");
    match header {
        Some((_, header)) if alone => {
            // Up to the next section, or the end of the file.
            let end = settings
                .sections
                .iter()
                .map(|(_, range)| range.start)
                .find(|start| *start > header.start)
                .unwrap_or(text.len());
            out.replace_range(header.start..end, "");
        }
        _ => out.replace_range(entry.line.clone(), ""),
    }
    Ok(Some(out))
}

// ---------------------------------------------------------------------------------------
// The project

#[derive(Debug, Clone)]
pub struct Project {
    /// Canonical folder, in the ordinary form of the platform.
    pub root: PathBuf,
    pub name: String,
    /// Godot series that last saved the project, when it says so.
    pub series: Option<Series>,
    /// Uses C#, so it needs the .NET edition of Godot.
    pub dotnet: bool,
    settings: String,
}

/// Projects below `folder`, to suggest when the folder itself is not one.
fn nearby_projects(folder: &Path) -> Vec<String> {
    let below = |folder: &Path| {
        crate::blender::sorted_children(folder)
            .into_iter()
            .filter(|child| child.is_dir())
            .collect::<Vec<_>>()
    };
    let children = below(folder);
    let grandchildren = children.iter().flat_map(|child| below(child));
    children
        .iter()
        .cloned()
        .chain(grandchildren)
        .filter(|child| child.join(SETTINGS).is_file())
        .take(5)
        .map(|child| child.display().to_string())
        .collect()
}

impl Project {
    pub fn open(path: &Path) -> Result<Self> {
        let folder = if path.file_name().is_some_and(|name| name == SETTINGS) {
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
        } else {
            path
        };
        let root = std::fs::canonicalize(folder)
            .map(|root| plain_path(&root))
            .map_err(|_| {
                Error::new(
                    ErrorCode::NotFound,
                    format!("This folder does not exist: {}", folder.display()),
                )
            })?;
        if !root.join(SETTINGS).is_file() {
            let nearby = nearby_projects(&root);
            let hint = if nearby.is_empty() {
                String::new()
            } else {
                format!(". Did you mean: {}", nearby.join(", "))
            };
            return Err(Error::new(
                ErrorCode::NotFound,
                format!(
                    "No Godot project here: {} has no project.godot{hint}",
                    root.display()
                ),
            ));
        }
        let settings = read_settings(&root)?;
        let parsed = parse_settings(&settings)?;
        let value = |section: &str, key: &str| {
            parsed
                .entry(section, key)
                .map(|entry| settings[entry.value.clone()].trim())
        };
        let format = value("", "config_version").and_then(|value| value.parse::<u32>().ok());
        if format != Some(5) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This project was made with Godot 3 or older. Semwright connects Godot 4 projects",
            ));
        }
        let features = value("application", "config/features")
            .and_then(string_array)
            .unwrap_or_default();
        let name = value("application", "config/name")
            .and_then(|value| serde_json::from_str::<String>(value).ok())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                root.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        let dotnet = features.iter().any(|feature| feature == "C#")
            || parsed.sections.iter().any(|(name, _)| *name == "dotnet");
        let series = features
            .iter()
            .find_map(|feature| parse_series(feature).ok());
        Ok(Self {
            root,
            name,
            series,
            dotnet,
            settings,
        })
    }

    pub fn wanted(&self) -> Wanted {
        Wanted {
            series: self.series,
            dotnet: self.dotnet,
        }
    }

    /// Stable identity of the project folder, as the driver names projects.
    pub fn id(&self) -> String {
        project_id(&self.root)
    }

    pub fn addon_folder(&self) -> PathBuf {
        addon_folder(&self.root)
    }
}

pub fn project_id(root: &Path) -> String {
    sha256(root.to_string_lossy().as_bytes())
}

pub fn addon_folder(root: &Path) -> PathBuf {
    root.join("addons").join("semwright")
}

fn read_settings(root: &Path) -> Result<String> {
    let path = root.join(SETTINGS);
    let metadata = reject_link(&path)?
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "The project has no project.godot"))?;
    if !metadata.is_file() || metadata.len() > MAX_SETTINGS {
        return Err(Error::invalid("project.godot must be a small regular file"));
    }
    String::from_utf8(std::fs::read(&path)?)
        .map_err(|_| Error::invalid("project.godot must be valid UTF-8"))
}

/// Replace `project.godot` in one step, keeping its permissions, unless it changed meanwhile.
fn write_settings(root: &Path, expected: &str, content: &str) -> Result<()> {
    let path = root.join(SETTINGS);
    let temporary = root.join(format!(".{SETTINGS}.semwright-{}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        std::fs::write(&temporary, content)?;
        std::fs::set_permissions(&temporary, std::fs::metadata(&path)?.permissions())?;
        if read_settings(root)? != expected {
            return Err(Error::new(
                ErrorCode::Conflict,
                "project.godot changed while it was being updated; nothing was written. Try again",
            ));
        }
        std::fs::rename(&temporary, &path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

// ---------------------------------------------------------------------------------------
// The add-on folder

/// SHA-256 of every file below a folder, by relative path with `/`. The `.uid` files that Godot
/// writes beside scripts are not part of an add-on.
type Tree = BTreeMap<String, String>;

/// SHA-256 of a file of the add-on. Git may turn its line endings into those of the platform when
/// a project that contains the add-on is shared, and that is not an edit.
fn text_digest(content: &[u8]) -> String {
    let mut digest = Sha256::new();
    let mut rest = content;
    while let Some(at) = rest.windows(2).position(|pair| pair == b"\r\n") {
        digest.update(&rest[..at]);
        digest.update(b"\n");
        rest = &rest[at + 2..];
    }
    digest.update(rest);
    hex::encode(digest.finalize())
}

fn read_tree(folder: &Path) -> Result<Tree> {
    let mut tree = Tree::new();
    let mut pending = vec![(folder.to_path_buf(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                pending.push((entry.path(), format!("{name}/")));
            } else if kind.is_symlink() {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    format!("Refusing to follow a link: {}", entry.path().display()),
                ));
            } else if !name.ends_with(".uid") {
                if tree.len() >= MAX_ADDON_FILES || entry.metadata()?.len() > MAX_ADDON_FILE {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        format!("{} is not the Semwright add-on", folder.display()),
                    ));
                }
                tree.insert(name, text_digest(&std::fs::read(entry.path())?));
            }
        }
    }
    Ok(tree)
}

fn tree_digest(tree: &Tree) -> String {
    let mut digest = Sha256::new();
    for (name, content) in tree {
        digest.update(format!("{name}\0{content}\n"));
    }
    hex::encode(digest.finalize())
}

fn embedded_tree() -> Tree {
    ADDON_FILES
        .iter()
        .map(|(name, content)| ((*name).to_owned(), text_digest(content.as_bytes())))
        .collect()
}

/// Digest of the add-on this program installs.
pub fn addon_digest() -> String {
    tree_digest(&embedded_tree())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addon {
    Absent,
    /// Exactly the add-on this program installs.
    Current,
    /// What an earlier `connect` installed, untouched since.
    Outdated,
    /// Edited, or installed by something else.
    Different,
}

/// `installed` is the digest recorded by the last `connect`.
pub fn addon_state(root: &Path, installed: Option<&str>) -> Result<Addon> {
    let folder = addon_folder(root);
    if let Some(parent) = folder.parent() {
        reject_link(parent)?;
    }
    let Some(metadata) = reject_link(&folder)? else {
        return Ok(Addon::Absent);
    };
    if !metadata.is_dir() {
        return Ok(Addon::Different);
    }
    let found = tree_digest(&read_tree(&folder)?);
    Ok(if found == addon_digest() {
        Addon::Current
    } else if installed == Some(found.as_str()) {
        Addon::Outdated
    } else {
        Addon::Different
    })
}

/// Move a folder, also to another drive.
fn move_tree(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_tree(from, to)?;
    std::fs::remove_dir_all(from)?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    if reject_link(from)?.is_some_and(|metadata| metadata.is_file()) {
        std::fs::copy(from, to)?;
        return Ok(());
    }
    std::fs::create_dir(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy_tree(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Apply and undo

/// Everything needed to give the project back as it was. Saved before the project is touched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    /// Digest of the add-on that `connect` installed.
    pub addon: String,
    /// The project already came with this add-on, for example from a repository, so it stays.
    #[serde(default)]
    pub had_addon: bool,
    /// The project had no `addons` folder.
    pub created_addons: bool,
    /// A different `addons/semwright` that was moved away with `--force`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_addon: Option<PathBuf>,
    /// Copy of `project.godot` from before, when it had to change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_settings: Option<PathBuf>,
    /// SHA-256 of `project.godot` right after the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_settings: Option<String>,
}

/// What `connect` will change in the project.
#[derive(Debug)]
pub struct Change {
    pub addon: Addon,
    settings: Option<String>,
    pub undo: Undo,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        self.addon == Addon::Current && self.settings.is_none()
    }

    pub fn enables_plugin(&self) -> bool {
        self.settings.is_some()
    }
}

/// Decide what to change. `earlier` is the undo record of an existing connection; its originals
/// are kept, so that reconnecting many times still undoes to the first state.
pub fn plan(
    project: &Project,
    earlier: Option<&Undo>,
    backups: &Path,
    force: bool,
) -> Result<Change> {
    let addon = addon_state(&project.root, earlier.map(|undo| undo.addon.as_str()))?;
    if addon == Addon::Different && !force {
        return Err(Error::new(
            ErrorCode::Conflict,
            format!(
                "{} already holds a different or edited Semwright add-on. Run again with --force to move it to a backup and install this version",
                project.addon_folder().display()
            ),
        ));
    }
    let settings = enable_plugin(&project.settings)?;
    let mut undo = earlier.cloned().unwrap_or_else(|| Undo {
        had_addon: addon == Addon::Current,
        created_addons: !project.root.join("addons").exists(),
        ..Undo::default()
    });
    undo.addon = addon_digest();
    let stamp = format!("{}-{}", &project.id()[..12], timestamp());
    if addon == Addon::Different && undo.previous_addon.is_none() {
        undo.previous_addon = Some(backups.join(format!("{stamp}-addon")));
    }
    if let Some(changed) = &settings {
        // An unrelated edit since the first connection makes the old copy useless as an exact
        // original, so the newest state without the add-on is the one to go back to.
        undo.previous_settings = Some(backups.join(format!("{stamp}-{SETTINGS}")));
        undo.changed_settings = Some(sha256(changed.as_bytes()));
    }
    Ok(Change {
        addon,
        settings,
        undo,
    })
}

fn install_addon(project: &Project, change: &Change, backups: &Path) -> Result<()> {
    let target = project.addon_folder();
    let addons = project.root.join("addons");
    std::fs::create_dir_all(&addons)?;
    let staging = addons.join(format!(".semwright-{}", std::process::id()));
    let result = (|| -> Result<()> {
        std::fs::create_dir_all(staging.join("ops"))?;
        for (name, content) in ADDON_FILES {
            std::fs::write(staging.join(name), content)?;
        }
        match change.addon {
            Addon::Absent => {}
            Addon::Different => {
                let kept = change.undo.previous_addon.as_deref();
                match kept.filter(|path| !path.exists()) {
                    Some(backup) => move_tree(&target, backup)?,
                    None => move_tree(
                        &target,
                        &backups.join(format!("{}-{}-addon", &project.id()[..12], timestamp())),
                    )?,
                }
            }
            Addon::Current | Addon::Outdated => std::fs::remove_dir_all(&target)?,
        }
        std::fs::rename(&staging, &target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// Copy the originals out of the project. Runs before the undo record is saved.
pub fn back_up(project: &Project, change: &Change) -> Result<()> {
    if let (Some(_), Some(path)) = (&change.settings, &change.undo.previous_settings) {
        std::fs::write(path, &project.settings)?;
    }
    Ok(())
}

/// Change the project. The caller has saved `change.undo`.
pub fn apply(project: &Project, change: &Change, backups: &Path) -> Result<()> {
    if change.addon != Addon::Current {
        install_addon(project, change, backups)?;
    }
    if let Some(settings) = &change.settings {
        write_settings(&project.root, &project.settings, settings)?;
    }
    Ok(())
}

/// How a project was given back.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Undone {
    pub addon_removed: bool,
    /// `project.godot` is byte for byte the file from before the connection.
    pub settings_exact: bool,
    pub settings_changed: bool,
    /// Where an edited add-on was moved instead of being deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_edits: Option<PathBuf>,
}

/// Give the project back as it was. Safe to repeat, and on a half-applied change.
pub fn undo(root: &Path, undo: &Undo, backups: &Path) -> Result<Undone> {
    let mut done = Undone::default();
    let current = read_settings(root)?;
    let original = undo
        .previous_settings
        .as_ref()
        .filter(|_| undo.changed_settings.as_deref() == Some(&sha256(current.as_bytes())))
        .and_then(|path| std::fs::read_to_string(path).ok());
    match original {
        Some(original) => {
            write_settings(root, &current, &original)?;
            done.settings_exact = true;
            done.settings_changed = true;
        }
        // The add-on was on before the first connection.
        None if undo.previous_settings.is_none() => done.settings_exact = true,
        None => {
            if let Some(without) = disable_plugin(&current)? {
                write_settings(root, &current, &without)?;
                done.settings_changed = true;
            }
        }
    }
    if undo.had_addon {
        return Ok(done);
    }
    let folder = addon_folder(root);
    let previous = undo.previous_addon.as_deref();
    match addon_state(root, Some(&undo.addon))? {
        Addon::Absent => {}
        // The connection stopped before it moved the owner's own folder away.
        Addon::Different if previous.is_some_and(|path| !path.exists()) => return Ok(done),
        Addon::Current | Addon::Outdated => {
            std::fs::remove_dir_all(&folder)?;
            done.addon_removed = true;
        }
        Addon::Different => {
            let kept = backups.join(format!(
                "{}-{}-edited-addon",
                &project_id(root)[..12],
                timestamp()
            ));
            move_tree(&folder, &kept)?;
            done.addon_removed = true;
            done.kept_edits = Some(kept);
        }
    }
    if let Some(previous) = previous.filter(|path| path.exists()) {
        move_tree(previous, &folder)?;
    } else if undo.created_addons {
        // Only succeeds when nothing else moved in meanwhile.
        let _ = std::fs::remove_dir(root.join("addons"));
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "; Engine configuration file.\n\nconfig_version=5\n\n[application]\n\nconfig/name=\"Game \\\"One\\\"\"\nconfig/features=PackedStringArray(\"4.6\", \"Forward Plus\")\n";

    fn scratch(settings: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let base = plain_path(&temp.path().canonicalize().unwrap());
        let (root, backups) = (base.join("game"), base.join("backups"));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&backups).unwrap();
        std::fs::write(root.join(SETTINGS), settings).unwrap();
        (temp, root, backups)
    }

    /// Connect the way the command does, and return the undo record.
    fn connect(root: &Path, earlier: Option<&Undo>, backups: &Path, force: bool) -> Undo {
        let project = Project::open(root).unwrap();
        let change = plan(&project, earlier, backups, force).unwrap();
        back_up(&project, &change).unwrap();
        apply(&project, &change, backups).unwrap();
        change.undo
    }

    fn settings(root: &Path) -> String {
        std::fs::read_to_string(root.join(SETTINGS)).unwrap()
    }

    /// Every file of a folder with its content.
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    found.insert(path.clone(), vec![]);
                    pending.push(path);
                } else {
                    found.insert(path.clone(), std::fs::read(&path).unwrap());
                }
            }
        }
        found
    }

    #[test]
    fn the_embedded_addon_is_the_addon_folder() {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations/godot/addons/semwright");
        assert_eq!(read_tree(&source).unwrap(), embedded_tree());
    }

    #[test]
    fn a_project_describes_itself() {
        let (_temp, root, _) = scratch(HEADER);
        let project = Project::open(&root.join(SETTINGS)).unwrap();
        assert_eq!(project.root, root);
        assert_eq!(project.name, "Game \"One\"");
        assert_eq!(project.series.unwrap().to_string(), "4.6");
        assert!(!project.dotnet);

        let csharp = HEADER.replace("\"4.6\"", "\"4.6\", \"C#\"");
        std::fs::write(root.join(SETTINGS), csharp).unwrap();
        assert!(Project::open(&root).unwrap().dotnet);

        std::fs::write(root.join(SETTINGS), "config_version=4\n").unwrap();
        let error = Project::open(&root).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);

        let error = Project::open(root.parent().unwrap()).unwrap_err();
        assert!(error.message.contains(root.to_str().unwrap()), "{error}");
    }

    #[test]
    fn turning_the_plugin_on_changes_one_entry() {
        let other = "res://addons/other/plugin.cfg";
        let zoo = "res://addons/zoo/plugin.cfg";
        let cases = [
            // No section, with one that sorts after it.
            (
                format!("{HEADER}\n[display]\n\na=1\n\n[input]\n\njump={{\n\"x\": [1, 2]\n}}\n"),
                format!(
                    "{HEADER}\n[display]\n\na=1\n\n[editor_plugins]\n\nenabled=PackedStringArray(\"{PLUGIN}\")\n\n[input]\n\njump={{\n\"x\": [1, 2]\n}}\n"
                ),
            ),
            // No section that sorts after it.
            (
                HEADER.to_owned(),
                format!("{HEADER}\n[editor_plugins]\n\nenabled=PackedStringArray(\"{PLUGIN}\")\n"),
            ),
            // Other plugins, and a section name inside a multi-line string.
            (
                format!(
                    "{HEADER}\nconfig/description=\"one\n[input]\nenabled=\"\n\n[editor_plugins]\n\nenabled=PackedStringArray(\"{other}\", \"{zoo}\")\n"
                ),
                format!(
                    "{HEADER}\nconfig/description=\"one\n[input]\nenabled=\"\n\n[editor_plugins]\n\nenabled=PackedStringArray(\"{other}\", \"{PLUGIN}\", \"{zoo}\")\n"
                ),
            ),
        ];
        for (before, after) in cases {
            for (before, after) in [
                (before.clone(), after.clone()),
                (before.replace('\n', "\r\n"), after.replace('\n', "\r\n")),
                (format!("\u{feff}{before}"), format!("\u{feff}{after}")),
            ] {
                assert_eq!(enable_plugin(&before).unwrap().unwrap(), after);
                assert_eq!(enable_plugin(&after).unwrap(), None);
                let without = disable_plugin(&after).unwrap().unwrap();
                assert_eq!(without.trim_end(), before.trim_end());
            }
        }
    }

    #[test]
    fn a_settings_file_that_makes_no_sense_is_left_alone() {
        for broken in [
            "config_version=5\nname=\"open",
            "a=(1\n",
            "words\n",
            "a=)\n",
        ] {
            assert!(enable_plugin(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn disconnecting_restores_every_byte() {
        let unusual = format!(
            "{}\n\n; a comment\n[zzz]\nkey = 1",
            HEADER.replace('\n', "\r\n")
        );
        for with_addons in [false, true] {
            let (_temp, root, backups) = scratch(&unusual);
            if with_addons {
                std::fs::create_dir_all(root.join("addons/other")).unwrap();
                std::fs::write(root.join("addons/other/a.gd"), "extends Node\n").unwrap();
            }
            let before = snapshot(&root);
            let undo_record = connect(&root, None, &backups, false);
            assert_eq!(addon_state(&root, None).unwrap(), Addon::Current);
            assert_ne!(snapshot(&root), before);
            // Godot adds these beside the scripts it loads.
            std::fs::write(addon_folder(&root).join("plugin.gd.uid"), "uid://x\n").unwrap();
            // Connecting again keeps the first originals.
            let again = connect(&root, Some(&undo_record), &backups, false);
            assert_eq!(again, undo_record);
            let done = undo(&root, &again, &backups).unwrap();
            assert!(done.settings_exact && done.addon_removed);
            assert_eq!(snapshot(&root), before);
            // Repeating it does nothing.
            assert_eq!(undo(&root, &again, &backups).unwrap().kept_edits, None);
            assert_eq!(snapshot(&root), before);
        }
    }

    #[test]
    fn later_settings_survive_disconnecting() {
        let (_temp, root, backups) = scratch(HEADER);
        let record = connect(&root, None, &backups, false);
        let edited = settings(&root) + "\n[rendering]\n\nquality=2\n";
        std::fs::write(root.join(SETTINGS), edited).unwrap();
        let done = undo(&root, &record, &backups).unwrap();
        assert!(!done.settings_exact && done.settings_changed);
        assert_eq!(
            settings(&root),
            format!("{HEADER}\n[rendering]\n\nquality=2\n")
        );
    }

    #[test]
    fn a_different_addon_is_replaced_only_with_force_and_given_back() {
        let (_temp, root, backups) = scratch(HEADER);
        std::fs::create_dir_all(addon_folder(&root)).unwrap();
        std::fs::write(addon_folder(&root).join("plugin.gd"), "# mine\n").unwrap();
        let before = snapshot(&root);
        let project = Project::open(&root).unwrap();
        let error = plan(&project, None, &backups, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(snapshot(&root), before);

        let record = connect(&root, None, &backups, true);
        assert_eq!(addon_state(&root, None).unwrap(), Addon::Current);
        undo(&root, &record, &backups).unwrap();
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn undoing_a_change_that_never_started_keeps_the_owners_addon() {
        let (_temp, root, backups) = scratch(HEADER);
        std::fs::create_dir_all(addon_folder(&root)).unwrap();
        std::fs::write(addon_folder(&root).join("plugin.gd"), "# mine\n").unwrap();
        let before = snapshot(&root);
        let project = Project::open(&root).unwrap();
        let change = plan(&project, None, &backups, true).unwrap();
        undo(&root, &change.undo, &backups).unwrap();
        assert_eq!(snapshot(&root), before);
    }

    #[test]
    fn an_addon_that_came_with_the_project_stays() {
        let (_temp, root, backups) = scratch(HEADER);
        connect(&root, None, &backups, false);
        let shared = snapshot(&root);
        // A teammate connects their copy of the project, which already has the add-on.
        let record = connect(&root, None, &backups, false);
        let done = undo(&root, &record, &backups).unwrap();
        assert!(done.settings_exact && !done.addon_removed);
        assert_eq!(snapshot(&root), shared);
    }

    #[test]
    fn line_endings_are_not_an_edit() {
        // Every build carries the same bytes; see .gitattributes.
        for (name, content) in ADDON_FILES {
            assert!(!content.contains('\r'), "{name}");
        }
        let (_temp, root, backups) = scratch(HEADER);
        connect(&root, None, &backups, false);
        for (name, content) in ADDON_FILES {
            let path = addon_folder(&root).join(name);
            std::fs::write(path, content.replace('\n', "\r\n")).unwrap();
        }
        assert_eq!(addon_state(&root, None).unwrap(), Addon::Current);
        let shared = snapshot(&root);
        connect(&root, None, &backups, false);
        assert_eq!(snapshot(&root), shared);
        let plugin = addon_folder(&root).join("plugin.gd");
        std::fs::write(plugin, "# edited\r\n").unwrap();
        assert_eq!(addon_state(&root, None).unwrap(), Addon::Different);
    }

    #[test]
    fn an_edited_addon_is_moved_away_and_never_deleted() {
        let (_temp, root, backups) = scratch(HEADER);
        let record = connect(&root, None, &backups, false);
        std::fs::write(addon_folder(&root).join("plugin.gd"), "# edited\n").unwrap();
        let done = undo(&root, &record, &backups).unwrap();
        let kept = done.kept_edits.unwrap();
        assert_eq!(
            std::fs::read_to_string(kept.join("plugin.gd")).unwrap(),
            "# edited\n"
        );
        assert_eq!(settings(&root), HEADER);
        assert!(!root.join("addons").exists());
    }

    #[test]
    fn an_untouched_earlier_version_is_updated_without_force() {
        let (_temp, root, backups) = scratch(HEADER);
        let mut record = connect(&root, None, &backups, false);
        std::fs::write(addon_folder(&root).join("plugin.gd"), "# version 1\n").unwrap();
        record.addon = tree_digest(&read_tree(&addon_folder(&root)).unwrap());
        assert_eq!(
            addon_state(&root, Some(&record.addon)).unwrap(),
            Addon::Outdated
        );
        connect(&root, Some(&record), &backups, false);
        assert_eq!(addon_state(&root, None).unwrap(), Addon::Current);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let (temp, root, backups) = scratch(HEADER);
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::create_dir(root.join("addons")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, addon_folder(&root)).unwrap();
        let project = Project::open(&root).unwrap();
        let error = plan(&project, None, &backups, true).unwrap_err();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }
}
