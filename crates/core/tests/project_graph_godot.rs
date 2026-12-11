//! Real Godot headless simulation of the Project Graph A/B scenario.
//!
//! Godot writes and re-saves a scene through `ResourceSaver`, exactly as an agent-driven editor
//! session would, and the Broker's `project.asset.*` routes must keep one logical identity, report
//! honestly how the file changed (in place or by atomic replacement), refuse duplicate registers,
//! reject stale `expected_revision` retries and enforce the explicit 4 MiB ceiling.
//!
//! Requires `SEMWRIGHT_TEST_GODOT_BIN`; run with
//! `cargo test -p semwright-core --test project_graph_godot -- --ignored`.
#![cfg(target_os = "linux")]

use semwright_backends::fake::FakeDesktop;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, unique_id};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const SAVE_SCRIPT: &str = r#"extends SceneTree

func _init() -> void:
	var label := OS.get_environment("SEMWRIGHT_SCENE_LABEL")
	var root := Node3D.new()
	root.name = label
	var mesh := MeshInstance3D.new()
	mesh.name = "Body_" + label
	root.add_child(mesh)
	mesh.owner = root
	var packed := PackedScene.new()
	var packed_err := packed.pack(root)
	var err := ResourceSaver.save(packed, "res://level.tscn") if packed_err == OK else packed_err
	print("SEMWRIGHT_GODOT_SAVE ", label, " ", err)
	root.free()
	quit(0 if err == OK else 1)
"#;

fn godot_bin() -> PathBuf {
    PathBuf::from(
        std::env::var_os("SEMWRIGHT_TEST_GODOT_BIN")
            .expect("SEMWRIGHT_TEST_GODOT_BIN must point at a Godot 4 binary"),
    )
}

fn godot_save(project: &Path, label: &str) {
    let output = Command::new(godot_bin())
        .args(["--headless", "--path"])
        .arg(project)
        .args(["--script", "res://semwright_save.gd"])
        .env("SEMWRIGHT_SCENE_LABEL", label)
        .output()
        .expect("launch Godot");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("godot[{label}] stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(output.status.success(), "Godot save failed for {label}");
    assert!(
        stdout.contains(&format!("SEMWRIGHT_GODOT_SAVE {label} 0")),
        "Godot did not report a successful save for {label}"
    );
    for marker in ["SCRIPT ERROR:", "Parse Error:"] {
        assert!(!stderr.contains(marker), "Godot reported {marker}");
    }
}

fn broker(root: &Path, state: &Path) -> Arc<Broker> {
    let config = PolicyConfig {
        allow: ["project.manage"].into_iter().map(String::from).collect(),
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: root.to_owned(),
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(&state.parent().unwrap().join("audit-godot"), 65_536, 2).unwrap();
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![Arc::new(FakeDesktop::new())],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-godot"}),
        true,
    )
    .unwrap();
    broker
        .configure_project_graphs(state, "os-user-v1:fixture:godot".into())
        .unwrap();
    broker
}

async fn call(broker: &Arc<Broker>, session: &str, command: &str, args: Value) -> Envelope {
    broker
        .clone()
        .execute(
            session.into(),
            unique_id(),
            ExecuteRequest {
                command: command.into(),
                args,
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await
}

fn ok_contract(envelope: Envelope) -> Value {
    assert!(envelope.ok, "{envelope:?}");
    envelope.data.unwrap()["result"]["contract"].clone()
}

#[tokio::test]
#[ignore = "requires SEMWRIGHT_TEST_GODOT_BIN (run by the project-graph-godot workflow)"]
async fn godot_saved_scene_keeps_one_identity_and_reports_how_it_changed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let state = temp.path().join("project-state");
    std::fs::write(
        root.join("project.godot"),
        "config_version=5\n\n[application]\nconfig/name=\"Semwright Project Graph A/B\"\n",
    )
    .unwrap();
    std::fs::write(root.join("semwright_save.gd"), SAVE_SCRIPT).unwrap();

    godot_save(&root, "First");
    let broker = broker(&root, &state);
    let session = unique_id();
    let created = call(
        &broker,
        &session,
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let project = created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned();
    let register = json!({
        "root":"workspace",
        "project":project,
        "label":"level",
        "resource_type":"godot.scene",
        "path":"level.tscn"
    });

    let first = ok_contract(
        call(
            &broker,
            &session,
            "project.asset.register",
            register.clone(),
        )
        .await,
    );
    println!("register: {first}");
    assert_eq!(first["observation"], "observed");
    assert_eq!(first["revision_basis"], "observed");
    assert_eq!(first["observation_limit_bytes"], json!(4 * 1024 * 1024));
    let identity = first["identity"].as_str().unwrap().to_owned();

    // A late/retried register for the same scene must not mint a second identity.
    let retry = call(&broker, &session, "project.asset.register", register).await;
    let error = retry.error.expect("duplicate register must fail");
    assert_eq!(error.code, ErrorCode::Conflict, "{error:?}");
    assert!(error.message.contains(&identity), "{error:?}");

    // Godot re-saves the scene with different content.
    godot_save(&root, "Second");
    let reconciled = ok_contract(
        call(
            &broker,
            &session,
            "project.asset.reconcile",
            json!({"root":"workspace","project":project,"asset":identity,"expected_revision":first["revision"]}),
        )
        .await,
    );
    println!("reconcile after Godot re-save: {reconciled}");
    assert_eq!(reconciled["identity"], json!(identity));
    let current = match reconciled["observation"].as_str().unwrap() {
        "observed" => {
            println!("SEMWRIGHT_GODOT_SAVE_MODE in_place");
            reconciled
        }
        "instance_replaced" => {
            println!("SEMWRIGHT_GODOT_SAVE_MODE atomic_replacement");
            assert_eq!(reconciled["revision_basis"], "estimated");
            assert_eq!(reconciled["next_action"], "project.asset.rebind");
            assert_eq!(reconciled["revision"], first["revision"]);
            let rebound = ok_contract(
                call(
                    &broker,
                    &session,
                    "project.asset.rebind",
                    json!({
                        "root":"workspace",
                        "project":project,
                        "asset":identity,
                        "path":"level.tscn",
                        "expected_generation":reconciled["binding_generation"],
                        "expected_revision":reconciled["revision"],
                        "reason":"Godot saved by atomic replacement"
                    }),
                )
                .await,
            );
            println!("rebind: {rebound}");
            rebound
        }
        other => panic!("unexpected observation after Godot re-save: {other}"),
    };
    assert_eq!(current["identity"], json!(identity));
    assert_eq!(current["observation"], "observed");
    assert_eq!(current["revision_basis"], "observed");
    assert_ne!(current["revision"], first["revision"]);
    assert_ne!(current["content_digest"], first["content_digest"]);

    // A late retry still carrying the first revision must be refused and change nothing.
    let late = call(
        &broker,
        &session,
        "project.asset.rename",
        json!({"root":"workspace","project":project,"asset":identity,"label":"late","expected_revision":first["revision"]}),
    )
    .await;
    assert_eq!(late.error.unwrap().code, ErrorCode::Conflict);

    // The explicit ceiling: a Godot-adjacent asset one byte over 4 MiB is refused loudly.
    std::fs::write(root.join("huge.res"), vec![0u8; 4 * 1024 * 1024 + 1]).unwrap();
    let huge = call(
        &broker,
        &session,
        "project.asset.register",
        json!({"root":"workspace","project":project,"label":"huge","resource_type":"godot.resource","path":"huge.res"}),
    )
    .await;
    assert_eq!(huge.error.unwrap().code, ErrorCode::ResourceExhausted);

    let listed = call(
        &broker,
        &session,
        "project.query",
        json!({"root":"workspace","project":project,"limit":50}),
    )
    .await;
    assert!(listed.ok, "{listed:?}");
    let items = listed.data.unwrap()["result"]["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1, "{items}");
}
