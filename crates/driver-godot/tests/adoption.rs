//! Offline adoption scan of an existing Godot project, and the guard that keeps Semwright from
//! writing to what the scan marks as protected.

use semwright_godot_driver::adoption::{
    self, WRITE_TARGETS, parse_csharp, parse_gdscript, parse_shader, protected_res_path,
    protected_write_target,
};
use semwright_godot_driver::catalog::{Catalog, Route};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

fn write(root: &Path, relative: &str, contents: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// A small project shaped like a real one that predates Semwright: scripts with exported
/// surfaces, a shader, a custom resource, a GDExtension add-on with its own node class, a
/// GDScript editor add-on, C#, an imported and a not-yet-imported asset, and editor caches.
pub fn existing_project(root: &Path) {
    write(
        root,
        "project.godot",
        br#"; Engine configuration file.
config_version=5

[application]

config/name="Harbor"
run/main_scene="res://main.tscn"
config/features=PackedStringArray("4.7", "Forward Plus")

[autoload]

Global="*res://global.gd"

[editor_plugins]

enabled=PackedStringArray("res://addons/dialogue/plugin.cfg")

[input]

jump={
"deadzone": 0.2,
"events": []
}
"#,
    );
    write(
        root,
        "main.tscn",
        br#"[gd_scene load_steps=6 format=3 uid="uid://b1"]

[ext_resource type="Script" path="res://player.gd" id="1_p"]
[ext_resource type="Shader" path="res://wave.gdshader" id="2_s"]
[ext_resource type="PackedScene" path="res://enemy.tscn" id="3_e"]

[sub_resource type="ShaderMaterial" id="ShaderMaterial_1"]
shader = ExtResource("2_s")
shader_parameter/amplitude = 2.0

[sub_resource type="RectangleShape2D" id="RectangleShape2D_1"]

[node name="Main" type="Node2D"]

[node name="Player" type="CharacterBody2D" parent="."]
script = ExtResource("1_p")
speed = 320.0

[node name="Shape" type="CollisionShape2D" parent="Player"]
shape = SubResource("RectangleShape2D_1")

[node name="Camera" type="Camera2D" parent="Player"]

[node name="Water" type="Sprite2D" parent="."]
material = SubResource("ShaderMaterial_1")

[node name="Terrain" type="Terrain3D" parent="."]

[node name="Enemy" parent="." instance=ExtResource("3_e")]

[connection signal="hit" from="Player" to="." method="_on_player_hit"]
"#,
    );
    write(
        root,
        "enemy.tscn",
        br#"[gd_scene format=3]

[sub_resource type="CircleShape2D" id="CircleShape2D_1"]

[node name="Enemy" type="Area2D"]

[node name="Shape" type="CollisionShape2D" parent="."]
shape = SubResource("CircleShape2D_1")
"#,
    );
    write(
        root,
        "player.gd",
        br#"class_name Player
extends CharacterBody2D
## Player controller.

signal hit(damage: int)
signal died

@export var speed: float = 200.0
@export_range(0, 10, 0.5) var jumps := 2
@export_group("Look")
@export var tint: Color = Color(1, 0.5, 0.5) # warm
@export
var target: NodePath
@export var label = "Hero": set = _set_label
@export_tool_button("Reset") var reset_button = _reset
var internal_state := 0

class Inner:
    @export var hidden: int = 3

func _physics_process(delta: float) -> void:
    velocity.x = speed * delta

func _set_label(value):
    label = value

func _reset():
    pass
"#,
    );
    write(
        root,
        "global.gd",
        b"extends Node\n\nvar score := 0\n\nfunc add(points: int) -> void:\n\tscore += points\n",
    );
    write(
        root,
        "tools/editor_helper.gd",
        b"@tool\nextends EditorScript\n\n@export var size: int = 4\n",
    );
    write(
        root,
        "wave.gdshader",
        br#"shader_type canvas_item;
// uniform float commented_out;
/* uniform float also_commented; */
group_uniforms waves;
uniform float amplitude : hint_range(0.0, 5.0) = 1.0;
uniform vec4 color : source_color = vec4(0.2, 0.4, 1.0, 1.0);
group_uniforms;
uniform sampler2D noise : repeat_enable;
uniform highp float offsets[4];
global uniform float wind;

void fragment() {
    float local_value = 1.0;
    COLOR = texture(noise, UV) * color * amplitude;
}
"#,
    );
    write(
        root,
        "stats.gd",
        b"class_name Stats\nextends Resource\n\n@export var hp: int = 10\n@export var armor := 1.5\n",
    );
    write(
        root,
        "hero_stats.tres",
        br#"[gd_resource type="Resource" script_class="Stats" load_steps=2 format=3]

[ext_resource type="Script" path="res://stats.gd" id="1_s"]

[resource]
script = ExtResource("1_s")
hp = 40
"#,
    );
    write(
        root,
        "env.tres",
        b"[gd_resource type=\"Environment\" format=3]\n\n[resource]\nbackground_mode = 1\n",
    );
    write(
        root,
        "terrain_material.tres",
        b"[gd_resource type=\"Terrain3DMaterial\" format=3]\n\n[resource]\n",
    );
    write(
        root,
        "Mover.cs",
        br#"using Godot;

[GlobalClass]
public partial class Mover : Node3D
{
    [Signal] public delegate void ArrivedEventHandler(Vector3 at);

    [Export] public float Speed { get; set; } = 5f;
    [Export(PropertyHint.Range, "0,10")]
    private int _lanes = 3;
    public int NotExported = 1;
}
"#,
    );
    write(
        root,
        "icon.svg",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
    );
    write(root, "icon.svg.import", b"[remap]\nimporter=\"texture\"\n");
    write(root, "music.ogg", b"OggS");
    write(root, "notes/README.md", b"# Harbor\n");
    write(
        root,
        "addons/dialogue/plugin.cfg",
        b"[plugin]\nname=\"Dialogue\"\nscript=\"dialogue.gd\"\n",
    );
    write(
        root,
        "addons/dialogue/dialogue.gd",
        b"@tool\nextends EditorPlugin\n",
    );
    write(
        root,
        "addons/terrain_3d/terrain.gdextension",
        b"[configuration]\nentry_symbol=\"terrain_init\"\n",
    );
    write(root, "addons/terrain_3d/bin/libterrain.so", b"\x7fELF");
    write(root, "raw/.gdignore", b"");
    write(root, "raw/source.psd", b"8BPS");
    write(root, ".godot/imported/icon.svg-1.ctex", b"cache");
    write(root, ".gitignore", b".godot/\n");
}

fn scan(root: &Path) -> Value {
    adoption::scan("harbor", root, 0, 512).unwrap()
}

fn by_path(map: &Value) -> BTreeMap<String, Value> {
    map["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry["path"].as_str().unwrap().to_owned(), entry.clone()))
        .collect()
}

fn control_names(entry: &Value) -> Vec<String> {
    entry["controls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|control| control["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn scan_maps_an_existing_project_without_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    existing_project(dir.path());
    let before = snapshot(dir.path());
    let map = scan(dir.path());
    assert_eq!(
        snapshot(dir.path()),
        before,
        "the scan must not write anything"
    );

    let catalog = Catalog::load().unwrap();
    catalog
        .get("driver.godot.adoption.scan")
        .unwrap()
        .validate_output(&map)
        .unwrap();
    assert_eq!(map["schema"], "semwright-adoption-map/v1");
    assert_eq!(map["complete"], true);
    assert_eq!(map["engine"]["name"], "Harbor");
    assert_eq!(map["engine"]["main_scene"], "res://main.tscn");
    assert_eq!(
        map["engine"]["gdextensions"],
        json!(["res://addons/terrain_3d/terrain.gdextension"])
    );
    let entries = by_path(&map);
    assert!(
        !entries.keys().any(|path| path.contains(".godot/")
            || path.ends_with(".import")
            || path.ends_with(".gitignore")),
        "editor caches and sidecars are not project content: {:?}",
        entries.keys()
    );

    let coverage = |path: &str| entries[path]["coverage"].as_str().unwrap().to_owned();
    let protected = |path: &str| entries[path]["protected"].as_bool().unwrap();

    // Fully understood data.
    assert_eq!(coverage("res://enemy.tscn"), "semantic");
    assert_eq!(coverage("res://env.tres"), "semantic");
    assert_eq!(coverage("res://icon.svg"), "semantic");
    assert_eq!(coverage("res://project.godot"), "semantic");
    assert!(protected("res://project.godot"));
    let env_ops = entries["res://env.tres"]["ops"].as_array().unwrap();
    assert!(env_ops.contains(&json!("driver.godot.environment.configure")));

    // Scenes with scripts and unknown classes: the unknown node is protected, the rest typed.
    let main = &entries["res://main.tscn"];
    assert_eq!(main["coverage"], "partial");
    assert!(!main["protected"].as_bool().unwrap());
    assert_eq!(main["details"]["nodes"]["total"], 7);
    assert_eq!(main["details"]["nodes"]["scripted"], 1);
    assert_eq!(
        main["details"]["protected_nodes"],
        json!([{"node": "Terrain", "class": "Terrain3D"}])
    );
    assert_eq!(main["details"]["instances"], json!(["res://enemy.tscn"]));
    assert_eq!(main["details"]["connections"], 1);
    let main_ops = main["ops"].as_array().unwrap();
    for op in [
        "driver.godot.node.patch",
        "driver.godot.physics.body.configure",
        "driver.godot.camera.configure",
        "driver.godot.collision.shape.configure",
    ] {
        assert!(
            main_ops.contains(&json!(op)),
            "{op} missing from {main_ops:?}"
        );
    }

    // The public face of code is typed.
    let player = &entries["res://player.gd"];
    assert_eq!(player["coverage"], "partial");
    assert!(!player["protected"].as_bool().unwrap());
    assert_eq!(
        control_names(player),
        ["speed", "jumps", "tint", "target", "label", "hit", "died"]
    );
    let controls = player["controls"].as_array().unwrap();
    assert_eq!(
        controls[0],
        json!({"name":"speed","source":"export","type":"float","default":"200.0"})
    );
    assert_eq!(controls[1]["type"], "int");
    assert_eq!(controls[1]["hint"], "@export_range(0, 10, 0.5)");
    assert_eq!(controls[2]["group"], "Look");
    assert_eq!(controls[2]["default"], "Color(1, 0.5, 0.5)");
    assert_eq!(controls[3]["type"], "NodePath");
    assert_eq!(controls[4]["default"], "\"Hero\"");
    assert_eq!(controls[4]["type"], "String");
    assert_eq!(controls[5]["arguments"], json!(["damage: int"]));
    assert!(
        player["ops"]
            .as_array()
            .unwrap()
            .contains(&json!("driver.godot.project.run_test"))
    );

    let shader = &entries["res://wave.gdshader"];
    assert_eq!(shader["coverage"], "partial");
    assert_eq!(shader["details"]["shader_type"], "canvas_item");
    assert_eq!(
        control_names(shader),
        ["amplitude", "color", "noise", "offsets", "wind"]
    );
    let uniforms = shader["controls"].as_array().unwrap();
    assert_eq!(
        uniforms[0],
        json!({"name":"amplitude","source":"uniform","type":"float","default":"1.0","hint":"hint_range(0.0, 5.0)","group":"waves"})
    );
    assert_eq!(uniforms[2]["hint"], "repeat_enable");
    assert!(uniforms[2].get("group").is_none());
    assert_eq!(uniforms[3]["type"], "float[4]");
    assert_eq!(uniforms[4]["source"], "global_uniform");

    let stats = &entries["res://hero_stats.tres"];
    assert_eq!(stats["coverage"], "partial");
    assert_eq!(control_names(stats), ["hp", "armor"]);

    // Code with no typed face is governed code.
    assert_eq!(coverage("res://global.gd"), "code");
    assert!(!protected("res://global.gd"));

    // Code Semwright reads but does not rewrite.
    assert_eq!(coverage("res://tools/editor_helper.gd"), "partial");
    assert!(protected("res://tools/editor_helper.gd"));
    let mover = &entries["res://Mover.cs"];
    assert!(mover["protected"].as_bool().unwrap());
    assert_eq!(control_names(mover), ["Speed", "_lanes", "Arrived"]);
    assert_eq!(mover["details"]["language"], "csharp");

    let dialogue = &entries["res://addons/dialogue/"];
    assert_eq!(dialogue["kind"], "addon");
    assert_eq!(dialogue["coverage"], "code");
    assert!(dialogue["protected"].as_bool().unwrap());
    assert_eq!(dialogue["details"]["enabled"], true);

    // Opaque and preserved.
    for path in [
        "res://addons/terrain_3d/",
        "res://terrain_material.tres",
        "res://music.ogg",
        "res://notes/README.md",
        "res://raw/",
    ] {
        assert_eq!(coverage(path), "opaque", "{path}");
        assert!(protected(path), "{path}");
    }
    assert!(!entries.contains_key("res://raw/source.psd"));

    // Opaque entries come first, then partial, then code, then semantic.
    let order: Vec<&str> = map["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["coverage"].as_str().unwrap())
        .collect();
    let rank = |c: &str| {
        ["opaque", "partial", "code", "semantic"]
            .iter()
            .position(|x| *x == c)
    };
    assert!(order.windows(2).all(|w| rank(w[0]) <= rank(w[1])));

    let summary = &map["summary"];
    let total: u64 = ["semantic", "partial", "code", "opaque"]
        .iter()
        .map(|key| summary[key].as_u64().unwrap())
        .sum();
    assert_eq!(total, summary["entries"].as_u64().unwrap());
}

#[test]
fn every_op_the_scan_suggests_exists() {
    let dir = tempfile::tempdir().unwrap();
    existing_project(dir.path());
    let map = scan(dir.path());
    let catalog = Catalog::load().unwrap();
    for entry in map["entries"].as_array().unwrap() {
        for op in entry["ops"].as_array().unwrap() {
            let op = op.as_str().unwrap();
            assert!(catalog.get(op).is_ok(), "{op} is not a Godot capability");
        }
    }
}

#[test]
fn scan_is_bounded_and_reports_what_it_left_out() {
    let dir = tempfile::tempdir().unwrap();
    existing_project(dir.path());
    let map = adoption::scan("harbor", dir.path(), 0, 3).unwrap();
    assert_eq!(map["entries"].as_array().unwrap().len(), 3);
    assert_eq!(
        map["omitted"].as_u64().unwrap() + 3,
        map["summary"]["entries"].as_u64().unwrap()
    );
    assert!(
        map["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["coverage"] == "opaque")
    );
}

#[test]
fn scan_requires_a_godot_project() {
    let dir = tempfile::tempdir().unwrap();
    let error = adoption::scan("empty", dir.path(), 0, 10).unwrap_err();
    assert_eq!(error.code, semwright_types::ErrorCode::NotFound);
}

#[cfg(unix)]
#[test]
fn scan_does_not_follow_links() {
    let dir = tempfile::tempdir().unwrap();
    existing_project(dir.path());
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.gd", b"@export var leaked := 1\n");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
    let map = scan(dir.path());
    let entries = by_path(&map);
    assert_eq!(entries["res://linked"]["kind"], "link");
    assert!(entries["res://linked"]["protected"].as_bool().unwrap());
    assert!(!entries.keys().any(|path| path.contains("secret")));
}

#[test]
fn protected_paths_are_refused_before_reaching_the_editor() {
    for path in [
        "res://addons/dialogue/theme.tres",
        "res://addons/terrain_3d/terrain.gdextension",
        "res://bin/libgame.so",
        "res://bin/game.dll",
        "res://.godot/global_script_class_cache.cfg",
        "res://icon.svg.import",
        "res://project.godot",
        // Spellings that resolve to the same protected places.
        "res://./addons/dialogue/theme.tres",
        "res:///addons/dialogue/theme.tres",
        "res://ADDONS/Dialogue/theme.tres",
        "RES://addons/dialogue/theme.tres",
        "res://addons./dialogue/theme.tres",
        "res://addons /dialogue/theme.tres",
        "res://addons\\dialogue\\theme.tres",
        "res://levels/../addons/dialogue/theme.tres",
        "res://levels/../../outside.tres",
        "res://bin/libgame.SO",
        "res://bin/libgame.so.",
        "res://./.godot/editor/state.cfg",
        "res://./project.godot",
    ] {
        assert!(protected_res_path(path).is_some(), "{path}");
        let error = protected_write_target(
            "driver.godot.resource.patch",
            &json!({"session":"s","path":path,"properties":[]}),
        )
        .unwrap_err();
        assert_eq!(error.code, semwright_types::ErrorCode::PermissionDenied);
        assert!(
            error.message.contains("does not modify"),
            "{}",
            error.message
        );
    }
    for path in [
        "res://levels/one.tscn",
        "res://materials/water.tres",
        "res://player.gd",
        "res://./levels/one.tscn",
        "res://addons_backup/notes.tres",
        "res://my_addons/theme.tres",
    ] {
        assert!(protected_res_path(path).is_none(), "{path}");
        protected_write_target("driver.godot.resource.patch", &json!({"path": path})).unwrap();
    }
    // Duplicating an add-on resource into the project is allowed; overwriting one is not.
    protected_write_target(
        "driver.godot.resource.duplicate",
        &json!({"source":"res://addons/dialogue/theme.tres","destination":"res://ui/theme.tres"}),
    )
    .unwrap();
    assert!(
        protected_write_target(
            "driver.godot.resource.duplicate",
            &json!({"source":"res://ui/theme.tres","destination":"res://addons/dialogue/theme.tres"}),
        )
        .is_err()
    );
    // Reading or referencing add-on content stays possible.
    protected_write_target(
        "driver.godot.scene.instantiate",
        &json!({"scene":"res://addons/dialogue/balloon.tscn","parent":"."}),
    )
    .unwrap();
}

/// Every mutating editor command that names a file must be classified: either its argument is
/// a write target (guarded) or it only reads or references the file. A new command fails here
/// until someone decides which.
#[test]
fn every_mutating_file_argument_is_classified() {
    const REFERENCES: &[(&str, &str)] = &[
        ("driver.godot.asset.reimport", "path"),
        ("driver.godot.asset.reimport_batch", "paths"),
        ("driver.godot.autoload.add", "path"),
        ("driver.godot.project.main_scene", "path"),
        ("driver.godot.scene.open", "path"),
        ("driver.godot.script.attach", "path"),
        ("driver.godot.shader.attach", "path"),
        // NodePath of a replicated property, not a file.
        ("driver.godot.multiplayer.replication.property.add", "path"),
        (
            "driver.godot.multiplayer.replication.property.configure",
            "path",
        ),
        (
            "driver.godot.multiplayer.replication.property.remove",
            "path",
        ),
        // Animation track NodePath, not a file.
        ("driver.godot.animation.track.add", "path"),
    ];
    let catalog = Catalog::load().unwrap();
    for name in catalog.names_for(Route::Plugin) {
        let entry = catalog.get(&name).unwrap();
        if !entry.mutation {
            continue;
        }
        let properties = entry.capability.descriptor.input_schema["properties"]
            .as_object()
            .unwrap();
        for key in ["path", "paths", "destination"] {
            if !properties.contains_key(key) {
                continue;
            }
            let pair = (name.as_str(), key);
            let guarded = WRITE_TARGETS.iter().any(|(n, k)| (*n, *k) == pair);
            let reference = REFERENCES.iter().any(|(n, k)| (*n, *k) == pair);
            assert!(
                guarded ^ reference,
                "{name}.{key} must be listed exactly once as a write target or a reference"
            );
        }
    }
    for (name, key) in WRITE_TARGETS {
        let entry = catalog.get(name).unwrap();
        assert!(entry.mutation, "{name} is not mutating");
        assert!(
            entry.capability.descriptor.input_schema["properties"]
                .get(*key)
                .is_some(),
            "{name} has no {key} argument"
        );
    }
}

#[test]
fn gdscript_public_face_ignores_bodies_and_inner_classes() {
    let face = parse_gdscript(
        "extends Node\n@export var a := 1\nfunc f():\n\t@export var b := 2\nclass X:\n    @export var c := 3\n@export_storage var d: Array[int] = [1, 2]\n@export_enum(\"A\", \"B\") var mode: int = 0\n",
    );
    let names: Vec<_> = face
        .controls
        .iter()
        .map(|control| control["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "d", "mode"]);
    assert_eq!(face.controls[1]["type"], "Array[int]");
    assert_eq!(face.controls[2]["hint"], "@export_enum(\"A\", \"B\")");
    assert!(!face.tool);
}

#[test]
fn csharp_and_shader_faces() {
    let face = parse_csharp(
        "[Tool]\npublic partial class A : Node { [Export] public Godot.Collections.Array<int> Items = new(); }\n",
    );
    assert!(face.tool);
    assert_eq!(face.class_name.as_deref(), Some("A"));
    let face = parse_shader(
        "shader_type spatial;\nuniform vec3 tint = vec3(1.0);\nvoid vertex() { }\nuniform float late;\n",
    );
    assert_eq!(face.uniforms.len(), 2);
    assert_eq!(face.shader_type.as_deref(), Some("spatial"));
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                out.insert(
                    entry.path().display().to_string(),
                    fs::read(entry.path()).unwrap(),
                );
            }
        }
    }
    out
}

/// Operations the editor plugin lets through while a protected scene is open must be real
/// mutating commands; a typo there would silently widen nothing but hide a drift.
#[test]
fn scene_neutral_mutations_are_mutating_commands() {
    let plugin = include_str!("../../../integrations/godot/addons/semwright/plugin.gd");
    let start = plugin.find("const SCENE_NEUTRAL_MUTATIONS := [").unwrap();
    let end = start + plugin[start..].find(']').unwrap();
    let names: Vec<&str> = plugin[start..end].split('"').skip(1).step_by(2).collect();
    assert!(names.len() > 30, "{names:?}");
    let catalog = Catalog::load().unwrap();
    for name in names {
        let entry = catalog
            .get(&format!("driver.godot.{name}"))
            .unwrap_or_else(|_| panic!("{name} is not a Godot capability"));
        assert!(entry.mutation, "{name} is not mutating");
        assert!(
            !["node.", "scene.save", "scene.instantiate", "signal."]
                .iter()
                .any(|prefix| name.starts_with(prefix)),
            "{name} changes the open scene"
        );
    }
}

#[test]
fn a_large_project_is_mapped_in_pages_that_fit_a_frame() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("project.godot"), "config_version=5\n").unwrap();
    let exports: String = (0..40)
        .map(|index| format!("@export var control_number_{index}: float = 1.0\n"))
        .collect();
    for index in 0..400 {
        fs::write(
            dir.path().join(format!("part_{index:03}.gd")),
            format!("extends Node\n{exports}"),
        )
        .unwrap();
    }
    let (mut offset, mut paths, mut pages) = (0, std::collections::BTreeSet::new(), 0);
    loop {
        let map = adoption::scan("harbor", dir.path(), offset, adoption::MAX_ENTRIES).unwrap();
        assert!(map.to_string().len() < semwright_types::MAX_FRAME - 8192);
        let entries = map["entries"].as_array().unwrap();
        paths.extend(entries.iter().map(|entry| entry["path"].to_string()));
        pages += 1;
        let Some(next) = map["next_offset"].as_u64() else {
            assert_eq!(map["omitted"], 0);
            assert_eq!(paths.len() as u64, map["summary"]["entries"]);
            break;
        };
        assert_eq!(next as usize, offset + entries.len());
        offset = next as usize;
    }
    assert!(pages > 1, "the project must not fit in one page");
}
