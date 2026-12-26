//! When the record of past changes has no room left, changes wait for the owner. What only
//! stops something or gives up authority still runs.
#![cfg(unix)]
use async_trait::async_trait;
use semwright_core::{Approval, ApprovalAnswer, Approver, Broker, audit::Audit};
use semwright_policy::{
    Effect, Policy, PolicyConfig, Profile, ProjectPolicy, ProjectRequest, Rule,
};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, Result, Risk, unique_id};
use serde_json::{Value, json};
use std::{collections::BTreeSet, os::unix::fs::OpenOptionsExt, path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

struct Agrees;
#[async_trait]
impl Approver for Agrees {
    async fn approve(&self, _: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        Ok(ApprovalAnswer::Once)
    }
}

async fn call(broker: &Arc<Broker>, command: &str, args: Value) -> Envelope {
    broker
        .clone()
        .execute(
            "session".into(),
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

/// Leave no room in the record of a broker that is running: it counts again when its journal
/// turns over.
async fn fill(broker: &Arc<Broker>, audit: &Path) {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(audit.join("kept-00000000000000000001.jsonl"))
        .unwrap()
        .set_len(1024 * 1024 * 1024)
        .unwrap();
    for _ in 0..400 {
        assert!(call(broker, "jobs.list", json!({})).await.ok);
    }
}

#[tokio::test]
async fn a_full_record_never_keeps_a_run_or_a_permission_going() {
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("audit");
    let broker = Broker::new(
        Policy::new(PolicyConfig {
            profile: Profile::Desktop,
            ..Default::default()
        })
        .unwrap(),
        vec![],
        Audit::open(&audit, 65536, 2).unwrap(),
        Arc::new(Agrees),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker
        .configure_project_policies(&dir.path().join("permissions"))
        .unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    // The broker compares the stored folder with its canonical path.
    let root = std::fs::canonicalize(&work).unwrap();
    let policy =
        ProjectPolicy::start_working("demo", "Demo", root.to_str().unwrap(), Vec::new()).unwrap();
    let projects = broker.projects().unwrap();
    projects.confirm(&policy).unwrap();
    projects.bind("session", "demo", None).unwrap();
    let effects = BTreeSet::from([Effect::ModifyFile]);
    let request = ProjectRequest {
        command: "blender.scene.save",
        risk: Risk::Mutating,
        app: Some("org.blender.Blender"),
        provider: "driver:blender",
        provider_version: Some("1.1.0"),
        typed: true,
        path: Some("robot.blend"),
        effects: &effects,
    };
    let rule = Rule::from_request(&request, "save-scenes", "approval card", 1).unwrap();
    projects.remember("demo", rule).unwrap();
    let night = json!({"max_minutes":60,"max_operations":100,"max_consecutive_failures":3});
    let started = call(&broker, "run.start", night.clone()).await;
    assert!(started.ok, "{started:?}");

    fill(&broker, &audit).await;
    let refused = call(&broker, "run.start", night).await;
    assert_eq!(refused.error.unwrap().code, ErrorCode::ResourceExhausted);
    let revoked = call(
        &broker,
        "permissions.revoke",
        json!({"rules":["save-scenes"]}),
    )
    .await;
    assert!(revoked.ok, "{revoked:?}");
    let active = projects.active("session").unwrap().policy;
    assert!(active.rules.is_empty());
    let stopped = call(&broker, "run.stop", json!({})).await;
    assert!(stopped.ok, "{stopped:?}");
    // Both are on record.
    let changes = call(&broker, "audit.tail", json!({"limit":2,"changes":true})).await;
    let events = changes.data.unwrap()["events"].clone();
    assert_eq!(events[0]["command"], "permissions.revoke");
    assert_eq!(events[1]["command"], "run.stop");
}
