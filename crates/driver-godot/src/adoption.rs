//! Read-only adoption scan for existing Godot projects.
//!
//! An adoption scan reads an existing project from disk, without the editor and without
//! changing anything, and returns a coverage map that says how much of it Semwright can operate:
//!
//! - `semantic`: data the driver understands and edits with typed operations (scenes made of
//!   engine nodes, engine resources, imported assets, project settings).
//! - `partial`: code whose public face is typed (GDScript `@export` variables and signals,
//!   shader uniforms, C# `[Export]` members) or scenes that contain such code.
//! - `code`: source with no typed face; it can only change through governed code edits that are
//!   verified by their effect (validate, run, diff, approve).
//! - `opaque`: content Semwright does not understand (native GDExtension libraries, unknown node
//!   classes, unreadable or unknown files). It is preserved and marked `protected`.
//!
//! `protected` entries are never written by the driver: [`protected_write_target`] is enforced on
//! every mutating editor command before it reaches Godot.

use crate::adoption_classes::{ENGINE_CLASSES, GODOT_API_VERSION};
use semwright_types::{Error, ErrorCode, Result};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub const SCHEMA: &str = "semwright-adoption-map/v1";
pub const DEFAULT_MAX_ENTRIES: usize = 128;
pub const MAX_ENTRIES: usize = 4096;
/// Keeps a page of entries well inside one driver frame.
const MAX_PAGE_BYTES: usize = 900_000;
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 32;
const MAX_PARSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CONTROLS: usize = 128;
const MAX_LIST: usize = 64;
const MAX_TEXT: usize = 256;

/// Extensions of native code or packed content that Semwright never writes.
const NATIVE_EXTENSIONS: &[&str] = &[
    "gdextension",
    "so",
    "dll",
    "dylib",
    "framework",
    "xcframework",
    "wasm",
    "a",
    "lib",
    "pck",
];

/// Imported asset types. They carry a sibling `.import` file that holds their import settings.
const ASSET_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "svg", "bmp", "tga", "exr", "hdr", "ktx", "dds", "glb", "gltf",
    "blend", "fbx", "obj", "dae", "wav", "ogg", "mp3", "ttf", "otf", "woff", "woff2", "fnt",
    "font", "csv",
];

/// Mutating editor commands and the argument that names the file they write.
///
/// Arguments that only name a source to read or reference (for example `scene.instantiate`'s
/// `scene` or `script.attach`'s `path`) are not write targets and are not listed.
pub const WRITE_TARGETS: &[(&str, &str)] = &[
    ("driver.godot.asset.import.configure", "path"),
    ("driver.godot.environment.configure", "path"),
    ("driver.godot.material.standard.configure", "path"),
    ("driver.godot.meshlibrary.item.configure", "path"),
    ("driver.godot.meshlibrary.item.create", "path"),
    ("driver.godot.meshlibrary.item.remove", "path"),
    ("driver.godot.particles.material.configure", "path"),
    ("driver.godot.resource.create", "path"),
    ("driver.godot.resource.duplicate", "destination"),
    ("driver.godot.resource.patch", "path"),
    ("driver.godot.scene.create", "path"),
    ("driver.godot.script.write", "path"),
    ("driver.godot.shader.write", "path"),
    ("driver.godot.theme.configure", "path"),
    ("driver.godot.tileset.atlas.create", "path"),
    ("driver.godot.tileset.configure", "path"),
    ("driver.godot.tileset.tile.create", "path"),
    ("driver.godot.translation.create", "path"),
    ("driver.godot.translation.message.remove", "path"),
    ("driver.godot.translation.message.set", "path"),
];

/// Canonical lowercase form of a `res://` path, or `None` when it cannot be resolved inside the
/// project (`..`). Empty and `.` segments are dropped, `\\` counts as a separator, and trailing
/// dots and spaces are trimmed from each segment because Windows ignores them.
fn canonical_res_path(path: &str) -> Option<String> {
    let relative = path.get(..6)?;
    if !relative.eq_ignore_ascii_case("res://") {
        return None;
    }
    let mut segments = Vec::new();
    for raw in path[6..].split(['/', '\\']) {
        let segment = raw.trim_end_matches(['.', ' ']);
        if segment.is_empty() {
            // "", "." and " " name the current folder; ".." and longer runs of dots leave it.
            if raw.contains("..") {
                return None;
            }
            continue;
        }
        segments.push(segment.to_ascii_lowercase());
    }
    Some(segments.join("/"))
}

/// Reason a `res://` path is protected, or `None` when the driver may write it.
///
/// This is decided from the path alone so that it holds even when no scan has run: add-ons are
/// third-party code, `.godot/` is the editor's cache, native libraries and packs are opaque
/// binaries and `.import`/`.uid` sidecars belong to the editor's import pipeline. Paths that do
/// not resolve inside the project are protected too.
pub fn protected_res_path(path: &str) -> Option<&'static str> {
    let is_res = path
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("res://"));
    if !is_res {
        return None;
    }
    let Some(lower) = canonical_res_path(path) else {
        return Some("it does not resolve to a single place inside the project");
    };
    if lower == "addons" || lower.starts_with("addons/") {
        return Some("it belongs to an add-on");
    }
    if lower == ".godot" || lower.starts_with(".godot/") || lower == "project.godot" {
        return Some("it is managed by the Godot editor");
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let extension = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    if NATIVE_EXTENSIONS.contains(&extension) {
        return Some("it is native code or packed content Semwright does not understand");
    }
    if matches!(extension, "import" | "uid") {
        return Some("it is an editor import sidecar");
    }
    None
}

/// Refuse a mutating command whose write target is protected. Commands that do not write files
/// are unaffected.
pub fn protected_write_target(command: &str, args: &Value) -> Result<()> {
    for (name, key) in WRITE_TARGETS {
        if *name != command {
            continue;
        }
        if let Some(path) = args.get(*key).and_then(Value::as_str)
            && let Some(reason) = protected_res_path(path)
        {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                format!(
                    "Semwright does not modify {path} because {reason}; adopted projects are never changed where Semwright cannot verify the result"
                ),
            ));
        }
    }
    Ok(())
}

fn engine_parent(class: &str) -> Option<&'static str> {
    ENGINE_CLASSES
        .binary_search_by(|(name, _)| (*name).cmp(class))
        .ok()
        .map(|index| ENGINE_CLASSES[index].1)
}

fn is_engine_class(class: &str) -> bool {
    engine_parent(class).is_some()
}

fn inherits(class: &str, base: &str) -> bool {
    let mut current = Some(class);
    for _ in 0..64 {
        match current {
            Some(name) if name == base => return true,
            Some(name) => current = engine_parent(name),
            None => return false,
        }
    }
    false
}

/// Typed operation families that apply to an engine node class beyond the generic node ops.
fn node_ops(class: &str) -> &'static [&'static str] {
    const FAMILIES: &[(&str, &[&str])] = &[
        (
            "AnimationPlayer",
            &[
                "animation.inspect",
                "animation.create",
                "animation.track.add",
                "animation.keyframe.set",
            ],
        ),
        (
            "AnimationTree",
            &[
                "animation_tree.inspect",
                "animation_tree.configure",
                "animation_tree.state.add",
                "animation_tree.parameter.set",
            ],
        ),
        (
            "TileMapLayer",
            &["tilemap.inspect", "tilemap.cell.set", "tilemap.cell.erase"],
        ),
        (
            "TileMap",
            &["tilemap.inspect", "tilemap.cell.set", "tilemap.cell.erase"],
        ),
        (
            "GridMap",
            &["gridmap.inspect", "gridmap.configure", "gridmap.cell.set"],
        ),
        (
            "PathFollow2D",
            &["path.follow.inspect", "path.follow.configure"],
        ),
        (
            "PathFollow3D",
            &["path.follow.inspect", "path.follow.configure"],
        ),
        (
            "Path2D",
            &["path.inspect", "path.configure", "path.point.add"],
        ),
        (
            "Path3D",
            &["path.inspect", "path.configure", "path.point.add"],
        ),
        (
            "NavigationRegion2D",
            &[
                "navigation.region.inspect",
                "navigation.region.configure",
                "navigation.region.bake",
            ],
        ),
        (
            "NavigationRegion3D",
            &[
                "navigation.region.inspect",
                "navigation.region.configure",
                "navigation.region.bake",
            ],
        ),
        (
            "NavigationAgent2D",
            &["navigation.agent.inspect", "navigation.agent.configure"],
        ),
        (
            "NavigationAgent3D",
            &["navigation.agent.inspect", "navigation.agent.configure"],
        ),
        ("NavigationLink2D", &["navigation.link.configure"]),
        ("NavigationLink3D", &["navigation.link.configure"]),
        (
            "PhysicsBody2D",
            &["physics.body.inspect", "physics.body.configure"],
        ),
        (
            "PhysicsBody3D",
            &["physics.body.inspect", "physics.body.configure"],
        ),
        (
            "Area2D",
            &["physics.area.inspect", "physics.area.configure"],
        ),
        (
            "Area3D",
            &["physics.area.inspect", "physics.area.configure"],
        ),
        ("Joint2D", &["physics.joint.configure"]),
        ("Joint3D", &["physics.joint.configure"]),
        ("CollisionShape2D", &["collision.shape.configure"]),
        ("CollisionShape3D", &["collision.shape.configure"]),
        ("CollisionPolygon2D", &["collision.shape.configure"]),
        ("CollisionPolygon3D", &["collision.shape.configure"]),
        (
            "AudioStreamPlayer",
            &["audio.player.inspect", "audio.player.configure"],
        ),
        (
            "AudioStreamPlayer2D",
            &["audio.player.inspect", "audio.player.configure"],
        ),
        (
            "AudioStreamPlayer3D",
            &["audio.player.inspect", "audio.player.configure"],
        ),
        (
            "GPUParticles2D",
            &[
                "particles.inspect",
                "particles.configure",
                "particles.restart",
            ],
        ),
        (
            "GPUParticles3D",
            &[
                "particles.inspect",
                "particles.configure",
                "particles.restart",
            ],
        ),
        (
            "CPUParticles2D",
            &[
                "particles.inspect",
                "particles.configure",
                "particles.restart",
            ],
        ),
        (
            "CPUParticles3D",
            &[
                "particles.inspect",
                "particles.configure",
                "particles.restart",
            ],
        ),
        ("Camera2D", &["camera.inspect", "camera.configure"]),
        ("Camera3D", &["camera.inspect", "camera.configure"]),
        ("Light2D", &["light.inspect", "light.configure"]),
        ("Light3D", &["light.inspect", "light.configure"]),
        (
            "WorldEnvironment",
            &["environment.inspect", "environment.configure"],
        ),
        ("Label", &["ui.text.configure"]),
        ("BaseButton", &["ui.text.configure"]),
        ("LineEdit", &["ui.text.configure"]),
        ("TextEdit", &["ui.text.configure"]),
        ("RichTextLabel", &["ui.text.configure"]),
        (
            "Control",
            &[
                "ui.control.inspect",
                "ui.control.configure",
                "ui.layout",
                "theme.apply",
            ],
        ),
        (
            "Skeleton3D",
            &["skeleton.inspect", "skeleton.bone.configure"],
        ),
        (
            "Skeleton2D",
            &["skeleton.inspect", "skeleton.bone.configure"],
        ),
        ("BoneAttachment3D", &["skeleton.attachment.configure"]),
        (
            "MultiplayerSpawner",
            &[
                "multiplayer.spawner.inspect",
                "multiplayer.spawner.configure",
            ],
        ),
        (
            "MultiplayerSynchronizer",
            &[
                "multiplayer.synchronizer.inspect",
                "multiplayer.synchronizer.configure",
            ],
        ),
    ];
    // Several families can apply (a Button is both a Control and has text); callers merge them,
    // so return the first match here and let `collect_node_ops` walk the rest.
    FAMILIES
        .iter()
        .find(|(base, _)| *base == class)
        .map(|(_, ops)| *ops)
        .unwrap_or(&[])
}

fn collect_node_ops(class: &str, into: &mut BTreeSet<String>) {
    let mut current = Some(class);
    for _ in 0..64 {
        let Some(name) = current else { break };
        for op in node_ops(name) {
            into.insert(format!("driver.godot.{op}"));
        }
        current = engine_parent(name);
    }
}

fn resource_ops(class: &str) -> Vec<&'static str> {
    let mut ops = vec!["resource.inspect", "resource.patch", "resource.duplicate"];
    let family: &[&str] = if inherits(class, "Theme") {
        &["theme.inspect", "theme.configure"]
    } else if inherits(class, "TileSet") {
        &[
            "tileset.inspect",
            "tileset.configure",
            "tileset.tile.create",
        ]
    } else if inherits(class, "MeshLibrary") {
        &["meshlibrary.inspect", "meshlibrary.item.configure"]
    } else if inherits(class, "Environment") {
        &["environment.inspect", "environment.configure"]
    } else if inherits(class, "BaseMaterial3D") {
        &["material.standard.inspect", "material.standard.configure"]
    } else if inherits(class, "ParticleProcessMaterial") {
        &["particles.material.configure"]
    } else if inherits(class, "Translation") {
        &["translation.inspect", "translation.message.set"]
    } else {
        &[]
    };
    ops.extend_from_slice(family);
    ops
}

fn prefixed(ops: &[&str]) -> Vec<String> {
    ops.iter().map(|op| format!("driver.godot.{op}")).collect()
}

fn clip(value: &str) -> String {
    if value.len() <= MAX_TEXT {
        return value.to_owned();
    }
    let mut end = MAX_TEXT;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &value[..end])
}

// ---------------------------------------------------------------------------------------------
// GDScript

#[derive(Debug, Default, Clone)]
pub struct ScriptFace {
    pub class_name: Option<String>,
    pub extends: Option<String>,
    pub tool: bool,
    pub controls: Vec<Value>,
    pub signals: Vec<Value>,
}

fn strip_line_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, ch) {
            (Some(_), '\\') => escaped = true,
            (Some(open), c) if c == open => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, '#') => return &line[..index],
            _ => {}
        }
    }
    line
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Split leading annotations (`@export_range(0, 10) @onready var x`) from the rest of a line.
fn take_annotations(mut line: &str) -> (Vec<String>, &str) {
    let mut annotations = Vec::new();
    loop {
        line = line.trim_start();
        if !line.starts_with('@') {
            break;
        }
        let name_end = line[1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map(|i| i + 1)
            .unwrap_or(line.len());
        let mut end = name_end;
        if line[name_end..].starts_with('(') {
            let mut depth = 0usize;
            let mut quote: Option<char> = None;
            for (offset, ch) in line[name_end..].char_indices() {
                match (quote, ch) {
                    (Some(open), c) if c == open => quote = None,
                    (Some(_), _) => {}
                    (None, '"' | '\'') => quote = Some(ch),
                    (None, '(') => depth += 1,
                    (None, ')') => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            end = name_end + offset + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if depth != 0 {
                end = line.len();
            }
        }
        annotations.push(line[..end].to_owned());
        line = &line[end..];
    }
    (annotations, line)
}

fn literal_type(default: &str) -> Option<String> {
    let value = default.trim();
    if value == "true" || value == "false" {
        return Some("bool".into());
    }
    if value.starts_with('"') || value.starts_with('\'') {
        return Some("String".into());
    }
    if value.starts_with('&') {
        return Some("StringName".into());
    }
    if value.starts_with('^') {
        return Some("NodePath".into());
    }
    if value.starts_with('[') {
        return Some("Array".into());
    }
    if value.starts_with('{') {
        return Some("Dictionary".into());
    }
    let numeric = value.trim_start_matches('-');
    if !numeric.is_empty() && numeric.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return Some("int".into());
    }
    if !numeric.is_empty()
        && numeric
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '_' | 'e' | 'E' | '-'))
        && numeric.contains(['.', 'e', 'E'])
    {
        return Some("float".into());
    }
    let constructor = value.split('(').next().unwrap_or("");
    if value.contains('(') && is_identifier(constructor) && is_engine_or_builtin(constructor) {
        return Some(constructor.into());
    }
    None
}

fn is_engine_or_builtin(name: &str) -> bool {
    const BUILTIN: &[&str] = &[
        "Vector2",
        "Vector2i",
        "Vector3",
        "Vector3i",
        "Vector4",
        "Vector4i",
        "Color",
        "Rect2",
        "Rect2i",
        "Transform2D",
        "Transform3D",
        "Basis",
        "Quaternion",
        "Plane",
        "AABB",
        "Projection",
        "NodePath",
        "StringName",
        "PackedStringArray",
        "PackedFloat32Array",
        "PackedFloat64Array",
        "PackedInt32Array",
        "PackedInt64Array",
        "PackedVector2Array",
        "PackedVector3Array",
        "PackedColorArray",
        "PackedByteArray",
    ];
    BUILTIN.contains(&name) || is_engine_class(name)
}

/// Parse `var name: Type = default` after annotations. Returns (name, type, default).
fn parse_var(rest: &str) -> Option<(String, Option<String>, Option<String>)> {
    let rest = rest.trim_start().strip_prefix("var")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let name_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if !is_identifier(name) {
        return None;
    }
    let mut after = rest[name_end..].trim_start();
    let mut declared = None;
    let mut inferred = false;
    if let Some(stripped) = after.strip_prefix(":=") {
        inferred = true;
        after = stripped;
    } else if let Some(stripped) = after.strip_prefix(':') {
        let stripped = stripped.trim_start();
        // Type ends at `=`, a setter/getter `:`, or the end of the line. Brackets are part of
        // the type (`Array[int]`, `Dictionary[String, int]`).
        let mut depth = 0i32;
        let mut end = stripped.len();
        for (index, ch) in stripped.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                '=' | ':' if depth == 0 => {
                    end = index;
                    break;
                }
                _ => {}
            }
        }
        let ty = stripped[..end].trim();
        if !ty.is_empty() {
            declared = Some(ty.to_owned());
        }
        after = &stripped[end..];
    }
    let mut default = None;
    let after = after.trim_start();
    let value = if inferred {
        Some(after)
    } else {
        after.strip_prefix('=')
    };
    if let Some(value) = value {
        let value = value.trim();
        // A trailing `: set = ...` / `:` belongs to a property accessor, not to the value.
        let cut = accessor_start(value).unwrap_or(value.len());
        let value = value[..cut].trim();
        if !value.is_empty() {
            default = Some(clip(value));
        }
    }
    let ty = declared.or_else(|| default.as_deref().and_then(literal_type));
    Some((name.to_owned(), ty, default))
}

fn accessor_start(value: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (index, ch) in value.char_indices() {
        match (quote, ch) {
            (Some(open), c) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(ch),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth -= 1,
            (None, ':') if depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

pub fn parse_gdscript(source: &str) -> ScriptFace {
    let mut face = ScriptFace::default();
    let mut pending: Vec<String> = Vec::new();
    let mut group: Option<String> = None;
    for raw in source.lines() {
        if raw.starts_with([' ', '\t']) {
            // Only top-level declarations form the script's public face; inner classes and
            // function bodies are code.
            if !raw.trim().is_empty() {
                pending.clear();
            }
            continue;
        }
        let line = strip_line_comment(raw).trim_end();
        if line.is_empty() {
            continue;
        }
        let (annotations, rest) = take_annotations(line);
        pending.extend(annotations);
        let rest = rest.trim();
        if rest.is_empty() {
            // Annotation-only line: `@tool`, `@export_group("Movement")` or an `@export` whose
            // `var` follows on the next line.
            let mut kept = Vec::new();
            for annotation in pending.drain(..) {
                let name = annotation.split('(').next().unwrap_or("");
                match name {
                    "@tool" => face.tool = true,
                    "@export_group" | "@export_subgroup" | "@export_category" => {
                        group = first_string_arg(&annotation).filter(|value| !value.is_empty());
                    }
                    _ => kept.push(annotation),
                }
            }
            pending = kept;
            continue;
        }
        if let Some(name) = rest.strip_prefix("class_name ") {
            face.class_name = name
                .split_whitespace()
                .next()
                .filter(|value| is_identifier(value))
                .map(str::to_owned);
        } else if let Some(base) = rest.strip_prefix("extends ") {
            face.extends = Some(clip(base.trim()));
        } else if let Some(signal) = rest.strip_prefix("signal ") {
            let signal = signal.trim();
            let name_end = signal.find('(').unwrap_or(signal.len());
            let name = signal[..name_end].trim();
            if is_identifier(name) && face.signals.len() < MAX_CONTROLS {
                let arguments = signal[name_end..]
                    .trim()
                    .trim_start_matches('(')
                    .trim_end_matches(')')
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(clip)
                    .collect::<Vec<_>>();
                face.signals
                    .push(json!({"name": name, "arguments": arguments}));
            }
        } else if let Some(export) = pending
            .iter()
            .find(|annotation| annotation.starts_with("@export"))
            .cloned()
            && let Some((name, ty, default)) = parse_var(rest)
        {
            let hint = export.split('(').next().unwrap_or("@export");
            if hint != "@export_tool_button" && face.controls.len() < MAX_CONTROLS {
                let mut control = Map::new();
                control.insert("name".into(), json!(name));
                control.insert("source".into(), json!("export"));
                control.insert("type".into(), json!(ty.unwrap_or_else(|| "Variant".into())));
                if let Some(default) = default {
                    control.insert("default".into(), json!(default));
                }
                if export != "@export" {
                    control.insert("hint".into(), json!(clip(&export)));
                }
                if let Some(group) = &group {
                    control.insert("group".into(), json!(clip(group)));
                }
                face.controls.push(Value::Object(control));
            }
        }
        pending.clear();
    }
    face
}

fn first_string_arg(annotation: &str) -> Option<String> {
    let start = annotation.find(['"', '\''])?;
    let quote = annotation[start..].chars().next()?;
    let rest = &annotation[start + 1..];
    let end = rest.find(quote)?;
    Some(clip(&rest[..end]))
}

// ---------------------------------------------------------------------------------------------
// C#

pub fn parse_csharp(source: &str) -> ScriptFace {
    let mut face = ScriptFace::default();
    let mut export_pending = false;
    let mut signal_pending = false;
    for raw in source.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if face.class_name.is_none()
            && let Some(index) = line.find("partial class ")
        {
            let rest = &line[index + "partial class ".len()..];
            let mut parts = rest.split(':');
            let name = parts.next().unwrap_or("").trim();
            let name = name.split_whitespace().next().unwrap_or("");
            if is_identifier(name) {
                face.class_name = Some(name.to_owned());
            }
            if let Some(base) = parts.next() {
                let base = base.trim().trim_end_matches('{').trim();
                if !base.is_empty() {
                    face.extends = Some(clip(base));
                }
            }
        }
        let mut rest = line;
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let attribute = &stripped[..end];
            let name = attribute.split('(').next().unwrap_or("").trim();
            match name {
                "Export" | "ExportRange" => export_pending = true,
                "Signal" => signal_pending = true,
                "Tool" => face.tool = true,
                _ => {}
            }
            rest = stripped[end + 1..].trim_start();
        }
        if rest.is_empty() {
            continue;
        }
        if signal_pending {
            if let Some(index) = rest.find("delegate void ") {
                let tail = &rest[index + "delegate void ".len()..];
                let name = tail.split('(').next().unwrap_or("").trim();
                let name = name.strip_suffix("EventHandler").unwrap_or(name);
                if is_identifier(name) && face.signals.len() < MAX_CONTROLS {
                    face.signals.push(json!({"name": name, "arguments": []}));
                }
            }
            signal_pending = false;
        }
        if export_pending {
            export_pending = false;
            let declaration = rest
                .split(['{', '=', ';'])
                .next()
                .unwrap_or("")
                .split_whitespace()
                .filter(|word| {
                    !matches!(
                        *word,
                        "public"
                            | "private"
                            | "protected"
                            | "internal"
                            | "static"
                            | "readonly"
                            | "partial"
                            | "virtual"
                            | "override"
                            | "new"
                    )
                })
                .collect::<Vec<_>>();
            if declaration.len() >= 2 {
                let name = declaration[declaration.len() - 1];
                let ty = declaration[..declaration.len() - 1].join(" ");
                if is_identifier(name) && face.controls.len() < MAX_CONTROLS {
                    face.controls
                        .push(json!({"name": name, "source": "export", "type": clip(&ty)}));
                }
            }
        }
    }
    face
}

// ---------------------------------------------------------------------------------------------
// Shaders

#[derive(Debug, Default, Clone)]
pub struct ShaderFace {
    pub shader_type: Option<String>,
    pub uniforms: Vec<Value>,
    pub includes: Vec<String>,
}

fn strip_c_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut quote = false;
    while index < bytes.len() {
        let ch = bytes[index];
        if quote {
            out.push(ch as char);
            if ch == b'"' {
                quote = false;
            }
            index += 1;
        } else if ch == b'"' {
            quote = true;
            out.push('"');
            index += 1;
        } else if bytes[index..].starts_with(b"//") {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if bytes[index..].starts_with(b"/*") {
            index += 2;
            while index < bytes.len() && !bytes[index..].starts_with(b"*/") {
                if bytes[index] == b'\n' {
                    out.push('\n');
                }
                index += 1;
            }
            index = (index + 2).min(bytes.len());
        } else {
            // Keep multi-byte UTF-8 intact by copying the whole character.
            let rest = &source[index..];
            let c = rest.chars().next().unwrap_or(' ');
            out.push(c);
            index += c.len_utf8();
        }
    }
    out
}

pub fn parse_shader(source: &str) -> ShaderFace {
    let mut face = ShaderFace::default();
    let clean = strip_c_comments(source);
    for line in clean.lines() {
        let line = line.trim();
        if let Some(include) = line.strip_prefix("#include")
            && face.includes.len() < MAX_LIST
        {
            face.includes.push(clip(include.trim().trim_matches('"')));
        }
    }
    let mut depth = 0i32;
    let mut statement = String::new();
    let mut group: Option<String> = None;
    for ch in clean.chars() {
        match ch {
            '{' => {
                depth += 1;
                statement.clear();
            }
            '}' => {
                depth -= 1;
                statement.clear();
            }
            ';' if depth == 0 => {
                let text = statement
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('#'))
                    .collect::<Vec<_>>()
                    .join(" ");
                shader_statement(text.trim(), &mut face, &mut group);
                statement.clear();
            }
            _ if depth == 0 => statement.push(ch),
            _ => {}
        }
    }
    face
}

fn shader_statement(statement: &str, face: &mut ShaderFace, group: &mut Option<String>) {
    let words: Vec<&str> = statement.split_whitespace().collect();
    match words.first() {
        Some(&"shader_type") => {
            face.shader_type = words.get(1).map(|value| clip(value));
            return;
        }
        Some(&"group_uniforms") => {
            *group = words.get(1).map(|value| clip(value));
            return;
        }
        _ => {}
    }
    let (source, rest) = if let Some(rest) = statement.strip_prefix("global uniform ") {
        ("global_uniform", rest)
    } else if let Some(rest) = statement.strip_prefix("instance uniform ") {
        ("instance_uniform", rest)
    } else if let Some(rest) = statement.strip_prefix("uniform ") {
        ("uniform", rest)
    } else {
        return;
    };
    let (declaration, default) = match rest.split_once('=') {
        Some((declaration, default)) => (declaration, Some(clip(default.trim()))),
        None => (rest, None),
    };
    let (declaration, hint) = match declaration.split_once(':') {
        Some((declaration, hint)) => (declaration, Some(clip(hint.trim()))),
        None => (declaration, None),
    };
    let mut words: Vec<&str> = declaration.split_whitespace().collect();
    words.retain(|word| !matches!(*word, "lowp" | "mediump" | "highp"));
    if words.len() < 2 {
        return;
    }
    let name = words[words.len() - 1];
    let ty = words[..words.len() - 1].join(" ");
    let (name, array) = match name.split_once('[') {
        Some((name, size)) => (name, Some(size.trim_end_matches(']'))),
        None => (name, None),
    };
    if !is_identifier(name) || face.uniforms.len() >= MAX_CONTROLS {
        return;
    }
    let mut control = Map::new();
    control.insert("name".into(), json!(name));
    control.insert("source".into(), json!(source));
    let ty = match array {
        Some(size) => format!("{ty}[{size}]"),
        None => ty,
    };
    control.insert("type".into(), json!(clip(&ty)));
    if let Some(default) = default {
        control.insert("default".into(), json!(default));
    }
    if let Some(hint) = hint {
        control.insert("hint".into(), json!(hint));
    }
    if let Some(group) = group {
        control.insert("group".into(), json!(group.clone()));
    }
    face.uniforms.push(Value::Object(control));
}

// ---------------------------------------------------------------------------------------------
// Text scenes and resources

#[derive(Debug, Default, Clone)]
pub struct TextResource {
    pub header: String,
    pub resource_type: Option<String>,
    pub script_class: Option<String>,
    pub ext: BTreeMap<String, (String, String)>,
    pub nodes: Vec<SceneNode>,
    pub resource_script: Option<String>,
    pub connections: usize,
    pub sub_resource_types: BTreeSet<String>,
}

#[derive(Debug, Default, Clone)]
pub struct SceneNode {
    pub path: String,
    pub class: Option<String>,
    pub instance: Option<String>,
    pub script: Option<String>,
}

fn header_attributes(header: &str) -> BTreeMap<String, String> {
    // `[node name="A" type="B" parent="." instance=ExtResource("1")]`
    let mut out = BTreeMap::new();
    let body = header.trim().trim_start_matches('[').trim_end_matches(']');
    let mut rest = match body.split_once(char::is_whitespace) {
        Some((_, rest)) => rest,
        None => return out,
    };
    loop {
        rest = rest.trim_start();
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_owned();
        let value_start = &rest[eq + 1..];
        let (value, consumed) = if let Some(stripped) = value_start.strip_prefix('"') {
            let mut escaped = false;
            let mut end = stripped.len();
            for (index, ch) in stripped.char_indices() {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    end = index;
                    break;
                }
            }
            (stripped[..end].to_owned(), end + 2)
        } else {
            let mut depth = 0i32;
            let mut end = value_start.len();
            for (index, ch) in value_start.char_indices() {
                match ch {
                    '(' | '[' => depth += 1,
                    ')' | ']' => depth -= 1,
                    c if c.is_whitespace() && depth == 0 => {
                        end = index;
                        break;
                    }
                    _ => {}
                }
            }
            (value_start[..end].to_owned(), end)
        };
        out.insert(key, value);
        rest = value_start
            .get(consumed.min(value_start.len())..)
            .unwrap_or("");
    }
    out
}

fn ext_resource_id(value: &str) -> Option<String> {
    let inner = value
        .trim()
        .strip_prefix("ExtResource(")?
        .strip_suffix(')')?;
    Some(inner.trim().trim_matches('"').to_owned())
}

pub fn parse_text_resource(source: &str) -> Option<TextResource> {
    let mut parsed = TextResource::default();
    let mut lines = source.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next()?.trim();
    if !(first.starts_with("[gd_scene") || first.starts_with("[gd_resource")) {
        return None;
    }
    parsed.header = first.to_owned();
    let attributes = header_attributes(first);
    parsed.resource_type = attributes.get("type").cloned();
    parsed.script_class = attributes.get("script_class").cloned();
    let mut section = String::new();
    let mut current_node: Option<usize> = None;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(" = ") {
            let kind = trimmed[1..]
                .split(|c: char| c.is_whitespace() || c == ']')
                .next()
                .unwrap_or("")
                .to_owned();
            let attributes = header_attributes(trimmed);
            current_node = None;
            match kind.as_str() {
                "ext_resource" => {
                    if let (Some(id), Some(path)) = (attributes.get("id"), attributes.get("path")) {
                        let ty = attributes.get("type").cloned().unwrap_or_default();
                        parsed.ext.insert(id.clone(), (ty, path.clone()));
                    }
                }
                "sub_resource" => {
                    if let Some(ty) = attributes.get("type")
                        && parsed.sub_resource_types.len() < MAX_LIST
                    {
                        parsed.sub_resource_types.insert(ty.clone());
                    }
                }
                "node" => {
                    let name = attributes.get("name").cloned().unwrap_or_default();
                    let path = match attributes.get("parent").map(String::as_str) {
                        None => ".".to_owned(),
                        Some(".") => name.clone(),
                        Some(parent) => format!("{parent}/{name}"),
                    };
                    let instance = attributes
                        .get("instance")
                        .and_then(|value| ext_resource_id(value));
                    parsed.nodes.push(SceneNode {
                        path,
                        class: attributes.get("type").cloned(),
                        instance,
                        script: None,
                    });
                    current_node = Some(parsed.nodes.len() - 1);
                }
                "connection" => parsed.connections += 1,
                _ => {}
            }
            section = kind;
            continue;
        }
        if let Some((key, value)) = trimmed.split_once(" = ")
            && key.trim() == "script"
            && let Some(id) = ext_resource_id(value)
        {
            match (section.as_str(), current_node) {
                ("node", Some(index)) => parsed.nodes[index].script = Some(id),
                ("resource", _) => parsed.resource_script = Some(id),
                _ => {}
            }
        }
    }
    Some(parsed)
}

// ---------------------------------------------------------------------------------------------
// project.godot

#[derive(Debug, Default, Clone)]
pub struct ProjectSettings {
    pub name: Option<String>,
    pub main_scene: Option<String>,
    pub features: Vec<String>,
    pub autoloads: Vec<(String, String)>,
    pub enabled_plugins: Vec<String>,
    pub input_actions: usize,
    pub gdextensions: Vec<String>,
}

fn quoted_strings(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find('"') {
        let tail = &rest[start + 1..];
        let Some(end) = tail.find('"') else { break };
        if out.len() < MAX_LIST {
            out.push(clip(&tail[..end]));
        }
        rest = &tail[end + 1..];
    }
    out
}

pub fn parse_project_settings(source: &str) -> ProjectSettings {
    let mut settings = ProjectSettings::default();
    let mut section = String::new();
    for line in source.lines() {
        let line = line.trim();
        if line.starts_with(';') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_owned();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match (section.as_str(), key) {
            ("application", "config/name") => settings.name = quoted_strings(value).pop(),
            ("application", "run/main_scene") => settings.main_scene = quoted_strings(value).pop(),
            ("application", "config/features") => settings.features = quoted_strings(value),
            ("autoload", name) if settings.autoloads.len() < MAX_LIST => {
                if let Some(path) = quoted_strings(value).pop() {
                    settings
                        .autoloads
                        .push((clip(name), path.trim_start_matches('*').to_owned()));
                }
            }
            ("editor_plugins", "enabled") => settings.enabled_plugins = quoted_strings(value),
            ("input", _) => settings.input_actions += 1,
            _ => {}
        }
    }
    settings
}

// ---------------------------------------------------------------------------------------------
// Scan

#[derive(Default)]
struct Walk {
    files: Vec<(String, u64)>,
    symlinks: Vec<String>,
    ignored_dirs: Vec<String>,
    complete: bool,
}

fn walk(root: &Path) -> Result<Walk> {
    let mut out = Walk {
        complete: true,
        ..Walk::default()
    };
    let mut stack = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, relative, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            out.complete = false;
            continue;
        }
        let mut children = fs::read_dir(&dir)?
            .filter_map(|entry| entry.ok())
            .collect::<Vec<_>>();
        children.sort_by_key(|entry| entry.file_name());
        if depth > 0
            && children
                .iter()
                .any(|entry| entry.file_name() == ".gdignore")
        {
            out.ignored_dirs.push(relative.clone());
            continue;
        }
        for entry in children {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                out.complete = false;
                continue;
            };
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.file_type().is_symlink() {
                out.symlinks.push(path);
                continue;
            }
            if metadata.is_dir() {
                // Godot itself skips hidden directories (.godot cache, .git, editor state).
                if name.starts_with('.') {
                    continue;
                }
                stack.push((entry.path(), path, depth + 1));
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            if out.files.len() >= MAX_FILES {
                out.complete = false;
                return Ok(out);
            }
            out.files.push((path, metadata.len()));
        }
    }
    out.files.sort();
    Ok(out)
}

fn extension(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(_, name)| name)
        .unwrap_or(path)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn read_text(root: &Path, relative: &str, size: u64) -> Option<String> {
    if size > MAX_PARSE_BYTES {
        return None;
    }
    let bytes = fs::read(root.join(relative)).ok()?;
    String::from_utf8(bytes).ok()
}

fn res(path: &str) -> String {
    format!("res://{path}")
}

fn addon_of(path: &str) -> Option<String> {
    let rest = path.strip_prefix("addons/")?;
    let (name, _) = rest.split_once('/')?;
    Some(name.to_owned())
}

struct Entry {
    path: String,
    kind: &'static str,
    coverage: &'static str,
    protected: bool,
    reason: String,
    ops: Vec<String>,
    controls: Vec<Value>,
    details: Map<String, Value>,
}

impl Entry {
    fn new(path: String, kind: &'static str, coverage: &'static str, reason: &str) -> Self {
        Self {
            path,
            kind,
            coverage,
            protected: coverage == "opaque",
            reason: reason.to_owned(),
            ops: Vec::new(),
            controls: Vec::new(),
            details: Map::new(),
        }
    }

    fn into_value(self) -> Value {
        let mut object = Map::new();
        object.insert("path".into(), json!(self.path));
        object.insert("kind".into(), json!(self.kind));
        object.insert("coverage".into(), json!(self.coverage));
        object.insert("protected".into(), json!(self.protected));
        object.insert("reason".into(), json!(self.reason));
        object.insert("ops".into(), json!(self.ops));
        object.insert("controls".into(), Value::Array(self.controls));
        object.insert("details".into(), Value::Object(self.details));
        Value::Object(object)
    }
}

const SCRIPT_EDIT_OPS: &[&str] = &[
    "script.inspect",
    "script.write",
    "script.validate",
    "project.validate",
    "project.run_test",
    "snapshot.diff",
];

const SCENE_OPS: &[&str] = &[
    "scene.open",
    "scene.inspect",
    "node.inspect",
    "node.create",
    "node.patch",
    "node.rename",
    "node.reparent",
    "node.remove",
    "signal.list",
    "signal.connect",
    "scene.save",
];

#[derive(Default)]
struct AddonSummary {
    files: usize,
    scripts: usize,
    native: usize,
    has_plugin_cfg: bool,
}

/// Scan a project root. Never writes; reads at most `MAX_FILES` files and parses text files up
/// to 2 MiB each.
pub fn scan(project: &str, root: &Path, offset: usize, max_entries: usize) -> Result<Value> {
    // The Windows Host already supplies canonical roots, and its sandbox denies `canonicalize`.
    #[cfg(windows)]
    let root = root.to_path_buf();
    #[cfg(not(windows))]
    let root = root.canonicalize()?;
    let project_file = root.join("project.godot");
    if !fs::symlink_metadata(&project_file)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
    {
        return Err(Error::new(
            ErrorCode::NotFound,
            "The configured Godot project root has no project.godot",
        ));
    }
    let max_entries = max_entries.clamp(1, MAX_ENTRIES);
    let walked = walk(&root)?;
    let all: BTreeSet<&str> = walked.files.iter().map(|(path, _)| path.as_str()).collect();

    let settings = read_text(&root, "project.godot", MAX_PARSE_BYTES)
        .map(|text| parse_project_settings(&text))
        .unwrap_or_default();

    // First pass: script faces, so scenes and resources can resolve custom classes and controls.
    let mut scripts: BTreeMap<String, ScriptFace> = BTreeMap::new();
    let mut custom_classes: BTreeMap<String, String> = BTreeMap::new();
    for (path, size) in &walked.files {
        let ext = extension(path);
        if ext != "gd" && ext != "cs" {
            continue;
        }
        if let Some(text) = read_text(&root, path, *size) {
            let face = if ext == "gd" {
                parse_gdscript(&text)
            } else {
                parse_csharp(&text)
            };
            if let Some(class) = &face.class_name {
                custom_classes.insert(class.clone(), res(path));
            }
            scripts.insert(res(path), face);
        }
    }

    let mut entries: Vec<Entry> = Vec::new();
    let mut addons: BTreeMap<String, AddonSummary> = BTreeMap::new();
    let mut gdextensions = Vec::new();

    for (path, size) in &walked.files {
        let ext = extension(path);
        let name = path.rsplit('/').next().unwrap_or(path);
        if ext == "import" || ext == "uid" || name == ".gdignore" {
            continue;
        }
        if name.starts_with('.') && path != "project.godot" {
            // Dotfiles (.gitignore, .editorconfig) are not project content.
            continue;
        }
        if let Some(addon) = addon_of(path) {
            let summary = addons.entry(addon).or_default();
            summary.files += 1;
            if matches!(ext.as_str(), "gd" | "cs" | "gdshader" | "gdshaderinc") {
                summary.scripts += 1;
            }
            if NATIVE_EXTENSIONS.contains(&ext.as_str()) {
                summary.native += 1;
            }
            if name == "plugin.cfg" {
                summary.has_plugin_cfg = true;
            }
            if ext == "gdextension" {
                gdextensions.push(res(path));
            }
            continue;
        }
        let entry = if path == "project.godot" {
            project_entry(&settings)
        } else if NATIVE_EXTENSIONS.contains(&ext.as_str()) {
            if ext == "gdextension" {
                gdextensions.push(res(path));
            }
            Entry::new(
                res(path),
                "native_library",
                "opaque",
                "Native or packed binary; Semwright cannot read or verify its behavior and never modifies it",
            )
        } else if ext == "gd" || ext == "cs" {
            script_entry(path, &ext, scripts.get(&res(path)))
        } else if ext == "gdshader" || ext == "gdshaderinc" {
            match read_text(&root, path, *size) {
                Some(text) => shader_entry(path, &parse_shader(&text)),
                None => unreadable(path, "shader"),
            }
        } else if ext == "tscn" || ext == "tres" {
            match read_text(&root, path, *size).and_then(|text| parse_text_resource(&text)) {
                Some(parsed) => text_resource_entry(path, &parsed, &scripts, &custom_classes),
                None => unreadable(path, if ext == "tscn" { "scene" } else { "resource" }),
            }
        } else if ext == "scn" || ext == "res" {
            let kind = if ext == "scn" { "scene" } else { "resource" };
            let mut entry = Entry::new(
                res(path),
                kind,
                "semantic",
                "Binary Godot format; the editor reads it, so typed operations apply, but this offline scan cannot list its contents",
            );
            entry.ops = if kind == "scene" {
                prefixed(SCENE_OPS)
            } else {
                prefixed(&["resource.inspect", "resource.patch", "resource.duplicate"])
            };
            entry.details.insert("binary".into(), json!(true));
            entry
        } else if ASSET_EXTENSIONS.contains(&ext.as_str()) {
            let imported = all.contains(format!("{path}.import").as_str());
            if imported {
                let mut entry = Entry::new(
                    res(path),
                    "asset",
                    "semantic",
                    "Imported asset; its import settings are typed and the source file is never rewritten",
                );
                entry.ops = prefixed(&[
                    "asset.inspect",
                    "asset.dependencies",
                    "asset.import.inspect",
                    "asset.import.configure",
                    "asset.reimport",
                    "asset.reimport_batch",
                ]);
                entry
            } else {
                let mut entry = Entry::new(
                    res(path),
                    "asset",
                    "opaque",
                    "Asset has not been imported by the editor yet; open the project in Godot, or run asset.reimport_batch or assets.rescan",
                );
                entry.ops = prefixed(&["asset.reimport_batch", "assets.rescan"]);
                entry
            }
        } else {
            Entry::new(
                res(path),
                "other",
                "opaque",
                "File type Semwright does not interpret; it is preserved as is",
            )
        };
        entries.push(entry);
    }

    for (name, summary) in &addons {
        let plugin = format!("res://addons/{name}/plugin.cfg");
        let enabled = settings
            .enabled_plugins
            .iter()
            .any(|value| value == &plugin);
        let (coverage, reason) = if summary.native > 0 {
            (
                "opaque",
                "Add-on ships native code; Semwright preserves it and never edits it",
            )
        } else if summary.scripts > 0 {
            (
                "code",
                "Third-party add-on source; Semwright reads it but leaves edits to its author",
            )
        } else {
            (
                "opaque",
                "Add-on content Semwright does not interpret; preserved as is",
            )
        };
        let mut entry = Entry::new(format!("res://addons/{name}/"), "addon", coverage, reason);
        entry.protected = true;
        entry.details.insert("files".into(), json!(summary.files));
        entry
            .details
            .insert("scripts".into(), json!(summary.scripts));
        entry
            .details
            .insert("native_libraries".into(), json!(summary.native));
        entry
            .details
            .insert("editor_plugin".into(), json!(summary.has_plugin_cfg));
        entry.details.insert("enabled".into(), json!(enabled));
        if name == "semwright" {
            entry.reason = "Semwright's own editor bridge".into();
        }
        entries.push(entry);
    }
    for path in &walked.symlinks {
        entries.push(Entry::new(
            res(path),
            "link",
            "opaque",
            "Symbolic link; Semwright does not follow or modify links",
        ));
    }
    for path in &walked.ignored_dirs {
        entries.push(Entry::new(
            format!("res://{path}/"),
            "ignored",
            "opaque",
            "Directory marked .gdignore; Godot and Semwright both leave it alone",
        ));
    }

    // Scenes with unknown node classes stay operable for their known nodes, but if the project
    // declares GDExtension libraries their classes are the likely source; say so.
    let mut summary = BTreeMap::from([
        ("semantic", 0usize),
        ("partial", 0usize),
        ("code", 0usize),
        ("opaque", 0usize),
    ]);
    let mut protected = 0usize;
    for entry in &entries {
        *summary.entry(entry.coverage).or_default() += 1;
        protected += usize::from(entry.protected);
    }
    // Most actionable first: opaque and partial items are what a team needs to review.
    let rank = |coverage: &str| match coverage {
        "opaque" => 0,
        "partial" => 1,
        "code" => 2,
        _ => 3,
    };
    entries.sort_by(|a, b| {
        rank(a.coverage)
            .cmp(&rank(b.coverage))
            .then_with(|| a.path.cmp(&b.path))
    });
    let total = entries.len();
    let mut listed = Vec::new();
    let mut bytes = 0;
    for entry in entries.into_iter().skip(offset).take(max_entries) {
        let value = entry.into_value();
        bytes += value.to_string().len() + 1;
        if !listed.is_empty() && bytes > MAX_PAGE_BYTES {
            break;
        }
        listed.push(value);
    }
    let end = offset + listed.len();
    let omitted = total.saturating_sub(end);
    let next_offset = (omitted > 0 && !listed.is_empty()).then_some(end);

    Ok(json!({
        "schema": SCHEMA,
        "app": "godot",
        "project": project,
        "complete": walked.complete,
        "engine": {
            "name": settings.name,
            "features": settings.features,
            "main_scene": settings.main_scene,
            "class_table": GODOT_API_VERSION,
            "gdextensions": gdextensions.into_iter().take(MAX_LIST).collect::<Vec<_>>(),
        },
        "summary": {
            "files": walked.files.len(),
            "entries": total,
            "semantic": summary["semantic"],
            "partial": summary["partial"],
            "code": summary["code"],
            "opaque": summary["opaque"],
            "protected": protected,
        },
        "omitted": omitted,
        "next_offset": next_offset,
        "entries": listed,
        "rules": [
            "The scan only reads files; it changed nothing.",
            "Protected entries are never written by Semwright; commands that target them are refused.",
            "Code changes go through script.write, then script.validate and project.run_test, and are reviewed by their effect before they are kept.",
            "Opaque content is preserved byte for byte; it can become partial or semantic later without rewriting the project."
        ]
    }))
}

fn project_entry(settings: &ProjectSettings) -> Entry {
    let mut entry = Entry::new(
        "res://project.godot".into(),
        "project_settings",
        "semantic",
        "Project settings are edited through typed operations, never by rewriting the file",
    );
    entry.protected = true;
    entry.ops = prefixed(&[
        "project.inspect",
        "project.main_scene",
        "project.window.configure",
        "project.rendering.configure",
        "project.physics.configure",
        "project.layers.set",
        "autoload.list",
        "autoload.add",
        "input.list",
        "input.set",
        "localization.configure",
        "export.preset.list",
    ]);
    entry
        .details
        .insert("input_actions".into(), json!(settings.input_actions));
    entry.details.insert(
        "autoloads".into(),
        Value::Array(
            settings
                .autoloads
                .iter()
                .map(|(name, path)| json!({"name": name, "path": path}))
                .collect(),
        ),
    );
    entry
        .details
        .insert("enabled_plugins".into(), json!(settings.enabled_plugins));
    entry
}

fn unreadable(path: &str, kind: &'static str) -> Entry {
    Entry::new(
        res(path),
        kind,
        "opaque",
        "File could not be read as UTF-8 text within the scan budget; it is preserved as is",
    )
}

fn script_entry(path: &str, ext: &str, face: Option<&ScriptFace>) -> Entry {
    let Some(face) = face else {
        return unreadable(path, "script");
    };
    let has_face = !face.controls.is_empty() || !face.signals.is_empty();
    let coverage = if has_face { "partial" } else { "code" };
    let (reason, protected, ops): (&str, bool, Vec<String>) = if ext == "cs" {
        (
            "C# source; exported members are typed controls, but Semwright cannot yet verify C# edits, so it does not change the file",
            true,
            Vec::new(),
        )
    } else if face.tool {
        (
            "@tool script runs inside the editor; Semwright reads its public face but does not rewrite it",
            true,
            prefixed(&["script.inspect"]),
        )
    } else if has_face {
        (
            "Exported variables and signals are typed controls; the body changes only through governed code edits",
            false,
            prefixed(SCRIPT_EDIT_OPS),
        )
    } else {
        (
            "Script with no exported surface; it changes only through governed code edits verified by validation and tests",
            false,
            prefixed(SCRIPT_EDIT_OPS),
        )
    };
    let mut entry = Entry::new(res(path), "script", coverage, reason);
    entry.protected = protected;
    entry.ops = ops;
    entry.controls = face.controls.clone();
    for signal in &face.signals {
        if entry.controls.len() >= MAX_CONTROLS {
            break;
        }
        let mut signal = signal.clone();
        signal["source"] = json!("signal");
        entry.controls.push(signal);
    }
    entry.details.insert(
        "language".into(),
        json!(if ext == "cs" { "csharp" } else { "gdscript" }),
    );
    if let Some(class) = &face.class_name {
        entry.details.insert("class_name".into(), json!(class));
    }
    if let Some(base) = &face.extends {
        entry.details.insert("extends".into(), json!(base));
    }
    entry.details.insert("tool".into(), json!(face.tool));
    entry
}

fn shader_entry(path: &str, face: &ShaderFace) -> Entry {
    let coverage = if face.uniforms.is_empty() {
        "code"
    } else {
        "partial"
    };
    let reason = if face.uniforms.is_empty() {
        "Shader with no uniforms; it changes only through governed code edits"
    } else {
        "Uniforms are typed controls set on materials; the shader body changes only through governed code edits"
    };
    let mut entry = Entry::new(res(path), "shader", coverage, reason);
    entry.ops = prefixed(&[
        "shader.write",
        "shader.attach",
        "resource.patch",
        "project.validate",
    ]);
    entry.controls = face.uniforms.clone();
    if let Some(shader_type) = &face.shader_type {
        entry
            .details
            .insert("shader_type".into(), json!(shader_type));
    }
    if !face.includes.is_empty() {
        entry
            .details
            .insert("includes".into(), json!(face.includes));
    }
    entry
}

fn text_resource_entry(
    path: &str,
    parsed: &TextResource,
    scripts: &BTreeMap<String, ScriptFace>,
    custom_classes: &BTreeMap<String, String>,
) -> Entry {
    let is_scene = parsed.header.starts_with("[gd_scene");
    if !is_scene {
        let ty = parsed.resource_type.clone().unwrap_or_default();
        let script_path = parsed
            .resource_script
            .as_ref()
            .and_then(|id| parsed.ext.get(id))
            .map(|(_, path)| path.clone());
        if let Some(script) = script_path {
            let mut entry = Entry::new(
                res(path),
                "resource",
                "partial",
                "Custom resource; its exported fields are typed controls defined by its script",
            );
            entry.ops = prefixed(&["resource.inspect", "resource.patch", "resource.duplicate"]);
            entry.controls = scripts
                .get(&script)
                .map(|face| face.controls.clone())
                .unwrap_or_default();
            entry.details.insert("type".into(), json!(ty));
            entry.details.insert("script".into(), json!(script));
            return entry;
        }
        if is_engine_class(&ty) {
            let mut entry = Entry::new(
                res(path),
                "resource",
                "semantic",
                "Engine resource edited with typed operations",
            );
            entry.ops = prefixed(&resource_ops(&ty));
            entry.details.insert("type".into(), json!(ty));
            return entry;
        }
        let mut entry = Entry::new(
            res(path),
            "resource",
            "opaque",
            "Resource of a class this Godot version does not define (likely from a GDExtension); preserved as is",
        );
        entry.details.insert("type".into(), json!(ty));
        return entry;
    }

    let mut ops: BTreeSet<String> = prefixed(SCENE_OPS).into_iter().collect();
    let mut semantic_nodes = 0usize;
    let mut partial_nodes = Vec::new();
    let mut opaque_nodes = Vec::new();
    let mut instances = BTreeSet::new();
    let mut types: BTreeMap<String, usize> = BTreeMap::new();
    for node in &parsed.nodes {
        let script = node
            .script
            .as_ref()
            .and_then(|id| parsed.ext.get(id))
            .map(|(_, path)| path.clone());
        if let Some(instance) = node.instance.as_ref().and_then(|id| parsed.ext.get(id)) {
            instances.insert(instance.1.clone());
        }
        match &node.class {
            Some(class) if is_engine_class(class) => {
                *types.entry(class.clone()).or_default() += 1;
                collect_node_ops(class, &mut ops);
                if let Some(script) = script {
                    if partial_nodes.len() < MAX_LIST {
                        partial_nodes
                            .push(json!({"node": node.path, "class": class, "script": script}));
                    }
                } else {
                    semantic_nodes += 1;
                }
            }
            Some(class) if custom_classes.contains_key(class) => {
                *types.entry(class.clone()).or_default() += 1;
                if partial_nodes.len() < MAX_LIST {
                    partial_nodes.push(json!({
                        "node": node.path,
                        "class": class,
                        "script": custom_classes[class],
                    }));
                }
            }
            Some(class) => {
                if opaque_nodes.len() < MAX_LIST {
                    opaque_nodes.push(json!({"node": node.path, "class": class}));
                }
            }
            None => {
                // Instanced scenes and nodes that only override an inherited scene carry no type.
                semantic_nodes += 1;
                if let Some(script) = script
                    && partial_nodes.len() < MAX_LIST
                {
                    partial_nodes.push(json!({"node": node.path, "script": script}));
                }
            }
        }
    }
    let (coverage, reason) = if !opaque_nodes.is_empty() {
        (
            "partial",
            "Scene mixes engine nodes with node classes Semwright does not know; those nodes are protected and left untouched",
        )
    } else if !partial_nodes.is_empty() {
        (
            "partial",
            "Scene of engine nodes with attached scripts; node data is typed, script surfaces are typed controls",
        )
    } else {
        (
            "semantic",
            "Scene made of engine nodes; every node is edited with typed operations",
        )
    };
    let mut entry = Entry::new(res(path), "scene", coverage, reason);
    entry.ops = ops.into_iter().collect();
    let mut node_types = types.into_iter().collect::<Vec<_>>();
    node_types.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    entry.details.insert(
        "nodes".into(),
        json!({
            "total": parsed.nodes.len(),
            "semantic": semantic_nodes,
            "scripted": partial_nodes.len(),
            "protected": opaque_nodes.len(),
        }),
    );
    entry.details.insert(
        "node_types".into(),
        Value::Object(
            node_types
                .into_iter()
                .take(MAX_LIST)
                .map(|(name, count)| (name, json!(count)))
                .collect(),
        ),
    );
    if !partial_nodes.is_empty() {
        entry
            .details
            .insert("scripted_nodes".into(), Value::Array(partial_nodes));
    }
    if !opaque_nodes.is_empty() {
        entry
            .details
            .insert("protected_nodes".into(), Value::Array(opaque_nodes));
    }
    if !instances.is_empty() {
        entry.details.insert(
            "instances".into(),
            json!(instances.into_iter().take(MAX_LIST).collect::<Vec<_>>()),
        );
    }
    entry
        .details
        .insert("connections".into(), json!(parsed.connections));
    entry
}

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "project": {"type": "string", "minLength": 1, "maxLength": 64},
            "offset": {"type": "integer", "minimum": 0, "maximum": 1_000_000},
            "max_entries": {"type": "integer", "minimum": 1, "maximum": MAX_ENTRIES}
        },
        "required": ["project"]
    })
}

pub fn output_schema() -> Value {
    let text = json!({"type": "string", "maxLength": 1024});
    let coverage = json!({"enum": ["semantic", "partial", "code", "opaque"]});
    let control = json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "maxLength": 256},
            "source": {"enum": ["export", "signal", "uniform", "global_uniform", "instance_uniform"]},
            "type": text.clone(),
            "default": text.clone(),
            "hint": text.clone(),
            "group": text.clone(),
            "arguments": {"type": "array", "maxItems": 64, "items": text.clone()}
        },
        "required": ["name", "source"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["schema", "app", "project", "complete", "engine", "summary", "omitted", "next_offset", "entries", "rules"],
        "properties": {
            "schema": {"const": SCHEMA},
            "app": {"const": "godot"},
            "project": {"type": "string", "maxLength": 64},
            "complete": {"type": "boolean"},
            "engine": {"type": "object"},
            "summary": {
                "type": "object",
                "additionalProperties": false,
                "required": ["files", "entries", "semantic", "partial", "code", "opaque", "protected"],
                "properties": {
                    "files": {"type": "integer", "minimum": 0},
                    "entries": {"type": "integer", "minimum": 0},
                    "semantic": {"type": "integer", "minimum": 0},
                    "partial": {"type": "integer", "minimum": 0},
                    "code": {"type": "integer", "minimum": 0},
                    "opaque": {"type": "integer", "minimum": 0},
                    "protected": {"type": "integer", "minimum": 0}
                }
            },
            "omitted": {"type": "integer", "minimum": 0},
            "next_offset": {"type": ["integer", "null"], "minimum": 1},
            "entries": {
                "type": "array",
                "maxItems": MAX_ENTRIES,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["path", "kind", "coverage", "protected", "reason", "ops", "controls", "details"],
                    "properties": {
                        "path": {"type": "string", "maxLength": 4096},
                        "kind": {"enum": ["project_settings", "scene", "resource", "script", "shader", "asset", "addon", "native_library", "link", "ignored", "other"]},
                        "coverage": coverage,
                        "protected": {"type": "boolean"},
                        "reason": text.clone(),
                        "ops": {"type": "array", "maxItems": 128, "items": {"type": "string", "pattern": "^driver\\.godot\\."}},
                        "controls": {"type": "array", "maxItems": MAX_CONTROLS * 2, "items": control},
                        "details": {"type": "object"}
                    }
                }
            },
            "rules": {"type": "array", "maxItems": 16, "items": text}
        }
    })
}
