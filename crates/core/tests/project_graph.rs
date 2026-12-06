use semwright_backends::fake::FakeDesktop;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, unique_id};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

fn broker(root: &Path, state: &Path, audit_name: &str, principal: &str) -> Arc<Broker> {
    let config = PolicyConfig {
        allow: ["project.manage", "workflow.record"]
            .into_iter()
            .map(String::from)
            .collect(),
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: root.to_owned(),
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(&state.parent().unwrap().join(audit_name), 65_536, 2).unwrap();
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![Arc::new(FakeDesktop::new())],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-broker"}),
        true,
    )
    .unwrap();
    broker
        .configure_project_graphs(state, principal.into())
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

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let root = std::fs::canonicalize(root).unwrap();
    let state = temp.path().join("project-state");
    (temp, root, state)
}

#[cfg(target_os = "linux")]
async fn create_file_project(broker: &Arc<Broker>, session: &str) -> String {
    let response = call(
        broker,
        session,
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(response.ok, "{response:?}");
    response.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[cfg(target_os = "linux")]
async fn register_file(broker: &Arc<Broker>, session: &str, project: &str, path: &str) -> Value {
    let response = call(
        broker,
        session,
        "project.asset.register",
        json!({
            "root":"workspace", "project":project, "label":path,
            "resource_type":"fixture", "path":path
        }),
    )
    .await;
    assert!(response.ok, "{response:?}");
    let result = response.data.unwrap()["result"].clone();
    println!("register {path}: {result}");
    result
}

#[cfg(target_os = "linux")]
async fn reconcile_file(broker: &Arc<Broker>, session: &str, project: &str, asset: &str) -> Value {
    let response = call(
        broker,
        session,
        "project.asset.reconcile",
        json!({"root":"workspace", "project":project, "asset":asset}),
    )
    .await;
    assert!(response.ok, "{response:?}");
    let result = response.data.unwrap()["result"].clone();
    println!("reconcile {asset}: {result}");
    result
}

#[cfg(target_os = "linux")]
async fn revision_bytes(
    broker: &Arc<Broker>,
    session: &str,
    project: &str,
    asset: &str,
    revision: &str,
) -> String {
    let response = call(
        broker,
        session,
        "project.revisions",
        json!({"root":"workspace", "project":project, "asset":asset}),
    )
    .await;
    assert!(response.ok, "{response:?}");
    let data = response.data.unwrap();
    let revisions = data["result"]["revisions"].as_array().unwrap();
    let entry = revisions
        .iter()
        .find(|item| item["pin"]["revision"] == revision)
        .unwrap_or_else(|| panic!("revision {revision} missing: {data}"));
    assert_eq!(entry["pin"]["equivalence"], "exact_bytes");
    entry["pin"]["fingerprint"]["bytes"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[cfg(target_os = "linux")]
fn keyed_registration_args(project: &str, path: &str, key: &str) -> Value {
    json!({
        "root":"workspace", "project":project, "label":"asset",
        "resource_type":"fixture", "path":path,
        "idempotency_key":key, "allow_store_upgrade":true
    })
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_rejects_invalid_keys_before_creating_assets() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-keyed-invalid",
        "os-user-v1:fixture:keyed-invalid",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    for key in ["".to_owned(), "contains space".to_owned(), "x".repeat(129)] {
        let result = call(
            &broker,
            &session,
            "project.asset.register",
            keyed_registration_args(&project, "asset.bin", &key),
        )
        .await;
        assert_eq!(result.error.unwrap().code, ErrorCode::InvalidArgument);
    }
    let mut missing_key = keyed_registration_args(&project, "asset.bin", "valid");
    missing_key
        .as_object_mut()
        .unwrap()
        .remove("idempotency_key");
    let result = call(&broker, &session, "project.asset.register", missing_key).await;
    assert_eq!(result.error.unwrap().code, ErrorCode::InvalidArgument);
    let query = call(
        &broker,
        &session,
        "project.query",
        json!({"root":"workspace", "project":project}),
    )
    .await;
    assert!(query.ok, "{query:?}");
    assert!(
        query.data.unwrap()["result"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "linux")]
async fn asset_revisions(broker: &Arc<Broker>, session: &str, project: &str, asset: &str) -> Value {
    let result = call(
        broker,
        session,
        "project.revisions",
        json!({"root":"workspace", "project":project, "asset":asset}),
    )
    .await;
    assert!(result.ok, "{result:?}");
    result.data.unwrap()["result"].clone()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_replays_across_restart_without_new_revision() {
    let (_temp, root, state) = fixture();
    let path = root.join("asset.bin");
    std::fs::write(&path, b"first").unwrap();
    let first = broker(
        &root,
        &state,
        "audit-keyed-first",
        "os-user-v1:fixture:keyed",
    );
    let session = unique_id();
    let project = create_file_project(&first, &session).await;
    let args = keyed_registration_args(&project, "asset.bin", "retry-key-1");
    let created = call(&first, &session, "project.asset.register", args.clone()).await;
    assert!(created.ok, "{created:?}");
    let original = created.data.unwrap()["result"].clone();
    println!("keyed registration created: {original}");
    assert_eq!(original["registration"]["status"], "created");
    let asset = original["asset"]["id"].as_str().unwrap().to_owned();
    let revision = original["latest_revision"].as_str().unwrap().to_owned();
    assert_eq!(
        original["registration"]["original_observation"]["revision"],
        revision
    );
    let history = asset_revisions(&first, &session, &project, &asset).await;
    assert_eq!(history["revisions"].as_array().unwrap().len(), 1);
    let snapshot = history["snapshot"].clone();

    std::fs::write(&path, b"other").unwrap();
    drop(first);
    let reopened = broker(
        &root,
        &state,
        "audit-keyed-reopen",
        "os-user-v1:fixture:keyed",
    );
    let next_session = unique_id();
    let mut retry_args = args;
    retry_args["max_bytes"] = json!(4_194_304);
    retry_args["allow_store_upgrade"] = json!(false);
    let replay = call(
        &reopened,
        &next_session,
        "project.asset.register",
        retry_args,
    )
    .await;
    assert!(replay.ok, "{replay:?}");
    let result = replay.data.unwrap()["result"].clone();
    println!("keyed registration replay: {result}");
    assert_eq!(result["registration"]["status"], "already_applied");
    assert_eq!(result["asset"]["id"], asset);
    assert_eq!(
        result["registration"]["original_observation"]["revision"],
        revision
    );
    assert_eq!(result["observation"]["status"], "not_observed");
    assert_eq!(result["observation"]["reason"], "idempotent_replay");
    assert_eq!(result["knowledge"]["freshness"], "unknown");
    assert_eq!(result["knowledge"]["requires_reconcile"], true);
    let after = asset_revisions(&reopened, &next_session, &project, &asset).await;
    assert_eq!(after["snapshot"], snapshot);
    assert_eq!(after["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(after["revisions"][0]["pin"]["revision"], revision);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_conflicts_on_changed_arguments() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-keyed-conflict",
        "os-user-v1:fixture:keyed-conflict",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let args = keyed_registration_args(&project, "asset.bin", "retry-key-2");
    let first = call(&broker, &session, "project.asset.register", args.clone()).await;
    assert!(first.ok, "{first:?}");
    let asset = first.data.unwrap()["result"]["asset"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = asset_revisions(&broker, &session, &project, &asset).await;

    let mut changed = args;
    changed["max_bytes"] = json!(1);
    let conflict = call(&broker, &session, "project.asset.register", changed).await;
    assert_eq!(conflict.error.unwrap().code, ErrorCode::Conflict);
    let after = asset_revisions(&broker, &session, &project, &asset).await;
    assert_eq!(after["snapshot"], before["snapshot"]);
    assert_eq!(after["revisions"], before["revisions"]);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_rechecks_current_filesystem_authority() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let authorized = broker(
        &root,
        &state,
        "audit-keyed-authorized",
        "os-user-v1:fixture:keyed-authority",
    );
    let session = unique_id();
    let project = create_file_project(&authorized, &session).await;
    let args = keyed_registration_args(&project, "asset.bin", "retry-key-authority");
    let first = call(
        &authorized,
        &session,
        "project.asset.register",
        args.clone(),
    )
    .await;
    assert!(first.ok, "{first:?}");
    let asset = first.data.unwrap()["result"]["asset"]["id"].clone();

    let config = PolicyConfig {
        allow: ["project.manage"].into_iter().map(String::from).collect(),
        ..Default::default()
    };
    let audit = Audit::open(
        &state.parent().unwrap().join("audit-keyed-revoked"),
        65_536,
        2,
    )
    .unwrap();
    let revoked = Broker::new(
        Policy::new(config).unwrap(),
        vec![Arc::new(FakeDesktop::new())],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-keyed-revoked"}),
        true,
    )
    .unwrap();
    revoked
        .configure_project_graphs(&state, "os-user-v1:fixture:keyed-authority".into())
        .unwrap();
    let denied = call(
        &revoked,
        &unique_id(),
        "project.asset.register",
        args.clone(),
    )
    .await;
    assert!(!denied.ok);
    assert!(denied.data.is_none());
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
    let mut changed = args.clone();
    changed["label"] = json!("different");
    let denied_mismatch = call(&revoked, &unique_id(), "project.asset.register", changed).await;
    assert!(!denied_mismatch.ok);
    assert!(denied_mismatch.data.is_none());
    assert_eq!(denied_mismatch.error.unwrap().code, ErrorCode::PolicyDenied);
    let replay = call(&authorized, &session, "project.asset.register", args).await;
    assert!(replay.ok, "{replay:?}");
    let result = replay.data.unwrap()["result"].clone();
    assert_eq!(result["registration"]["status"], "already_applied");
    assert_eq!(result["asset"]["id"], asset);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_requires_explicit_v1_store_upgrade() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-keyed-upgrade",
        "os-user-v1:fixture:keyed-upgrade",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let mut args = keyed_registration_args(&project, "asset.bin", "retry-key-3");
    args.as_object_mut().unwrap().remove("allow_store_upgrade");
    let denied = call(&broker, &session, "project.asset.register", args).await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::Unsupported);
    let query = call(
        &broker,
        &session,
        "project.query",
        json!({"root":"workspace", "project":project}),
    )
    .await;
    assert!(query.ok, "{query:?}");
    assert!(
        query.data.unwrap()["result"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_preserves_unobserved_result_and_collected_key() {
    let (_temp, root, state) = fixture();
    let broker = broker(
        &root,
        &state,
        "audit-keyed-gc",
        "os-user-v1:fixture:keyed-gc",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let args = keyed_registration_args(&project, "later.bin", "retry-key-4");
    let first = call(&broker, &session, "project.asset.register", args.clone()).await;
    assert!(first.ok, "{first:?}");
    let original = first.data.unwrap()["result"].clone();
    let asset = original["asset"]["id"].as_str().unwrap().to_owned();
    assert!(original["latest_revision"].is_null());
    assert_eq!(
        original["registration"]["original_observation"]["reason"],
        "not_found"
    );

    std::fs::write(root.join("later.bin"), b"now present").unwrap();
    let replay = call(&broker, &session, "project.asset.register", args.clone()).await;
    assert!(replay.ok, "{replay:?}");
    let replay = replay.data.unwrap()["result"].clone();
    assert_eq!(replay["registration"]["status"], "already_applied");
    assert_eq!(
        replay["registration"]["original_observation"]["reason"],
        "not_found"
    );
    assert!(replay["latest_revision"].is_null());
    assert!(
        asset_revisions(&broker, &session, &project, &asset).await["revisions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let tombstone = call(
        &broker,
        &session,
        "project.asset.tombstone",
        json!({"root":"workspace", "project":project, "asset":asset}),
    )
    .await;
    assert!(tombstone.ok, "{tombstone:?}");
    let collected = call(
        &broker,
        &session,
        "project.gc.collect",
        json!({"root":"workspace", "project":project, "assets":[asset]}),
    )
    .await;
    assert!(collected.ok, "{collected:?}");
    let denied = call(&broker, &session, "project.asset.register", args).await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
    let query = call(
        &broker,
        &session,
        "project.query",
        json!({"root":"workspace", "project":project}),
    )
    .await;
    assert!(query.ok, "{query:?}");
    assert!(
        query.data.unwrap()["result"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        std::fs::read(root.join("later.bin")).unwrap(),
        b"now present"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_stale_store_requires_reopen() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let first = broker(
        &root,
        &state,
        "audit-keyed-writer",
        "os-user-v1:fixture:keyed-race",
    );
    let stale = broker(
        &root,
        &state,
        "audit-keyed-stale",
        "os-user-v1:fixture:keyed-race",
    );
    let session = unique_id();
    let project = create_file_project(&first, &session).await;
    let initial_query = call(
        &stale,
        &session,
        "project.query",
        json!({"root":"workspace", "project":project}),
    )
    .await;
    assert!(initial_query.ok, "{initial_query:?}");
    let args = keyed_registration_args(&project, "asset.bin", "retry-key-5");
    let created = call(&first, &session, "project.asset.register", args.clone()).await;
    assert!(created.ok, "{created:?}");
    let asset = created.data.unwrap()["result"]["asset"]["id"].clone();

    let stale_result = call(&stale, &session, "project.asset.register", args.clone()).await;
    assert_eq!(stale_result.error.unwrap().code, ErrorCode::Conflict);
    drop(stale);
    let reopened = broker(
        &root,
        &state,
        "audit-keyed-fresh",
        "os-user-v1:fixture:keyed-race",
    );
    let replay = call(&reopened, &unique_id(), "project.asset.register", args).await;
    assert!(replay.ok, "{replay:?}");
    let result = replay.data.unwrap()["result"].clone();
    assert_eq!(result["registration"]["status"], "already_applied");
    assert_eq!(result["asset"]["id"], asset);
    let query = call(
        &reopened,
        &unique_id(),
        "project.query",
        json!({"root":"workspace", "project":project}),
    )
    .await;
    assert!(query.ok, "{query:?}");
    assert_eq!(
        query.data.unwrap()["result"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idempotent_registration_distinct_keys_and_legacy_calls_remain_distinct() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("asset.bin"), b"fixture").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-keyed-distinct",
        "os-user-v1:fixture:keyed-distinct",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let args = keyed_registration_args(&project, "asset.bin", "retry-key-6");
    let first = call(&broker, &session, "project.asset.register", args.clone()).await;
    assert!(first.ok, "{first:?}");
    let first_id = first.data.unwrap()["result"]["asset"]["id"].clone();
    let mut other = args.clone();
    other["idempotency_key"] = json!("retry-key-7");
    other.as_object_mut().unwrap().remove("allow_store_upgrade");
    let second = call(&broker, &session, "project.asset.register", other).await;
    assert!(second.ok, "{second:?}");
    let second_id = second.data.unwrap()["result"]["asset"]["id"].clone();
    assert_ne!(first_id, second_id);
    let mut legacy = args;
    legacy.as_object_mut().unwrap().remove("idempotency_key");
    legacy
        .as_object_mut()
        .unwrap()
        .remove("allow_store_upgrade");
    let third = call(&broker, &session, "project.asset.register", legacy).await;
    assert!(third.ok, "{third:?}");
    let third_id = third.data.unwrap()["result"]["asset"]["id"].clone();
    assert_ne!(first_id, third_id);
    assert_ne!(second_id, third_id);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn register_at_exact_observation_limit_records_revision() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("limit.bin"), vec![0x41; 4_194_304]).unwrap();
    let broker = broker(&root, &state, "audit-limit", "os-user-v1:fixture:limit");
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;

    let result = register_file(&broker, &session, &project, "limit.bin").await;
    assert!(result["latest_revision"].as_str().is_some(), "{result}");
    assert_eq!(result["knowledge"]["existence"], "present");
    assert_eq!(result["knowledge"]["verification"], "UNKNOWN");
    assert_eq!(result["observation"]["status"], "observed", "{result}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn register_above_observation_limit_preserves_identity_and_reports_reason() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("large.bin"), vec![0x42; 4_194_305]).unwrap();
    let broker = broker(&root, &state, "audit-large", "os-user-v1:fixture:large");
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;

    let result = register_file(&broker, &session, &project, "large.bin").await;
    assert!(result["asset"]["id"].as_str().is_some(), "{result}");
    assert!(result["latest_revision"].is_null(), "{result}");
    assert_eq!(result["knowledge"]["requires_reconcile"], true);
    assert_eq!(result["observation"]["status"], "not_observed", "{result}");
    assert_eq!(result["observation"]["reason"], "read_limit_exceeded");
    assert_eq!(result["observation"]["limit_bytes"], 4_194_304);
    assert_eq!(
        result["observation"]["next_action"],
        "rebind_when_observable"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reconcile_at_exact_observation_limit_records_new_unapproved_revision() {
    let (_temp, root, state) = fixture();
    let path = root.join("growing.bin");
    std::fs::write(&path, b"first revision").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-reconcile-limit",
        "os-user-v1:fixture:reconcile-limit",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "growing.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    let initial_revision = initial["latest_revision"].as_str().unwrap();

    std::fs::write(&path, vec![0x43; 4_194_304]).unwrap();
    let result = reconcile_file(&broker, &session, &project, asset).await;
    let revision = result["latest_revision"].as_str().unwrap();
    assert_ne!(revision, initial_revision, "{result}");
    assert_eq!(result["knowledge"]["existence"], "present");
    assert_eq!(result["knowledge"]["verification"], "UNKNOWN");
    assert_eq!(result["observation"]["status"], "observed", "{result}");
    assert_eq!(
        revision_bytes(&broker, &session, &project, asset, revision).await,
        "95089da17de75fb26a2ce27e1ed429b42d29c42917d69ad329b17e21f3351492"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reconcile_above_observation_limit_reports_failure_and_keeps_last_revision() {
    let (_temp, root, state) = fixture();
    let path = root.join("growing.bin");
    std::fs::write(&path, b"first revision").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-reconcile-large",
        "os-user-v1:fixture:reconcile-large",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "growing.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    let initial_revision = initial["latest_revision"].as_str().unwrap();

    std::fs::write(&path, vec![0x44; 4_194_305]).unwrap();
    let result = reconcile_file(&broker, &session, &project, asset).await;
    assert_eq!(result["latest_revision"], initial_revision);
    assert_eq!(result["knowledge"]["requires_reconcile"], true);
    assert_eq!(result["observation"]["status"], "not_observed", "{result}");
    assert_eq!(result["observation"]["reason"], "read_limit_exceeded");
    assert_eq!(result["observation"]["limit_bytes"], 4_194_304);
    assert_eq!(
        result["observation"]["next_action"],
        "reconcile_when_within_limit"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reconcile_above_limit_on_unbound_asset_reports_no_new_revision() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("large.bin"), vec![0x45; 4_194_305]).unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-unbound-large",
        "os-user-v1:fixture:unbound-large",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "large.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    assert!(initial["latest_revision"].is_null(), "{initial}");

    let result = reconcile_file(&broker, &session, &project, asset).await;
    assert!(result["latest_revision"].is_null(), "{result}");
    assert_eq!(result["observation"]["status"], "not_observed", "{result}");
    assert_eq!(result["observation"]["reason"], "read_limit_exceeded");
    assert_eq!(result["observation"]["limit_bytes"], 4_194_304);
    assert_eq!(
        result["observation"]["next_action"],
        "rebind_when_observable"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn register_reports_the_caller_selected_observation_limit() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("small.bin"), b"12345").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-small-limit",
        "os-user-v1:fixture:small-limit",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let response = call(
        &broker,
        &session,
        "project.asset.register",
        json!({
            "root":"workspace", "project":project, "label":"small",
            "resource_type":"fixture", "path":"small.bin", "max_bytes":4
        }),
    )
    .await;
    assert!(response.ok, "{response:?}");
    let result = &response.data.unwrap()["result"];
    assert!(result["latest_revision"].is_null(), "{result}");
    assert_eq!(result["observation"]["status"], "not_observed", "{result}");
    assert_eq!(result["observation"]["reason"], "read_limit_exceeded");
    assert_eq!(result["observation"]["limit_bytes"], 4);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn unobserved_registration_requires_explicit_rebind_before_first_revision() {
    let (_temp, root, state) = fixture();
    let broker = broker(
        &root,
        &state,
        "audit-unobserved",
        "os-user-v1:fixture:unobserved",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "later.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    assert!(initial["latest_revision"].is_null(), "{initial}");
    assert_eq!(
        initial["observation"]["status"], "not_observed",
        "{initial}"
    );
    assert_eq!(initial["observation"]["reason"], "not_found");
    assert_eq!(
        initial["observation"]["next_action"],
        "rebind_when_observable"
    );

    std::fs::write(root.join("later.bin"), b"first observable bytes").unwrap();
    let pending = reconcile_file(&broker, &session, &project, asset).await;
    assert!(pending["latest_revision"].is_null(), "{pending}");
    assert_eq!(pending["knowledge"]["requires_reconcile"], true);
    assert_eq!(pending["observation"]["reason"], "identity_unbound");
    assert_eq!(
        pending["observation"]["next_action"],
        "rebind_when_observable"
    );
    let rebound = call(
        &broker,
        &session,
        "project.asset.rebind",
        json!({
            "root":"workspace", "project":project, "asset":asset,
            "expected_generation":1, "path":"later.bin", "reason":"first observation"
        }),
    )
    .await;
    assert!(rebound.ok, "{rebound:?}");
    let result = &rebound.data.unwrap()["result"];
    assert_eq!(result["binding_generation"], 2);
    assert!(result["latest_revision"].as_str().is_some(), "{result}");
    assert_eq!(result["knowledge"]["verification"], "UNKNOWN");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn external_replacement_requires_rebind_even_for_identical_bytes() {
    let (_temp, root, state) = fixture();
    let path = root.join("asset.bin");
    let replacement = root.join("replacement.bin");
    std::fs::write(&path, b"identical bytes").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-replacement",
        "os-user-v1:fixture:replacement",
    );
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "asset.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    let initial_revision = initial["latest_revision"].as_str().unwrap();

    std::fs::write(&replacement, b"identical bytes").unwrap();
    std::fs::rename(&replacement, &path).unwrap();
    let pending = reconcile_file(&broker, &session, &project, asset).await;
    assert_eq!(pending["latest_revision"], initial_revision);
    assert_eq!(pending["knowledge"]["existence"], "unknown");
    assert_eq!(pending["knowledge"]["requires_reconcile"], true);
    assert_eq!(
        pending["observation"]["reason"], "continuity_unproven",
        "{pending}"
    );
    assert_eq!(
        pending["observation"]["next_action"],
        "rebind_if_replacement_confirmed"
    );

    let wrong_generation = call(
        &broker,
        &session,
        "project.asset.rebind",
        json!({
            "root":"workspace", "project":project, "asset":asset,
            "expected_generation":2, "path":"asset.bin", "reason":"external replacement"
        }),
    )
    .await;
    assert_eq!(wrong_generation.error.unwrap().code, ErrorCode::Conflict);

    let rebound = call(
        &broker,
        &session,
        "project.asset.rebind",
        json!({
            "root":"workspace", "project":project, "asset":asset,
            "expected_generation":1, "path":"asset.bin", "reason":"external replacement"
        }),
    )
    .await;
    assert!(rebound.ok, "{rebound:?}");
    let result = &rebound.data.unwrap()["result"];
    assert_eq!(result["binding_generation"], 2);
    assert!(result["latest_revision"].as_str().is_some(), "{result}");
    assert_ne!(result["latest_revision"], initial_revision);
    assert_eq!(result["knowledge"]["verification"], "UNKNOWN");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn inspect_does_not_confirm_content_changed_with_same_size_and_mtime() {
    let (_temp, root, state) = fixture();
    let path = root.join("same-metadata.bin");
    std::fs::write(&path, b"AAAA").unwrap();
    let broker = broker(&root, &state, "audit-inspect", "os-user-v1:fixture:inspect");
    let session = unique_id();
    let project = create_file_project(&broker, &session).await;
    let initial = register_file(&broker, &session, &project, "same-metadata.bin").await;
    let asset = initial["asset"]["id"].as_str().unwrap();
    let initial_revision = initial["latest_revision"].as_str().unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

    std::fs::write(&path, b"BBBB").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    assert_eq!(metadata.len(), 4);
    assert_eq!(metadata.modified().unwrap(), modified);
    assert_eq!(std::fs::read(&path).unwrap(), b"BBBB");
    let inspected = call(
        &broker,
        &session,
        "project.asset.inspect",
        json!({"root":"workspace", "project":project, "asset":asset}),
    )
    .await;
    assert!(inspected.ok, "{inspected:?}");
    let result = &inspected.data.unwrap()["result"];
    println!("inspect same-metadata.bin: {result}");
    assert_eq!(result["latest_revision"], initial_revision);
    assert_eq!(
        result["content_observation"]["status"], "not_revalidated",
        "{result}"
    );
    assert_eq!(
        result["content_observation"]["last_observed_revision"],
        initial_revision
    );
    assert_eq!(result["knowledge"]["freshness"], "unknown", "{result}");
    assert_eq!(result["knowledge"]["requires_reconcile"], true);

    let observed = reconcile_file(&broker, &session, &project, asset).await;
    assert_ne!(observed["latest_revision"], initial_revision);
    assert_eq!(observed["knowledge"]["verification"], "UNKNOWN");
    let new_revision = observed["latest_revision"].as_str().unwrap();
    assert_eq!(
        revision_bytes(&broker, &session, &project, asset, initial_revision).await,
        "63c1dd951ffedf6f7fd968ad4efa39b8ed584f162f46e715114ee184f8de9201"
    );
    assert_eq!(
        revision_bytes(&broker, &session, &project, asset, new_revision).await,
        "4a8d8134f29b0b7b60c126f5532bc9f5d9bb73037373cf6fb872d81f1dcefdfd"
    );
}

#[tokio::test]
async fn project_routes_reenter_broker_policy_and_survive_session_rotation() {
    let (_temp, root, state) = fixture();
    let broker = broker(&root, &state, "audit-one", "os-user-v1:fixture:one");
    let first_session = unique_id();

    let created = call(
        &broker,
        &first_session,
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let project = created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned();

    let first = call(
        &broker,
        &first_session,
        "project.query",
        json!({"root":"workspace","project":project,"limit":10}),
    )
    .await;
    assert!(first.ok, "{first:?}");
    assert_eq!(first.data.unwrap()["result"]["items"], json!([]));

    let second_session = unique_id();
    let second = call(
        &broker,
        &second_session,
        "project.query",
        json!({"root":"workspace","project":project,"limit":10}),
    )
    .await;
    assert!(second.ok, "{second:?}");

    let denied = call(
        &broker,
        &second_session,
        "project.query",
        json!({"root":"not-granted","project":project}),
    )
    .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);

    broker.revoke_session(&first_session);
    let after_revoke = call(
        &broker,
        &second_session,
        "project.query",
        json!({"root":"workspace","project":project}),
    )
    .await;
    assert!(after_revoke.ok, "{after_revoke:?}");
}

#[tokio::test]
async fn private_project_store_is_bound_to_durable_principal_not_client_ids() {
    let (_temp, root, state) = fixture();
    let first = broker(&root, &state, "audit-owner", "os-user-v1:fixture:owner");
    let created = call(
        &first,
        &unique_id(),
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let project = created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned();

    let other = broker(&root, &state, "audit-other", "os-user-v1:fixture:other");
    let denied = call(
        &other,
        &unique_id(),
        "project.query",
        json!({"root":"workspace","project":project}),
    )
    .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn project_service_requires_host_configuration_and_exposes_no_receipt_admission_command() {
    let (_temp, root, state) = fixture();
    let config = PolicyConfig {
        allow: ["project.manage"].into_iter().map(String::from).collect(),
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: root,
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(
        &state.parent().unwrap().join("audit-unconfigured"),
        65_536,
        2,
    )
    .unwrap();
    let unconfigured = Broker::new(
        Policy::new(config).unwrap(),
        vec![],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"unconfigured-project-graph"}),
        true,
    )
    .unwrap();
    let unavailable = call(
        &unconfigured,
        &unique_id(),
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert_eq!(unavailable.error.unwrap().code, ErrorCode::Unavailable);

    assert!(unconfigured.describe("project.receipt.admit").is_err());
    assert!(unconfigured.describe("project.revision.admit").is_err());
    assert!(unconfigured.describe("project.rebuild.execute").is_err());
}

#[tokio::test]
async fn filesystem_read_grant_alone_cannot_mutate_project_state() {
    let (_temp, root, state) = fixture();
    let config = PolicyConfig {
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: root,
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(
        &state.parent().unwrap().join("audit-no-project-manage"),
        65_536,
        2,
    )
    .unwrap();
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-policy-deny"}),
        true,
    )
    .unwrap();
    broker
        .configure_project_graphs(&state, "os-user-v1:fixture:deny".into())
        .unwrap();

    let denied = call(
        &broker,
        &unique_id(),
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn project_catalog_preview_exposes_availability_without_granting_management() {
    let (_temp, root, state) = fixture();
    let config = PolicyConfig {
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: root,
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(
        &state.parent().unwrap().join("audit-project-preview"),
        65_536,
        2,
    )
    .unwrap();
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-preview"}),
        true,
    )
    .unwrap();
    let described = call(
        &broker,
        &unique_id(),
        "capabilities.describe",
        json!({"name":"project.create"}),
    )
    .await;
    assert!(described.ok, "{described:?}");
    let data = described.data.unwrap();
    assert_eq!(data["routes"][0]["available"], true);
    assert_eq!(data["availability_is_authorization"], false);
    assert_eq!(data["policy_preview"]["state"], "deny");
}

#[cfg(unix)]
#[test]
fn project_state_rejects_a_symlinked_grant_that_resolves_to_its_parent() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let private_parent = temp.path().join("private");
    std::fs::create_dir(&private_parent).unwrap();
    let private_parent = std::fs::canonicalize(private_parent).unwrap();
    let state = private_parent.join("projects");
    let alias = temp.path().join("workspace-alias");
    symlink(&private_parent, &alias).unwrap();

    let config = PolicyConfig {
        allow: ["project.manage"].into_iter().map(String::from).collect(),
        filesystem: vec![FilesystemGrant {
            name: "workspace".into(),
            path: alias,
            read: true,
            write: false,
        }],
        ..Default::default()
    };
    let audit = Audit::open(&temp.path().join("audit-overlap"), 65_536, 2).unwrap();
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"project-graph-overlap"}),
        true,
    )
    .unwrap();

    let error = broker
        .configure_project_graphs(&state, "os-user-v1:fixture:overlap".into())
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert!(
        !state.exists(),
        "overlap rejection must happen before private state creation"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn project_root_symlink_retarget_invalidates_the_persistent_boundary() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let first_root = temp.path().join("root-one");
    let second_root = temp.path().join("root-two");
    std::fs::create_dir(&first_root).unwrap();
    std::fs::create_dir(&second_root).unwrap();
    let alias = temp.path().join("workspace-link");
    symlink(&first_root, &alias).unwrap();
    let state = temp.path().join("project-state");
    let broker = broker(
        &alias,
        &state,
        "audit-retarget",
        "os-user-v1:fixture:retarget",
    );

    let created = call(
        &broker,
        &unique_id(),
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let project = created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned();

    std::fs::remove_file(&alias).unwrap();
    symlink(&second_root, &alias).unwrap();

    let denied = call(
        &broker,
        &unique_id(),
        "project.query",
        json!({"root":"workspace","project":project}),
    )
    .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn project_routes_are_not_recorded_as_workflow_memory() {
    let (_temp, root, state) = fixture();
    let broker = broker(
        &root,
        &state,
        "audit-workflow-boundary",
        "os-user-v1:fixture:workflow",
    );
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

    let started = call(
        &broker,
        &session,
        "workflow.record.start",
        json!({
            "name":"project-graph-boundary",
            "intent":"Project Graph commands are durable project state, not workflow memory",
            "capture_values":false
        }),
    )
    .await;
    assert!(started.ok, "{started:?}");

    let graph_read = call(
        &broker,
        &session,
        "project.query",
        json!({"root":"workspace","project":project}),
    )
    .await;
    assert!(graph_read.ok, "{graph_read:?}");

    let app_read = call(&broker, &session, "app.list", json!({})).await;
    assert!(app_read.ok, "{app_read:?}");

    let stopped = call(
        &broker,
        &session,
        "workflow.record.stop",
        json!({"successful":true}),
    )
    .await;
    assert!(stopped.ok, "{stopped:?}");
    let steps = stopped.data.unwrap()["trace"]["steps"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0]["command"], "app.list");
    assert!(!steps.iter().any(|step| {
        step["command"]
            .as_str()
            .is_some_and(|c| c.starts_with("project."))
    }));
}

#[tokio::test]
async fn project_provenance_route_explains_registered_asset_without_inventing_producer() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("source.bin"), b"project-provenance-fixture").unwrap();
    let broker = broker(
        &root,
        &state,
        "audit-provenance",
        "os-user-v1:fixture:provenance",
    );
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
    let registered = call(
        &broker,
        &session,
        "project.asset.register",
        json!({
            "root":"workspace",
            "project":project,
            "label":"source",
            "resource_type":"fixture",
            "path":"source.bin",
            "max_bytes":4096
        }),
    )
    .await;
    assert!(registered.ok, "{registered:?}");
    let asset = registered.data.unwrap()["result"]["asset"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let provenance = call(
        &broker,
        &session,
        "project.asset.provenance",
        json!({"root":"workspace","project":project,"asset":asset}),
    )
    .await;
    assert!(provenance.ok, "{provenance:?}");
    let result = &provenance.data.unwrap()["result"];
    assert_eq!(result["asset"]["asset"]["id"], asset);
    assert!(result["producer"].is_null());
    assert!(result["known_derivatives"].as_array().unwrap().is_empty());
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn project_store_database_inherits_private_windows_acl() {
    let (_temp, root, state) = fixture();
    let broker = broker(
        &root,
        &state,
        "audit-private-data-acl",
        "os-user-v1:fixture:acl",
    );
    let created = call(
        &broker,
        &unique_id(),
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let project = created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(broker);
    semwright_platform_services::verify_private_data_file(
        &state.join(project).join("project.sqlite3"),
        16 * 1024 * 1024,
    )
    .unwrap();
}

#[tokio::test]
async fn project_gc_collects_only_private_history_free_state_and_keeps_user_files() {
    let (_temp, root, state) = fixture();
    let sentinel = root.join("sentinel.bin");
    std::fs::write(&sentinel, b"user-owned").unwrap();
    let broker = broker(&root, &state, "audit-gc", "os-user-v1:fixture:gc");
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

    let imported = call(
        &broker,
        &session,
        "project.manifest.import",
        json!({
            "root":"workspace",
            "project":project,
            "manifest":{
                "version":1,
                "source_project":"prj_00000000000000000000000000000001",
                "source_snapshot":0,
                "assets":[{
                    "source_id":"asset_00000000000000000000000000000001",
                    "label":"portable garbage",
                    "resource_type":"fixture"
                }],
                "declarations":[],
                "coverage_complete":false
            }
        }),
    )
    .await;
    assert!(imported.ok, "{imported:?}");
    let local = imported.data.unwrap()["result"]["mapping"][0]["local"]
        .as_str()
        .unwrap()
        .to_owned();

    let tombstone = call(
        &broker,
        &session,
        "project.asset.tombstone",
        json!({"root":"workspace","project":project,"asset":local}),
    )
    .await;
    assert!(tombstone.ok, "{tombstone:?}");

    let preview = call(
        &broker,
        &session,
        "project.gc.preview",
        json!({"root":"workspace","project":project,"limit":16}),
    )
    .await;
    assert!(preview.ok, "{preview:?}");
    let preview = preview.data.unwrap();
    assert_eq!(preview["result"]["candidates"][0], local);
    assert_eq!(preview["result"]["user_files_deleted"], false);

    let collected = call(
        &broker,
        &session,
        "project.gc.collect",
        json!({"root":"workspace","project":project,"assets":[local]}),
    )
    .await;
    assert!(collected.ok, "{collected:?}");
    let collected = collected.data.unwrap();
    assert_eq!(collected["result"]["user_files_deleted"], false);
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"user-owned");
}
