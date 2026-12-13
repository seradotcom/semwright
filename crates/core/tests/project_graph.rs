use semwright_backends::fake::FakeDesktop;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_policy::{
    FilesystemGrant, NativeProviderReadPolicy, NativeResourceReadPolicy, Policy, PolicyConfig,
};
use semwright_project_graph as graph;
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, unique_id};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

fn broker(root: &Path, state: &Path, audit_name: &str, principal: &str) -> Arc<Broker> {
    broker_with_native_policy(root, state, audit_name, principal, Vec::new(), false)
}

fn broker_with_native_policy(
    root: &Path,
    state: &Path,
    audit_name: &str,
    principal: &str,
    native_resource_reads: Vec<NativeProviderReadPolicy>,
    deny_native_reads: bool,
) -> Arc<Broker> {
    let mut config = PolicyConfig {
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
        native_resource_reads,
        ..Default::default()
    };
    if deny_native_reads {
        config
            .deny
            .insert(semwright_types::NATIVE_RESOURCE_READ_REQUIREMENT.into());
    }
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

#[tokio::test]
async fn project_provenance_reopens_only_owner_mapped_native_resources() {
    use graph::composition::{
        Address, BaseState, BaseStateSet, Concurrency, Digest, EvidenceSource, ObservationRef,
        Owner, PrincipalBinding, ResourceKey, Revision,
    };

    let (_temp, root, state) = fixture();
    let principal = "os-user-v1:fixture:native-provenance";
    let host = broker(&root, &state, "audit-native-create", principal);
    let session = unique_id();
    let created = call(
        &host,
        &session,
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    let id = graph::ProjectId::parse(
        created.data.unwrap()["project"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    drop(host);

    // Retain a locator through the trusted store fixture, never a client write.
    let owner_binding = PrincipalBinding::Named(principal.into());
    let owner = Owner {
        session: session.clone(),
        principal: owner_binding.clone(),
    };
    let access = graph::ProjectAccess::authorized(
        owner.clone(),
        id.clone(),
        None,
        true,
        Digest::of_bytes(b"native-provenance-host-fixture"),
    )
    .unwrap();
    let resource = ResourceKey {
        provider: "driver:motion-canvas".into(),
        resource: "project:recorded-native-source".into(),
    };
    let asset = graph::Asset {
        id: graph::LogicalAssetId::new(),
        label: "Native original".into(),
        resource_type: "native-render".into(),
        locator: Some(graph::DurableLocator::Native {
            resource: resource.clone(),
            stable_id: "recorded-result".into(),
            resolver: "fixture-resolver".into(),
            resolver_version: 1,
        }),
    };
    let mut store =
        graph::GraphStore::open(&state.join(id.as_str()), id.clone(), owner_binding, false)
            .unwrap();
    let digest = Digest::of_bytes(b"native-project-revision");
    let generation = "retained-generation";
    let candidate = graph::RevisionCandidate {
        version: graph::SCHEMA_VERSION,
        asset: asset.id.clone(),
        fingerprint: graph::Fingerprint {
            bytes: Some(digest.clone()),
            projection: None,
        },
        equivalence: graph::Equivalence::ExactBytes,
        observed_unix_ms: 1,
        binding_generation: 1,
        observation: ObservationRef {
            id: "native-source-observation".into(),
            base: BaseStateSet(vec![BaseState {
                key: resource.clone(),
                document_id: id.as_str().into(),
                provider_session: "native-source-session".into(),
                generation: generation.into(),
                revision: Revision::Fingerprint(digest.clone()),
                concurrency: Concurrency::CompareAndSwap,
            }]),
            source: EvidenceSource::NativeApi,
            method: "test-native-observation".into(),
            method_version: 1,
            scope: vec![Address {
                resource: resource.clone(),
                logical_id: "recorded-result".into(),
                property: "content".into(),
            }],
            artifact: Some(digest),
            exhaustive: true,
        },
        coverage: graph::Coverage::complete(),
    };
    let adapter = graph::RevisionAdapter::registered(
        resource.clone(),
        EvidenceSource::NativeApi,
        candidate.observation.method.clone(),
        1,
    )
    .unwrap();
    let revision = adapter.admit(&owner, &id, &asset.id, 1, candidate).unwrap();
    store
        .transact(&access, |state| {
            state.register(&access, asset.clone())?;
            state.accept_revision(&access, revision)
        })
        .unwrap();
    drop(store);

    let policy = |provider: &str, root: &str, project: &graph::ProjectId| {
        vec![NativeProviderReadPolicy {
            provider: provider.into(),
            resources: vec![NativeResourceReadPolicy {
                resource: resource.resource.clone(),
                root: root.into(),
                project: project.as_str().into(),
            }],
        }]
    };
    let args = json!({"root":"workspace","project":id,"asset":asset.id});
    let lookup = json!({"root":"workspace","native":{
        "provider":resource.provider, "resource":resource.resource, "stable_id":"recorded-result"
    }});
    let mapped = broker_with_native_policy(
        &root,
        &state,
        "audit-native-mapped",
        principal,
        policy(&resource.provider, "workspace", &id),
        false,
    );
    let result = call(
        &mapped,
        &unique_id(),
        "project.asset.provenance",
        args.clone(),
    )
    .await;
    assert!(result.ok, "{result:?}");
    let view = result.data.unwrap()["result"].clone();
    assert_eq!(view["asset"]["asset"]["id"], asset.id.as_str());
    assert!(view["producer"].is_null());
    assert_eq!(view["unknown_frontier"], true);
    let by_native = call(
        &mapped,
        &unique_id(),
        "project.asset.provenance",
        lookup.clone(),
    )
    .await;
    assert!(by_native.ok, "{by_native:?}");
    let native_view = by_native.data.unwrap()["result"].clone();
    assert_eq!(native_view["schema"], "semwright.native-graph-provenance/1");
    assert_eq!(native_view["view"], view);
    assert_eq!(native_view["inputs"], json!([]));
    assert_eq!(native_view["subject_generation"], generation);
    assert!(!native_view["view"]["asset"]["latest_revision"].is_null());
    assert!(native_view.get("provider_session").is_none());
    let mut wrong_subject = lookup.clone();
    wrong_subject["native"]["stable_id"] = json!("wrong-native-result");
    let denied = call(
        &mapped,
        &unique_id(),
        "project.asset.provenance",
        wrong_subject,
    )
    .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
    let inspection = call(&mapped, &unique_id(), "project.asset.inspect", args.clone()).await;
    assert_eq!(inspection.error.unwrap().code, ErrorCode::PolicyDenied);
    drop(mapped);

    let other_project = graph::ProjectId::new();
    for (index, mappings, deny) in [
        (0, Vec::new(), false),
        (1, policy("driver:other", "workspace", &id), false),
        (
            2,
            policy(&resource.provider, "workspace", &other_project),
            false,
        ),
        (3, policy(&resource.provider, "workspace", &id), true),
    ] {
        let host = broker_with_native_policy(
            &root,
            &state,
            &format!("audit-native-denied-{index}"),
            principal,
            mappings,
            deny,
        );
        let denied = call(
            &host,
            &unique_id(),
            "project.asset.provenance",
            args.clone(),
        )
        .await;
        assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
        let denied = call(
            &host,
            &unique_id(),
            "project.asset.provenance",
            lookup.clone(),
        )
        .await;
        assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
    }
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

/// Creates a project and returns its id.
#[cfg(target_os = "linux")]
async fn create_project(broker: &Arc<Broker>, session: &str) -> String {
    let created = call(
        broker,
        session,
        "project.create",
        json!({"root":"workspace"}),
    )
    .await;
    assert!(created.ok, "{created:?}");
    created.data.unwrap()["project"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[cfg(target_os = "linux")]
fn register_args(project: &str, path: &str) -> Value {
    json!({
        "root":"workspace",
        "project":project,
        "label":path,
        "resource_type":"fixture",
        "path":path
    })
}

#[cfg(target_os = "linux")]
async fn live_asset_count(broker: &Arc<Broker>, session: &str, project: &str) -> usize {
    let listed = call(
        broker,
        session,
        "project.query",
        json!({"root":"workspace","project":project,"limit":50}),
    )
    .await;
    assert!(listed.ok, "{listed:?}");
    listed.data.unwrap()["result"]["items"]
        .as_array()
        .unwrap()
        .len()
}

/// A/B finding: the observation ceiling was implicit and an oversized file was recorded as an
/// opaque failed probe. The 4 MiB ceiling is now inclusive, stated in the response, and a file one
/// byte larger is rejected without creating any project state.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn observation_limit_is_explicit_inclusive_and_fails_loudly_one_byte_over() {
    const LIMIT: usize = 4 * 1024 * 1024;
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("exact.bin"), vec![7u8; LIMIT]).unwrap();
    std::fs::write(root.join("over.bin"), vec![7u8; LIMIT + 1]).unwrap();
    let broker = broker(&root, &state, "audit-limit", "os-user-v1:fixture:limit");
    let session = unique_id();
    let project = create_project(&broker, &session).await;

    let exact = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "exact.bin"),
    )
    .await;
    assert!(exact.ok, "{exact:?}");
    let contract = exact.data.unwrap()["result"]["contract"].clone();
    assert_eq!(contract["observation_limit_bytes"], json!(LIMIT));
    assert_eq!(contract["observation"], "observed");
    assert_eq!(contract["revision_basis"], "observed");
    assert!(contract["content_digest"].is_string(), "{contract}");

    let over = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "over.bin"),
    )
    .await;
    let error = over.error.expect("one byte over the ceiling must fail");
    assert_eq!(error.code, ErrorCode::ResourceExhausted, "{error:?}");
    assert!(error.message.contains("max_bytes"), "{error:?}");
    assert_eq!(live_asset_count(&broker, &session, &project).await, 1);

    let mut too_high = register_args(&project, "over.bin");
    too_high["max_bytes"] = json!(LIMIT + 1);
    let rejected = call(&broker, &session, "project.asset.register", too_high).await;
    assert!(!rejected.ok, "{rejected:?}");
    assert_eq!(live_asset_count(&broker, &session, &project).await, 1);
}

/// A/B finding: a retried register minted a second logical identity for the same file.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn retried_register_does_not_duplicate_the_logical_identity() {
    let (_temp, root, state) = fixture();
    std::fs::write(root.join("scene.tscn"), b"[gd_scene format=3]\n").unwrap();
    let broker = broker(&root, &state, "audit-dup", "os-user-v1:fixture:dup");
    let session = unique_id();
    let project = create_project(&broker, &session).await;

    let first = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "scene.tscn"),
    )
    .await;
    assert!(first.ok, "{first:?}");
    let identity = first.data.unwrap()["result"]["contract"]["identity"]
        .as_str()
        .unwrap()
        .to_owned();

    let retry = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "scene.tscn"),
    )
    .await;
    let error = retry
        .error
        .expect("retry must not create a second identity");
    assert_eq!(error.code, ErrorCode::Conflict, "{error:?}");
    assert!(error.message.contains(&identity), "{error:?}");
    assert_eq!(live_asset_count(&broker, &session, &project).await, 1);

    // After an explicit tombstone the path may be registered again as a new identity.
    let tombstoned = call(
        &broker,
        &session,
        "project.asset.tombstone",
        json!({"root":"workspace","project":project,"asset":identity}),
    )
    .await;
    assert!(tombstoned.ok, "{tombstoned:?}");
    let again = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "scene.tscn"),
    )
    .await;
    assert!(again.ok, "{again:?}");
    assert_ne!(
        again.data.unwrap()["result"]["contract"]["identity"],
        json!(identity)
    );
}

/// A/B finding: after an editor saves by atomic replacement, reconcile silently went ambiguous.
/// The response now says the instance was replaced, that the revision shown is an estimate, and
/// that an explicit rebind is the next step. Identity survives the rebind; the revision changes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn replacement_is_reported_explicitly_and_rebind_keeps_identity() {
    let (_temp, root, state) = fixture();
    let path = root.join("level.tscn");
    std::fs::write(&path, b"v1").unwrap();
    let broker = broker(&root, &state, "audit-replace", "os-user-v1:fixture:replace");
    let session = unique_id();
    let project = create_project(&broker, &session).await;

    let registered = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "level.tscn"),
    )
    .await;
    assert!(registered.ok, "{registered:?}");
    let first = registered.data.unwrap()["result"]["contract"].clone();
    let identity = first["identity"].as_str().unwrap().to_owned();

    // Save-by-replace, as Godot and most editors do: write a sibling, then rename over.
    std::fs::write(root.join(".level.tscn.tmp"), b"v2").unwrap();
    std::fs::rename(root.join(".level.tscn.tmp"), &path).unwrap();

    let reconciled = call(
        &broker,
        &session,
        "project.asset.reconcile",
        json!({"root":"workspace","project":project,"asset":identity}),
    )
    .await;
    assert!(reconciled.ok, "{reconciled:?}");
    let contract = reconciled.data.unwrap()["result"]["contract"].clone();
    assert_eq!(contract["observation"], "instance_replaced", "{contract}");
    assert_eq!(contract["revision_basis"], "estimated", "{contract}");
    assert_eq!(
        contract["next_action"], "project.asset.rebind",
        "{contract}"
    );
    assert_eq!(contract["revision"], first["revision"], "{contract}");
    assert!(contract["content_digest"].is_null(), "{contract}");

    let rebound = call(
        &broker,
        &session,
        "project.asset.rebind",
        json!({
            "root":"workspace",
            "project":project,
            "asset":identity,
            "path":"level.tscn",
            "expected_generation":contract["binding_generation"],
            "expected_revision":contract["revision"],
            "reason":"editor saved by atomic replacement"
        }),
    )
    .await;
    assert!(rebound.ok, "{rebound:?}");
    let after = rebound.data.unwrap()["result"]["contract"].clone();
    assert_eq!(after["identity"], json!(identity));
    assert_eq!(after["observation"], "observed");
    assert_ne!(after["revision"], first["revision"]);
    assert_ne!(after["content_digest"], first["content_digest"]);
}

/// A/B finding: there was no destination precondition, so a late retry could apply on top of
/// state it never saw. `expected_revision` now behaves like If-Match.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn expected_revision_rejects_late_retries_without_changing_state() {
    let (_temp, root, state) = fixture();
    let path = root.join("material.tres");
    std::fs::write(&path, b"albedo=red").unwrap();
    let broker = broker(&root, &state, "audit-ifmatch", "os-user-v1:fixture:ifmatch");
    let session = unique_id();
    let project = create_project(&broker, &session).await;

    let registered = call(
        &broker,
        &session,
        "project.asset.register",
        register_args(&project, "material.tres"),
    )
    .await;
    assert!(registered.ok, "{registered:?}");
    let original = registered.data.unwrap()["result"]["contract"].clone();
    let asset = original["identity"].as_str().unwrap().to_owned();

    // In-place edit keeps the file instance, so reconcile observes a new revision.
    std::fs::write(&path, b"albedo=blue").unwrap();
    let fresh = call(
        &broker,
        &session,
        "project.asset.reconcile",
        json!({"root":"workspace","project":project,"asset":asset,"expected_revision":original["revision"]}),
    )
    .await;
    assert!(fresh.ok, "{fresh:?}");
    let current = fresh.data.unwrap()["result"]["contract"].clone();
    assert_eq!(current["observation"], "observed", "{current}");
    assert_ne!(current["revision"], original["revision"]);

    // The late retry still carries the old precondition and must not apply.
    for (command, extra) in [
        ("project.asset.reconcile", json!({})),
        ("project.asset.rename", json!({"label":"late"})),
        ("project.asset.tombstone", json!({})),
    ] {
        let mut args = json!({
            "root":"workspace",
            "project":project,
            "asset":asset,
            "expected_revision":original["revision"]
        });
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        let late = call(&broker, &session, command, args).await;
        let error = late.error.expect("stale precondition must fail");
        assert_eq!(error.code, ErrorCode::Conflict, "{command}: {error:?}");
        assert!(error.message.contains("Precondition failed"), "{error:?}");
    }
    // `null` means "nothing observed yet", which is also stale here.
    let null_expected = call(
        &broker,
        &session,
        "project.asset.reconcile",
        json!({"root":"workspace","project":project,"asset":asset,"expected_revision":null}),
    )
    .await;
    assert_eq!(null_expected.error.unwrap().code, ErrorCode::Conflict);

    let inspected = call(
        &broker,
        &session,
        "project.asset.inspect",
        json!({"root":"workspace","project":project,"asset":asset}),
    )
    .await;
    assert!(inspected.ok, "{inspected:?}");
    let view = inspected.data.unwrap()["result"].clone();
    assert_eq!(view["latest_revision"], current["revision"]);
    assert_eq!(view["tombstoned"], false);
    assert_eq!(view["asset"]["label"], "material.tres");
}
