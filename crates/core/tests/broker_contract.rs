//! These are Rust integration test SOURCES; consult VERIFY.md for execution status.
use semwright_backends::fake::FakeDesktop;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig, Profile};
use semwright_types::{
    Envelope, ErrorCode, ExecuteRequest, NativeTarget, target_marker, unique_id,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

struct Fixture {
    broker: Arc<Broker>,
    desktop: Arc<FakeDesktop>,
    _dir: tempfile::TempDir,
    session: String,
}
impl Fixture {
    fn with_policy(config: PolicyConfig) -> Self {
        Self::in_directory(tempfile::tempdir().unwrap(), config)
    }
    fn in_directory(dir: tempfile::TempDir, config: PolicyConfig) -> Self {
        Self::build(dir, config, Arc::new(NoApprover))
    }
    fn with_approver(config: PolicyConfig, approver: Arc<dyn semwright_core::Approver>) -> Self {
        Self::build(tempfile::tempdir().unwrap(), config, approver)
    }
    fn build(
        dir: tempfile::TempDir,
        config: PolicyConfig,
        approver: Arc<dyn semwright_core::Approver>,
    ) -> Self {
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let desktop = Arc::new(FakeDesktop::new());
        let broker = Broker::new(
            Policy::new(config).unwrap(),
            vec![desktop.clone()],
            audit,
            approver,
            None,
            json!({"fixture":true}),
            true,
        )
        .unwrap();
        Self {
            broker,
            desktop,
            _dir: dir,
            session: unique_id(),
        }
    }
    fn new(profile: Profile) -> Self {
        Self::with_policy(PolicyConfig {
            profile,
            ..Default::default()
        })
    }
    async fn call(&self, command: &str, args: Value) -> Envelope {
        self.broker
            .clone()
            .execute(
                self.session.clone(),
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
    async fn find(&self, name: &str) -> Value {
        let result = self
            .call(
                "ui.find",
                json!({"selector":{"name":{"op":"exact","value":name}}}),
            )
            .await;
        assert!(result.ok, "{result:?}");
        result.data.unwrap()
    }
}

#[derive(Default)]
struct DualRefBrowser {
    invocations: AtomicUsize,
    last_args: StdMutex<Option<Value>>,
}
impl DualRefBrowser {
    fn native(kind: &str, identity: &str) -> Value {
        target_marker(NativeTarget {
            kind: kind.into(),
            identity: identity.into(),
            revision: 0,
            fingerprint: "browser-fixture-epoch".into(),
            app: "org.semwright.Chromium".into(),
        })
    }
}
#[async_trait::async_trait]
impl semwright_backend_api::Backend for DualRefBrowser {
    fn name(&self) -> &'static str {
        "chromium"
    }
    fn supports(&self, command: &str) -> bool {
        matches!(
            command,
            "browser.tab.list" | "browser.dom.query" | "browser.element.drag_to"
        )
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| "browser.running".into())
    }
    async fn probe(&self) -> Vec<semwright_types::Feature> {
        vec![semwright_backend_api::feature(
            "chromium",
            "browser.running",
            true,
            "Dual-ref browser fixture",
            "",
        )]
    }
    async fn execute(
        &self,
        _: &semwright_backend_api::Context,
        command: &str,
        args: &Value,
    ) -> semwright_types::Result<Value> {
        match command {
            "browser.tab.list" => Ok(json!({
                "tabs":[{
                    "ref":Self::native("tab","tab-1"),
                    "title":"fixture",
                    "url_origin":"http://127.0.0.1:1",
                    "allowed_origin":true
                }]
            })),
            "browser.dom.query" => {
                let identity = match args["selector"].as_str() {
                    Some("#source") => "tab-1#1",
                    Some("#target") => "tab-1#2",
                    _ => {
                        return Err(semwright_types::Error::new(
                            ErrorCode::NotFound,
                            "fixture selector missing",
                        ));
                    }
                };
                let row = json!({
                    "ref":Self::native("dom",identity),
                    "node_name":"DIV",
                    "name":null
                });
                Ok(json!({"matches":[row.clone()],"single":row,"count":1}))
            }
            "browser.element.drag_to" => {
                self.invocations.fetch_add(1, Ordering::SeqCst);
                *self.last_args.lock().unwrap() = Some(args.clone());
                Ok(json!({
                    "accepted":true,
                    "method":"two semantic DOM refs + CDP Input drag",
                    "same_frame":true,
                    "coordinate_space":"viewport_css_pixels"
                }))
            }
            _ => Err(semwright_types::Error::new(
                ErrorCode::Unsupported,
                "Unsupported fixture operation",
            )),
        }
    }
    async fn validate(&self, target: &NativeTarget) -> semwright_types::Result<()> {
        if target.app != "org.semwright.Chromium"
            || target.fingerprint != "browser-fixture-epoch"
            || !matches!(target.kind.as_str(), "tab" | "dom")
        {
            return Err(semwright_types::Error::new(
                ErrorCode::StaleReference,
                "Fixture target is stale",
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn doctor_labels_fixture_not_live_desktop() {
    let f = Fixture::new(Profile::Observe);
    let r = f.call("doctor", json!({})).await;
    assert_eq!(r.data.as_ref().unwrap()["fake"], true);
    let data = r.data.as_ref().unwrap();
    assert_eq!(data["unimplemented"], json!([]));
    assert!(data["features"].is_array());
    assert!(
        data["verification"]
            .as_str()
            .unwrap()
            .contains("not a live desktop")
    );
}
#[tokio::test]
async fn semantic_hit_test_materializes_a_ref_without_input_side_effects() {
    let f = Fixture::new(Profile::Observe);
    let result = f.call("ui.hit_test", json!({"x":10,"y":10})).await;
    assert!(result.ok, "{result:?}");
    let data = result.data.unwrap();
    let reference = data["node"]["ref"].as_str().unwrap();
    assert!(reference.starts_with("ui:"));
    assert_eq!(data["semantic_coverage"], "native_hit_test");
    assert_eq!(f.desktop.invocations(), 0);

    let miss = f.call("ui.hit_test", json!({"x":1000,"y":1000})).await;
    assert_eq!(miss.error.unwrap().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn semantic_inspect_revalidates_and_materializes_one_exact_ref() {
    let f = Fixture::new(Profile::Observe);
    let found = f.find("Export").await;
    let reference = found["nodes"][0]["ref"].as_str().unwrap().to_owned();
    let result = f.call("ui.inspect", json!({"ref":reference})).await;
    assert!(result.ok, "{result:?}");
    let data = result.data.unwrap();
    assert_eq!(data["node"]["name"], "Export");
    assert!(data["node"]["ref"].as_str().unwrap().starts_with("ui:"));
    assert_eq!(data["semantic_coverage"], "exact_ref");
    assert_eq!(f.desktop.invocations(), 0);
}

#[tokio::test]
async fn observe_can_inspect_but_cannot_invoke() {
    let f = Fixture::new(Profile::Observe);
    let n = f.find("Export").await;
    let r = f
        .call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn duplicate_labels_remain_discovery_candidates() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Save").await;
    assert_eq!(n["count"], 2);
    assert_eq!(f.desktop.invocations(), 0);
}

#[tokio::test]
async fn ui_find_pushdown_is_optional_and_portably_refiltered() {
    let f = Fixture::new(Profile::Observe);

    let fallback = f.find("Export").await;
    assert_eq!(fallback["count"], 1);
    assert_eq!(f.desktop.candidate_queries(), 0);

    let pushed = f
        .call(
            "ui.find",
            json!({
                "selector": {
                    "framework": "fixture",
                    "name": {"op": "exact", "value": "Export"}
                }
            }),
        )
        .await;
    assert!(pushed.ok, "{pushed:?}");
    let data = pushed.data.unwrap();
    assert_eq!(data["count"], 1);
    assert_eq!(data["nodes"][0]["name"], "Export");
    assert_eq!(data["nodes"][0]["framework"], "fixture");
    assert_eq!(f.desktop.candidate_queries(), 1);
    assert_eq!(f.desktop.invocations(), 0);
}

#[tokio::test]
async fn mutation_requires_reference_not_selector() {
    let f = Fixture::new(Profile::Desktop);
    let r = f
        .call("ui.invoke", json!({"selector":{"name":"Save"}}))
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::InvalidArgument);
}
#[tokio::test]
async fn exact_ref_invokes_and_then_becomes_stale() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let args = json!({"ref":n["nodes"][0]["ref"],"action":"click"});
    assert!(f.call("ui.invoke", args.clone()).await.ok);
    assert_eq!(
        f.call("ui.invoke", args).await.error.unwrap().code,
        ErrorCode::StaleReference
    );
    assert_eq!(f.desktop.invocations(), 1);
}
#[tokio::test]
async fn reference_does_not_cross_sessions() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let r = f
        .broker
        .clone()
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: "ui.invoke".into(),
                args: json!({"ref":n["nodes"][0]["ref"]}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::StaleReference);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn secondary_target_ref_is_validated_and_session_bound() {
    let dir = tempfile::tempdir().unwrap();
    let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
    let browser = Arc::new(DualRefBrowser::default());
    let policy = Policy::new(PolicyConfig {
        profile: Profile::Desktop,
        allow: ["browser.observe", "browser.modify"]
            .into_iter()
            .map(String::from)
            .collect(),
        ..Default::default()
    })
    .unwrap();
    let broker = Broker::new(
        policy,
        vec![browser.clone()],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":"dual-ref-browser"}),
        false,
    )
    .unwrap();
    let session = unique_id();
    let tab = broker
        .clone()
        .execute(
            session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "browser.tab.list".into(),
                args: json!({}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(tab.ok, "{tab:?}");
    let tab_ref = tab.data.unwrap()["tabs"][0]["ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let element_ref = |selector: &str| {
        let broker = broker.clone();
        let session = session.clone();
        let tab_ref = tab_ref.clone();
        let selector = selector.to_owned();
        async move {
            let result = broker
                .execute(
                    session,
                    unique_id(),
                    ExecuteRequest {
                        command: "browser.dom.query".into(),
                        args: json!({"ref":tab_ref,"selector":selector}),
                        dry_run: false,
                        backend: None,
                    },
                    CancellationToken::new(),
                )
                .await;
            assert!(result.ok, "{result:?}");
            result.data.unwrap()["matches"][0]["ref"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let source = element_ref("#source").await;
    let destination = element_ref("#target").await;
    let dragged = broker
        .clone()
        .execute(
            session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "browser.element.drag_to".into(),
                args: json!({"ref":source,"target_ref":destination}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(dragged.ok, "{dragged:?}");
    assert_eq!(browser.invocations.load(Ordering::SeqCst), 1);
    let args = browser.last_args.lock().unwrap().clone().unwrap();
    assert_eq!(args["_target"]["identity"], "tab-1#1");
    assert_eq!(args["_target2"]["identity"], "tab-1#2");

    let other_session = unique_id();
    let other_tab = broker
        .clone()
        .execute(
            other_session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "browser.tab.list".into(),
                args: json!({}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    let other_tab_ref = other_tab.data.unwrap()["tabs"][0]["ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let other_target = broker
        .clone()
        .execute(
            other_session,
            unique_id(),
            ExecuteRequest {
                command: "browser.dom.query".into(),
                args: json!({"ref":other_tab_ref,"selector":"#target"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    let other_target_ref = other_target.data.unwrap()["matches"][0]["ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let denied = broker
        .clone()
        .execute(
            session,
            unique_id(),
            ExecuteRequest {
                command: "browser.element.drag_to".into(),
                args: json!({"ref":source,"target_ref":other_target_ref}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::StaleReference);
    assert_eq!(browser.invocations.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn vanished_node_cannot_target_a_replacement() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    f.desktop.disappear("export");
    assert_eq!(
        f.call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
            .await
            .error
            .unwrap()
            .code,
        ErrorCode::StaleReference
    );
}
#[tokio::test]
async fn dry_run_never_invokes() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let r = f
        .broker
        .clone()
        .execute(
            f.session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "ui.invoke".into(),
                args: json!({"ref":n["nodes"][0]["ref"]}),
                dry_run: true,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["side_effects"], false);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn injected_failure_is_not_retried() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    f.desktop.fail_next();
    let r = f
        .call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
        .await;
    assert!(!r.ok);
    assert!(!r.error.unwrap().outcome_known);
    assert!(r.execution.fallbacks_attempted.is_empty());
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn cancelled_before_dispatch_has_no_side_effect() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let token = CancellationToken::new();
    token.cancel();
    let r = f
        .broker
        .clone()
        .execute(
            f.session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "ui.invoke".into(),
                args: json!({"ref":n["nodes"][0]["ref"]}),
                dry_run: false,
                backend: None,
            },
            token,
        )
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::Cancelled);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn shell_is_not_registered() {
    let f = Fixture::new(Profile::Desktop);
    assert!(!f.call("shell.exec", json!({"command":"anything"})).await.ok);
}
#[tokio::test]
async fn extra_confirmation_flag_is_not_authority() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let r = f
        .call(
            "ui.invoke",
            json!({"ref":n["nodes"][0]["ref"],"confirmed":true}),
        )
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::InvalidArgument);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn configured_confirmation_cannot_be_self_approved() {
    let f = Fixture::with_policy(PolicyConfig {
        profile: Profile::Desktop,
        confirm_mutations: true,
        ..Default::default()
    });
    let n = f.find("Export").await;
    assert_eq!(
        f.call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
            .await
            .error
            .unwrap()
            .code,
        ErrorCode::ConsentRequired
    );
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn app_scope_filters_discovery() {
    let mut config = PolicyConfig {
        profile: Profile::Desktop,
        ..Default::default()
    };
    config.apps.insert("different.application".into());
    let f = Fixture::with_policy(config);
    let n = f.find("Export").await;
    assert_eq!(n["count"], 0);
}
#[tokio::test]
async fn app_scope_blocks_semantic_hit_test_observation() {
    let mut config = PolicyConfig {
        profile: Profile::Observe,
        ..Default::default()
    };
    config.apps.insert("different.application".into());
    let f = Fixture::with_policy(config);
    let result = f.call("ui.hit_test", json!({"x":10,"y":10})).await;
    assert_eq!(result.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(f.desktop.invocations(), 0);
}

#[tokio::test]
async fn denied_audit_is_not_labelled_allow() {
    let f = Fixture::new(Profile::Observe);
    let n = f.find("Export").await;
    let r = f
        .call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
        .await;
    assert_eq!(r.execution.policy_decision, "deny");
}
/// A sparse file stands for years of kept records; Windows would really reserve the space.
#[cfg(unix)]
#[tokio::test]
async fn a_full_record_of_changes_refuses_changes_and_still_reads() {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let audit = dir.path().join("audit");
    drop(Audit::open(&audit, 65536, 2).unwrap());
    let kept = audit.join("kept-00000000000000000001.jsonl");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&kept)
        .unwrap()
        .set_len(1024 * 1024 * 1024)
        .unwrap();
    let f = Fixture::in_directory(
        dir,
        PolicyConfig {
            profile: Profile::Desktop,
            ..Default::default()
        },
    );
    let n = f.find("Export").await;
    let invoke = json!({"ref":n["nodes"][0]["ref"]});
    let refused = f.call("ui.invoke", invoke.clone()).await;
    let error = refused.error.unwrap();
    assert_eq!(error.code, ErrorCode::ResourceExhausted);
    assert!(error.message.contains("kept-"), "{}", error.message);
    assert_eq!(f.desktop.invocations(), 0);
    let tail = f.call("audit.tail", json!({"limit":5})).await;
    assert!(tail.ok, "{tail:?}");
    std::fs::rename(&kept, f._dir.path().join("moved.jsonl")).unwrap();
    let invoked = f.call("ui.invoke", invoke).await;
    assert!(invoked.ok, "{invoked:?}");
    let changes = f
        .call("audit.tail", json!({"limit":5,"changes":true}))
        .await;
    let events = changes.data.unwrap()["events"].clone();
    assert_eq!(events.as_array().unwrap().len(), 1, "{events}");
    assert_eq!(events[0]["command"], "ui.invoke");
    assert_eq!(events[0]["phase"], "finish");
}
#[tokio::test]
async fn audit_never_contains_typed_payload() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Filename").await;
    let secret = "never-in-metadata-5f32";
    assert!(
        f.call(
            "ui.set_text",
            json!({"ref":n["nodes"][0]["ref"],"text":secret})
        )
        .await
        .ok
    );
    let r = f.call("audit.tail", json!({"limit":100})).await;
    assert!(!serde_json::to_string(&r).unwrap().contains(secret));
}
#[tokio::test]
async fn full_fake_export_recipe() {
    let f = Fixture::new(Profile::Desktop);
    let recipe =
        semwright_recipes::parse(include_str!("../../../recipes/fake-export.yaml")).unwrap();
    let r = f
        .call("recipe.run", json!({"recipe":recipe,"inputs":{}}))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["outputs"]["changed"], true);
    assert_eq!(f.desktop.invocations(), 1);
}
#[tokio::test]
async fn observe_recipe_cannot_gain_mutation_permission() {
    let f = Fixture::new(Profile::Observe);
    let recipe =
        semwright_recipes::parse(include_str!("../../../recipes/fake-export.yaml")).unwrap();
    let r = f.call("recipe.run", json!({"recipe":recipe})).await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn recipe_dry_run_does_not_execute() {
    let f = Fixture::new(Profile::Desktop);
    let recipe =
        semwright_recipes::parse(include_str!("../../../recipes/fake-export.yaml")).unwrap();
    let r = f
        .broker
        .clone()
        .execute(
            f.session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "recipe.run".into(),
                args: json!({"recipe":recipe}),
                dry_run: true,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(r.ok);
    assert_eq!(f.desktop.invocations(), 0);
}
#[tokio::test]
async fn session_revocation_invalidates_references() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    f.broker.revoke_session(&f.session);
    assert_eq!(
        f.call("ui.invoke", json!({"ref":n["nodes"][0]["ref"]}))
            .await
            .error
            .unwrap()
            .code,
        ErrorCode::StaleReference
    );
}
#[tokio::test]
async fn no_ref_migration_to_another_backend() {
    let f = Fixture::new(Profile::Desktop);
    let n = f.find("Export").await;
    let r = f
        .broker
        .clone()
        .execute(
            f.session.clone(),
            unique_id(),
            ExecuteRequest {
                command: "ui.invoke".into(),
                args: json!({"ref":n["nodes"][0]["ref"]}),
                dry_run: false,
                backend: Some("atspi".into()),
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn catalog_is_compact_provenanced_and_uses_actual_operation_state() {
    let fixture = Fixture::new(Profile::Observe);
    let result = fixture
        .call("capabilities.search", json!({"query":"ui.find","limit":1}))
        .await;
    assert!(result.ok, "{result:?}");
    let catalog = result.data.unwrap();
    let row = &catalog["capabilities"][0];
    assert_eq!(row["id"], "ui.find");
    assert_eq!(row["available"], true);
    assert_eq!(row["routes"][0]["provider"], "fake");
    assert!(row.get("input_schema").is_none());
    assert_eq!(
        row["provenance"]["descriptor_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(catalog["availability_is_authorization"], false);
    let description = fixture
        .call("capabilities.describe", json!({"name":"ui.invoke"}))
        .await;
    let description = description.data.unwrap();
    assert!(description["capability"]["input_schema"].is_object());
    assert_eq!(description["policy_preview"]["state"], "deny");
    assert_eq!(description["policy_preview"]["preview_only"], true);
    assert_eq!(description["policy_preview"]["execution_rechecks"], true);
    assert_eq!(
        fixture
            .call("capabilities.search", json!({"revision":0}))
            .await
            .error
            .unwrap()
            .code,
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn catalog_policy_preview_is_conservative_without_masking_static_denials() {
    let denied = Fixture::new(Profile::Observe);
    let no_filesystem = denied
        .call("capabilities.describe", json!({"name":"artifact.handoff"}))
        .await;
    assert!(no_filesystem.ok, "{no_filesystem:?}");
    assert_eq!(
        no_filesystem.data.unwrap()["policy_preview"]["state"],
        "deny"
    );

    let mut filesystem_config = PolicyConfig::default();
    filesystem_config.filesystem.push(FilesystemGrant {
        name: "fixture-root".into(),
        path: std::env::temp_dir().join("semwright-policy-preview-root"),
        read: true,
        write: true,
    });
    let argument_dependent = Fixture::with_policy(filesystem_config.clone());
    let handoff = argument_dependent
        .call("capabilities.describe", json!({"name":"artifact.handoff"}))
        .await;
    assert!(handoff.ok, "{handoff:?}");
    assert_eq!(
        handoff.data.unwrap()["policy_preview"]["state"],
        "requires_arguments"
    );

    filesystem_config.deny.insert("filesystem.write".into());
    let statically_denied = Fixture::with_policy(filesystem_config);
    let handoff = statically_denied
        .call("capabilities.describe", json!({"name":"artifact.handoff"}))
        .await;
    assert!(handoff.ok, "{handoff:?}");
    assert_eq!(handoff.data.unwrap()["policy_preview"]["state"], "deny");

    let mut app_scoped = PolicyConfig {
        profile: Profile::Desktop,
        ..Default::default()
    };
    app_scoped.apps.insert("org.example.Allowed".into());
    app_scoped.allow.insert("clipboard.write".into());
    let app_scoped = Fixture::with_policy(app_scoped);

    let ui = app_scoped
        .call("capabilities.describe", json!({"name":"ui.invoke"}))
        .await;
    assert!(ui.ok, "{ui:?}");
    assert_eq!(
        ui.data.unwrap()["policy_preview"]["state"],
        "requires_target"
    );

    let clipboard = app_scoped
        .call("capabilities.describe", json!({"name":"clipboard.write"}))
        .await;
    assert!(clipboard.ok, "{clipboard:?}");
    assert_eq!(clipboard.data.unwrap()["policy_preview"]["state"], "allow");
}

#[tokio::test]
async fn missing_native_provider_is_not_reported_available() {
    let fixture = Fixture::new(Profile::Observe);
    let result = fixture
        .call(
            "capabilities.search",
            json!({"provider":"blender-native","available":true}),
        )
        .await;
    assert!(result.ok);
    assert_eq!(result.data.unwrap()["total"], 0);
}

struct MixedPortal;
#[async_trait::async_trait]
impl semwright_backend_api::Backend for MixedPortal {
    fn name(&self) -> &'static str {
        "portal"
    }
    fn supports(&self, command: &str) -> bool {
        matches!(command, "screen.capture" | "portal.start")
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        Some(
            if command == "screen.capture" {
                "screen.capture"
            } else {
                "input.consented"
            }
            .into(),
        )
    }
    async fn probe(&self) -> Vec<semwright_types::Feature> {
        vec![semwright_backend_api::feature(
            "portal",
            "screen.capture",
            true,
            "Fixture screenshot-only service",
            "",
        )]
    }
    async fn execute(
        &self,
        _: &semwright_backend_api::Context,
        _: &str,
        _: &Value,
    ) -> semwright_types::Result<Value> {
        panic!("Catalog lookup must not execute a provider")
    }
}
#[tokio::test]
async fn one_working_probe_does_not_enable_unrelated_operations() {
    let directory = tempfile::tempdir().unwrap();
    let broker = Broker::new(
        Policy::new(PolicyConfig::default()).unwrap(),
        vec![Arc::new(MixedPortal)],
        Audit::open(&directory.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(NoApprover),
        None,
        json!({}),
        false,
    )
    .unwrap();
    let capture = broker.catalog_describe("screen.capture").await.unwrap();
    let input = broker.catalog_describe("portal.start").await.unwrap();
    assert_eq!(capture["routes"][0]["available"], true);
    assert_eq!(input["routes"][0]["available"], false);
}

async fn wait_job(fixture: &Fixture, id: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let result = fixture.call("jobs.get", json!({"job_id":id})).await;
            assert!(result.ok, "{result:?}");
            let job = result.data.unwrap()["job"].clone();
            if matches!(
                job["state"].as_str(),
                Some("succeeded" | "failed" | "cancelled")
            ) {
                break job;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn read_only_job_executes_through_the_normal_broker_and_retains_result() {
    let fixture = Fixture::new(Profile::Observe);
    let started = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"app.list","args":{}}}),
        )
        .await;
    assert!(started.ok, "{started:?}");
    let id = started.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let job = wait_job(&fixture, &id).await;
    assert_eq!(job["state"], "succeeded");
    assert_eq!(job["command"], "app.list");
    assert_eq!(job["result"]["ok"], true);
    assert_eq!(job["result"]["command"], "app.list");
}

#[tokio::test]
async fn job_wrapper_cannot_turn_observe_into_mutation_authority() {
    let fixture = Fixture::new(Profile::Observe);
    let node = fixture.find("Export").await;
    let reference = node["nodes"][0]["ref"].clone();
    let started = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"ui.invoke","args":{"ref":reference,"action":"click"}}}),
        )
        .await;
    assert!(started.ok, "{started:?}");
    let id = started.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let job = wait_job(&fixture, &id).await;
    assert_eq!(job["state"], "failed");
    assert_eq!(job["result"]["error"]["code"], "PolicyDenied");
    assert_eq!(fixture.desktop.invocations(), 0);
}

#[tokio::test]
async fn jobs_are_not_visible_across_sessions() {
    let fixture = Fixture::new(Profile::Observe);
    let started = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"app.list","args":{}}}),
        )
        .await;
    let id = started.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other_session = fixture
        .broker
        .clone()
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: "jobs.get".into(),
                args: json!({"job_id":id}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(other_session.error.unwrap().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn jobs_list_is_session_scoped_and_newest_first() {
    let fixture = Fixture::new(Profile::Observe);
    let first = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"app.list","args":{}}}),
        )
        .await;
    let first_id = first.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"window.list","args":{}}}),
        )
        .await;
    let second_id = second.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let listed = fixture.call("jobs.list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    let jobs = listed.data.unwrap()["jobs"].as_array().unwrap().clone();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["id"].as_str(), Some(second_id.as_str()));
    assert_eq!(jobs[1]["id"].as_str(), Some(first_id.as_str()));

    let other = fixture
        .broker
        .clone()
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: "jobs.list".into(),
                args: json!({}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(other.ok, "{other:?}");
    assert_eq!(other.data.unwrap()["jobs"], json!([]));
}

#[tokio::test]
async fn job_events_are_visible_only_to_the_owning_session() {
    let fixture = Fixture::new(Profile::Observe);
    let started = fixture
        .call(
            "jobs.start",
            json!({"request":{"command":"app.list","args":{}}}),
        )
        .await;
    let id = started.data.unwrap()["job"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = wait_job(&fixture, &id).await;

    let owner_events = fixture.broker.replay_for(&fixture.session, 0).unwrap();
    assert!(owner_events.iter().any(|event| {
        event.event.kind == "job.succeeded"
            && event.event.attributes.get("job_id") == Some(&json!(id))
    }));

    let stranger = unique_id();
    let stranger_events = fixture.broker.replay_for(&stranger, 0).unwrap();
    assert!(
        !stranger_events
            .iter()
            .any(|event| event.event.kind.starts_with("job."))
    );
    assert!(
        stranger_events
            .iter()
            .any(|event| event.event.kind == "command_start")
    );
}

fn workflow_fixture() -> Fixture {
    let mut config = PolicyConfig {
        profile: Profile::Desktop,
        ..Default::default()
    };
    config.allow.extend(
        ["workflow.record", "workflow.manage", "clipboard.write"]
            .into_iter()
            .map(String::from),
    );
    let fixture = Fixture::with_policy(config);
    fixture
        .broker
        .configure_workflows(&fixture._dir.path().join("workflows"))
        .unwrap();
    fixture
}

async fn record_clipboard_trace(fixture: &Fixture, text: &str) -> String {
    let started = fixture
        .call(
            "workflow.record.start",
            json!({"name":"clipboard-demo","intent":"Write clipboard text","capture_values":true}),
        )
        .await;
    assert!(started.ok, "{started:?}");
    let written = fixture.call("clipboard.write", json!({"text":text})).await;
    assert!(written.ok, "{written:?}");
    let stopped = fixture
        .call("workflow.record.stop", json!({"successful":true}))
        .await;
    assert!(stopped.ok, "{stopped:?}");
    stopped.data.unwrap()["trace"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn revoked_broker_sessions_do_not_exhaust_workflow_recording_capacity() {
    let fixture = workflow_fixture();
    for index in 0..64 {
        let session = unique_id();
        let started = fixture
            .broker
            .clone()
            .execute(
                session.clone(),
                unique_id(),
                ExecuteRequest {
                    command: "workflow.record.start".into(),
                    args: json!({"name":"discarded","capture_values":true}),
                    dry_run: false,
                    backend: None,
                },
                CancellationToken::new(),
            )
            .await;
        assert!(started.ok, "iteration {index}: {started:?}");
        fixture.broker.revoke_session(&session);
    }
    let traces = fixture.call("workflow.traces.list", json!({})).await;
    assert!(traces.ok, "{traces:?}");
    assert_eq!(traces.data.unwrap()["traces"], json!([]));
    // The normal broker path can still record and finish a new authorized session.
    let completed = record_clipboard_trace(&fixture, "retained-owner-library").await;
    fixture.broker.revoke_session(&fixture.session);
    let traces = fixture.call("workflow.traces.list", json!({})).await;
    assert!(traces.ok, "{traces:?}");
    let data = traces.data.unwrap();
    assert_eq!(data["traces"].as_array().unwrap().len(), 1);
    assert_eq!(data["traces"][0]["id"], completed);
}

#[tokio::test]
async fn workflow_recording_requires_explicit_scope() {
    let fixture = Fixture::new(Profile::Desktop);
    let result = fixture
        .call(
            "workflow.record.start",
            json!({"name":"denied","capture_values":false}),
        )
        .await;
    assert_eq!(result.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[tokio::test]
async fn metadata_only_workflow_trace_redacts_values_and_cannot_compile() {
    let fixture = workflow_fixture();
    let secret = "do-not-store-this-value";
    let started = fixture
        .call(
            "workflow.record.start",
            json!({"name":"private","intent":"privacy test","capture_values":false}),
        )
        .await;
    assert!(started.ok, "{started:?}");
    assert!(
        fixture
            .call("clipboard.write", json!({"text":secret}))
            .await
            .ok
    );
    let stopped = fixture
        .call("workflow.record.stop", json!({"successful":true}))
        .await;
    assert!(stopped.ok, "{stopped:?}");
    let trace = stopped.data.unwrap()["trace"].clone();
    let serialized = serde_json::to_string(&trace).unwrap();
    assert!(!serialized.contains(secret));
    assert_eq!(trace["steps"][0]["redacted"], true);
    let trace_id = trace["id"].as_str().unwrap();
    let compiled = fixture
        .call(
            "workflow.compile",
            json!({"trace_ids":[trace_id],"name":"private-copy"}),
        )
        .await;
    assert_eq!(compiled.error.unwrap().code, ErrorCode::Conflict);
}

#[tokio::test]
async fn learned_workflow_infers_input_verifies_replays_promotes_and_executes() {
    let fixture = workflow_fixture();
    let first = record_clipboard_trace(&fixture, "alpha").await;
    let second = record_clipboard_trace(&fixture, "beta").await;
    let compiled = fixture
        .call(
            "workflow.compile",
            json!({
                "trace_ids":[first,second],
                "name":"clipboard-copy",
                "description":"Write caller-provided text to the clipboard."
            }),
        )
        .await;
    assert!(compiled.ok, "{compiled:?}");
    let candidate = compiled.data.unwrap()["candidate"].clone();
    let candidate_id = candidate["id"].as_str().unwrap().to_owned();
    let candidates = fixture.call("workflow.candidates.list", json!({})).await;
    assert!(candidates.ok, "{candidates:?}");
    let candidates = candidates.data.unwrap()["candidates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["id"], candidate_id);
    assert_eq!(candidates[0]["name"], "clipboard-copy");
    assert_eq!(candidates[0]["source_trace_count"], 2);
    assert_eq!(candidates[0]["static_verified"], false);
    assert_eq!(candidates[0]["successful_replays"], 0);
    assert_eq!(candidates[0]["status"], "valid");
    assert_eq!(
        candidate["recipe"]["inputs"]["step1_text"]["kind"],
        "string"
    );
    assert_eq!(
        candidate["recipe"]["steps"][0]["args"]["text"],
        json!({"$var":"/inputs/step1_text"})
    );

    let premature = fixture
        .call(
            "workflow.replay",
            json!({"candidate_id":candidate_id,"inputs":{"step1_text":"gamma"}}),
        )
        .await;
    assert_eq!(premature.error.unwrap().code, ErrorCode::Conflict);

    let verified = fixture
        .call("workflow.verify", json!({"candidate_id":candidate_id}))
        .await;
    assert!(verified.ok, "{verified:?}");
    let replayed = fixture
        .call(
            "workflow.replay",
            json!({"candidate_id":candidate_id,"inputs":{"step1_text":"gamma"}}),
        )
        .await;
    assert!(replayed.ok, "{replayed:?}");
    assert_eq!(replayed.data.unwrap()["completed"], true);
    let candidates = fixture.call("workflow.candidates.list", json!({})).await;
    assert!(candidates.ok, "{candidates:?}");
    let candidates = candidates.data.unwrap()["candidates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(candidates[0]["static_verified"], true);
    assert_eq!(candidates[0]["successful_replays"], 1);
    assert_eq!(candidates[0]["status"], "valid");

    let promoted = fixture
        .call(
            "workflow.promote",
            json!({"candidate_id":candidate_id,"slug":"clipboard-learned"}),
        )
        .await;
    assert!(promoted.ok, "{promoted:?}");
    assert_eq!(
        promoted.data.unwrap()["capability"]["name"],
        "recipe.clipboard-learned.run"
    );

    assert!(
        fixture
            .call(
                "workflow.record.start",
                json!({"name":"promoted-run","capture_values":true}),
            )
            .await
            .ok
    );
    let executed = fixture
        .call(
            "recipe.clipboard-learned.run",
            json!({"step1_text":"delta"}),
        )
        .await;
    assert!(executed.ok, "{executed:?}");
    let captured = fixture
        .call("workflow.record.stop", json!({"successful":true}))
        .await;
    assert!(captured.ok, "{captured:?}");
    let trace = &captured.data.unwrap()["trace"];
    assert_eq!(trace["steps"].as_array().unwrap().len(), 1);
    assert_eq!(trace["steps"][0]["command"], "clipboard.write");
    assert_eq!(trace["steps"][0]["args"]["text"], "delta");

    let demoted = fixture
        .call("workflow.demote", json!({"slug":"clipboard-learned"}))
        .await;
    assert!(demoted.ok, "{demoted:?}");
    let gone = fixture
        .call(
            "capabilities.describe",
            json!({"name":"recipe.clipboard-learned.run"}),
        )
        .await;
    assert_eq!(gone.error.unwrap().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn official_skill_guided_workflow_distills_into_recipe_capability() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../skills/semwright-workflow-distillation");
    let skill = semwright_skills::load(&root).expect("official workflow Skill validates");
    let required = skill
        .requirements
        .as_ref()
        .expect("official Skill declares objective requirements")
        .semwright
        .capabilities
        .iter()
        .filter_map(|requirement| requirement.id.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    for id in [
        "workflow.record.start",
        "workflow.record.stop",
        "workflow.compile",
        "workflow.verify",
        "workflow.replay",
        "workflow.promote",
    ] {
        assert!(required.contains(id), "Skill requirement missing {id}");
    }

    let fixture = workflow_fixture();
    let first = record_clipboard_trace(&fixture, "skill-alpha").await;
    let second = record_clipboard_trace(&fixture, "skill-beta").await;
    let compiled = fixture
        .call(
            "workflow.compile",
            json!({
                "trace_ids":[first,second],
                "name":"skill-guided-clipboard",
                "description":"Deterministic fixture representing successful Skill-guided execution."
            }),
        )
        .await;
    assert!(compiled.ok, "{compiled:?}");
    let candidate_id = compiled.data.unwrap()["candidate"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    assert!(
        fixture
            .call("workflow.verify", json!({"candidate_id":candidate_id}))
            .await
            .ok
    );
    assert!(
        fixture
            .call(
                "workflow.replay",
                json!({"candidate_id":candidate_id,"inputs":{"step1_text":"skill-gamma"}}),
            )
            .await
            .ok
    );
    let promoted = fixture
        .call(
            "workflow.promote",
            json!({"candidate_id":candidate_id,"slug":"skill-guided-clipboard"}),
        )
        .await;
    assert!(promoted.ok, "{promoted:?}");
    assert_eq!(
        promoted.data.unwrap()["capability"]["name"],
        "recipe.skill-guided-clipboard.run"
    );

    let described = fixture
        .call(
            "capabilities.describe",
            json!({"name":"recipe.skill-guided-clipboard.run"}),
        )
        .await;
    assert!(described.ok, "{described:?}");
    assert_eq!(described.data.unwrap()["provenance"]["source"], "recipe");
}

#[tokio::test]
async fn repeated_workflows_surface_suggestions_compile_and_resurface_after_new_evidence() {
    let fixture = workflow_fixture();
    record_clipboard_trace(&fixture, "alpha").await;
    record_clipboard_trace(&fixture, "beta").await;

    let early = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(early.ok, "{early:?}");
    assert!(
        early.data.unwrap()["suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    record_clipboard_trace(&fixture, "gamma").await;
    let own_events = fixture.broker.replay_for(&fixture.session, 0).unwrap();
    assert!(
        own_events
            .iter()
            .any(|event| event.event.kind == "workflow.pattern.detected")
    );
    let stranger_events = fixture.broker.replay_for(&unique_id(), 0).unwrap();
    assert!(
        !stranger_events
            .iter()
            .any(|event| event.event.kind == "workflow.pattern.detected")
    );

    let suggestions = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(suggestions.ok, "{suggestions:?}");
    let row = suggestions.data.unwrap()["suggestions"][0].clone();
    assert_eq!(row["occurrences"], 3);
    assert_eq!(row["compile_ready_count"], 3);
    assert_eq!(row["suggested_name"], "clipboard-demo");
    assert!(
        row["varying_arguments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| {
                value["step"] == 0
                    && value["location_digest"]
                        .as_str()
                        .is_some_and(|digest| digest.len() == 24)
                    && value["kind"] == "string"
            })
    );
    let suggestion_id = row["suggestion_id"].as_str().unwrap().to_owned();

    let compiled = fixture
        .call(
            "workflow.suggestion.compile",
            json!({"suggestion_id":suggestion_id}),
        )
        .await;
    assert!(compiled.ok, "{compiled:?}");
    let candidate = compiled.data.unwrap()["candidate"].clone();
    assert_eq!(
        candidate["recipe"]["inputs"]["step1_text"]["kind"],
        "string"
    );
    assert_eq!(candidate["source_trace_ids"].as_array().unwrap().len(), 3);

    let dismissed = fixture
        .call(
            "workflow.suggestion.dismiss",
            json!({"suggestion_id":suggestion_id}),
        )
        .await;
    assert!(dismissed.ok, "{dismissed:?}");
    let hidden = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(hidden.ok, "{hidden:?}");
    assert!(
        hidden.data.unwrap()["suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    record_clipboard_trace(&fixture, "delta").await;
    let resurfaced = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(resurfaced.ok, "{resurfaced:?}");
    let row = resurfaced.data.unwrap()["suggestions"][0].clone();
    assert_eq!(row["occurrences"], 4);
    assert_eq!(row["resurfaced"], true);

    let dismissed = fixture
        .call(
            "workflow.suggestion.dismiss",
            json!({"suggestion_id":suggestion_id,"permanent":true}),
        )
        .await;
    assert!(dismissed.ok, "{dismissed:?}");
    record_clipboard_trace(&fixture, "epsilon").await;
    let still_hidden = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(still_hidden.ok, "{still_hidden:?}");
    assert!(
        still_hidden.data.unwrap()["suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let restored = fixture
        .call(
            "workflow.suggestion.restore",
            json!({"suggestion_id":suggestion_id}),
        )
        .await;
    assert!(restored.ok, "{restored:?}");
    let visible = fixture.call("workflow.suggestions.list", json!({})).await;
    assert!(visible.ok, "{visible:?}");
    assert_eq!(visible.data.unwrap()["suggestions"][0]["occurrences"], 5);
}

#[tokio::test]
async fn v3_proposal_is_sanitized_plannable_and_requires_acceptance_before_persistence() {
    let fixture = workflow_fixture();
    record_clipboard_trace(&fixture, "alpha").await;
    record_clipboard_trace(&fixture, "beta").await;
    record_clipboard_trace(&fixture, "gamma").await;

    let events = fixture.broker.replay_for(&fixture.session, 0).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.event.kind == "workflow.proposal.ready")
    );
    assert!(
        !fixture
            .broker
            .replay_for(&unique_id(), 0)
            .unwrap()
            .iter()
            .any(|event| event.event.kind == "workflow.proposal.ready")
    );

    let listed = fixture.call("workflow.proposals.list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    let proposal = listed.data.unwrap()["proposals"][0].clone();
    assert_eq!(proposal["static_verified"], true);
    assert_eq!(proposal["evidence"]["source_trace_count"], 3);
    assert_eq!(proposal["evidence"]["tier"], "standard");
    assert_eq!(proposal["inputs"][0]["kind"], "string");
    let encoded = serde_json::to_string(&proposal).unwrap();
    assert!(!encoded.contains("alpha"));
    assert!(!encoded.contains("beta"));
    assert!(!encoded.contains("gamma"));
    assert!(!encoded.contains("trace-"));
    assert!(proposal.get("fingerprint").is_none());
    assert!(proposal.get("candidate_id").is_none());
    assert!(proposal.get("candidate_fingerprint").is_none());

    let before = fixture.call("workflow.candidates.list", json!({})).await;
    assert!(before.ok, "{before:?}");
    assert!(
        before.data.unwrap()["candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let proposal_id = proposal["id"].as_str().unwrap().to_owned();
    let plan = fixture
        .call(
            "workflow.proposal.plan",
            json!({"proposal_id":proposal_id,"inputs":{"step1_text":"delta"}}),
        )
        .await;
    assert!(plan.ok, "{plan:?}");
    assert_eq!(plan.data.as_ref().unwrap()["plan"]["dry_run"], true);
    assert!(plan.data.as_ref().unwrap().get("candidate_id").is_none());

    let still_empty = fixture.call("workflow.candidates.list", json!({})).await;
    assert!(still_empty.ok, "{still_empty:?}");
    assert!(
        still_empty.data.unwrap()["candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let accepted = fixture
        .call(
            "workflow.proposal.accept",
            json!({"proposal_id":proposal_id}),
        )
        .await;
    assert!(accepted.ok, "{accepted:?}");
    let candidate = accepted.data.unwrap()["candidate"].clone();
    assert_eq!(candidate["static_verified"], true);
    assert_eq!(candidate["successful_replays"], 0);

    let premature = fixture
        .call(
            "workflow.promote",
            json!({"candidate_id":candidate["id"],"slug":"v3-premature"}),
        )
        .await;
    assert_eq!(premature.error.unwrap().code, ErrorCode::Conflict);

    let replayed = fixture
        .call(
            "workflow.replay",
            json!({"candidate_id":candidate["id"],"inputs":{"step1_text":"delta"}}),
        )
        .await;
    assert!(replayed.ok, "{replayed:?}");
    let promoted = fixture
        .call(
            "workflow.promote",
            json!({"candidate_id":candidate["id"],"slug":"v3-clipboard"}),
        )
        .await;
    assert!(promoted.ok, "{promoted:?}");
}

#[tokio::test]
async fn v3_proposal_identity_changes_with_new_evidence_and_stale_accept_fails() {
    let fixture = workflow_fixture();
    record_clipboard_trace(&fixture, "alpha").await;
    record_clipboard_trace(&fixture, "beta").await;
    record_clipboard_trace(&fixture, "gamma").await;

    let first = fixture.call("workflow.proposals.list", json!({})).await;
    let old_id = first.data.unwrap()["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    record_clipboard_trace(&fixture, "delta").await;
    let second = fixture.call("workflow.proposals.list", json!({})).await;
    let new_id = second.data.unwrap()["proposals"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(old_id, new_id);

    let stale = fixture
        .call("workflow.proposal.accept", json!({"proposal_id":old_id}))
        .await;
    assert_eq!(stale.error.unwrap().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn learned_workflow_reacquires_ephemeral_refs_before_mutation() {
    let fixture = workflow_fixture();
    assert!(
        fixture
            .call(
                "workflow.record.start",
                json!({"name":"export-click","capture_values":true}),
            )
            .await
            .ok
    );
    let found = fixture.find("Export").await;
    let reference = found["nodes"][0]["ref"].clone();
    assert!(fixture.call("ui.invoke", json!({"ref":reference})).await.ok);
    assert_eq!(fixture.desktop.invocations(), 1);
    let stopped = fixture
        .call("workflow.record.stop", json!({"successful":true}))
        .await;
    let trace_id = stopped.data.unwrap()["trace"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let compiled = fixture
        .call(
            "workflow.compile",
            json!({"trace_ids":[trace_id],"name":"export-click"}),
        )
        .await;
    assert!(compiled.ok, "{compiled:?}");
    let candidate = compiled.data.unwrap()["candidate"].clone();
    assert_eq!(
        candidate["recipe"]["steps"][1]["args"]["ref"],
        json!({"$var":"/steps/step-1/nodes/0/ref"})
    );
    let candidate_id = candidate["id"].as_str().unwrap();
    assert!(
        fixture
            .call("workflow.verify", json!({"candidate_id":candidate_id}))
            .await
            .ok
    );
    let replayed = fixture
        .call(
            "workflow.replay",
            json!({"candidate_id":candidate_id,"inputs":{}}),
        )
        .await;
    assert!(replayed.ok, "{replayed:?}");
    assert_eq!(fixture.desktop.invocations(), 2);
}

async fn promote_clipboard_workflow(fixture: &Fixture, slug: &str) -> String {
    let first = record_clipboard_trace(fixture, "alpha").await;
    let second = record_clipboard_trace(fixture, "beta").await;
    let compiled = fixture
        .call(
            "workflow.compile",
            json!({
                "trace_ids":[first,second],
                "name":"clipboard-restart",
                "description":"Write caller-provided text to the clipboard."
            }),
        )
        .await;
    assert!(compiled.ok, "{compiled:?}");
    let candidate_id = compiled.data.unwrap()["candidate"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        fixture
            .call("workflow.verify", json!({"candidate_id":candidate_id}))
            .await
            .ok
    );
    assert!(
        fixture
            .call(
                "workflow.replay",
                json!({"candidate_id":candidate_id,"inputs":{"step1_text":"gamma"}}),
            )
            .await
            .ok
    );
    let promoted = fixture
        .call(
            "workflow.promote",
            json!({"candidate_id":candidate_id,"slug":slug}),
        )
        .await;
    assert!(promoted.ok, "{promoted:?}");
    candidate_id
}

fn restarted_workflow_broker(root: &std::path::Path) -> (Arc<Broker>, Arc<FakeDesktop>, Value) {
    let mut config = PolicyConfig {
        profile: Profile::Desktop,
        ..Default::default()
    };
    config.allow.extend(
        ["workflow.record", "workflow.manage", "clipboard.write"]
            .into_iter()
            .map(String::from),
    );
    let audit = Audit::open(
        &root.join(format!("audit-restart-{}", unique_id())),
        65536,
        2,
    )
    .unwrap();
    let desktop = Arc::new(FakeDesktop::new());
    let broker = Broker::new(
        Policy::new(config).unwrap(),
        vec![desktop.clone()],
        audit,
        Arc::new(NoApprover),
        None,
        json!({"fixture":true,"restart":true}),
        true,
    )
    .unwrap();
    let restored = broker.configure_workflows(&root.join("workflows")).unwrap();
    (broker, desktop, restored)
}

#[tokio::test]
async fn learned_workflow_survives_broker_restart_and_executes() {
    let fixture = workflow_fixture();
    promote_clipboard_workflow(&fixture, "clipboard-restart").await;

    let (broker, _desktop, restored) = restarted_workflow_broker(fixture._dir.path());
    assert!(
        restored["restored"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value == "recipe.clipboard-restart.run")
    );
    assert!(restored["stale"].as_array().unwrap().is_empty());

    let executed = broker
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: "recipe.clipboard-restart.run".into(),
                args: json!({"step1_text":"after-restart"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(executed.ok, "{executed:?}");
    assert_eq!(executed.data.unwrap()["completed"], true);
}

#[tokio::test]
async fn descriptor_drift_prevents_restoring_persisted_workflow() {
    let fixture = workflow_fixture();
    promote_clipboard_workflow(&fixture, "clipboard-drift").await;

    let store = fixture._dir.path().join("workflows/workflows.json");
    let mut persisted: Value = serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
    let promotion = &mut persisted["promotions"].as_array_mut().unwrap()[0];
    promotion["candidate"]["source_descriptor_sha256"]["clipboard.write"] =
        Value::String("0".repeat(64));
    std::fs::write(&store, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();

    let (broker, _desktop, restored) = restarted_workflow_broker(fixture._dir.path());
    assert!(restored["restored"].as_array().unwrap().is_empty());
    assert_eq!(restored["stale"].as_array().unwrap().len(), 1);

    let described = broker
        .execute(
            unique_id(),
            unique_id(),
            ExecuteRequest {
                command: "capabilities.describe".into(),
                args: json!({"name":"recipe.clipboard-drift.run"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert_eq!(described.error.unwrap().code, ErrorCode::NotFound);
}

/// Native Blender fixture: counts executions so plans can prove they never dispatch.
struct RouteBlender {
    available: bool,
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl semwright_backend_api::Backend for RouteBlender {
    fn name(&self) -> &'static str {
        "blender"
    }
    fn supports(&self, command: &str) -> bool {
        matches!(command, "blender.object.list" | "blender.object.transform")
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| "blender.session".into())
    }
    async fn probe(&self) -> Vec<semwright_types::Feature> {
        vec![semwright_backend_api::feature(
            "blender",
            "blender.session",
            self.available,
            "Route-plan Blender fixture",
            "",
        )]
    }
    async fn execute(
        &self,
        _: &semwright_backend_api::Context,
        command: &str,
        _: &Value,
    ) -> semwright_types::Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match command {
            "blender.object.list" => Ok(json!({"objects":[],"truncated":false})),
            _ => Err(semwright_types::Error::new(
                ErrorCode::Unsupported,
                "Unsupported fixture operation",
            )),
        }
    }
}
/// Accessibility fixture standing in for a live UI backend.
struct RouteAccessibility {
    calls: AtomicUsize,
}
#[async_trait::async_trait]
impl semwright_backend_api::Backend for RouteAccessibility {
    fn name(&self) -> &'static str {
        "windows"
    }
    fn supports(&self, command: &str) -> bool {
        command == "ui.invoke"
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| "ui.session".into())
    }
    async fn probe(&self) -> Vec<semwright_types::Feature> {
        vec![semwright_backend_api::feature(
            "windows",
            "ui.session",
            true,
            "Route-plan accessibility fixture",
            "",
        )]
    }
    async fn execute(
        &self,
        _: &semwright_backend_api::Context,
        _: &str,
        _: &Value,
    ) -> semwright_types::Result<Value> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"invoked":true}))
    }
}
struct RouteFixture {
    broker: Arc<Broker>,
    blender: Arc<RouteBlender>,
    ui: Arc<RouteAccessibility>,
    _dir: tempfile::TempDir,
    session: String,
}
impl RouteFixture {
    fn new(blender_available: bool, apps: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let blender = Arc::new(RouteBlender {
            available: blender_available,
            calls: AtomicUsize::new(0),
        });
        let ui = Arc::new(RouteAccessibility {
            calls: AtomicUsize::new(0),
        });
        let policy = Policy::new(PolicyConfig {
            profile: Profile::Desktop,
            allow: ["blender.observe", "blender.modify", "ui.invoke"]
                .into_iter()
                .map(String::from)
                .collect(),
            apps: apps.iter().map(|app| app.to_string()).collect(),
            ..Default::default()
        })
        .unwrap();
        let broker = Broker::new(
            policy,
            vec![blender.clone(), ui.clone()],
            audit,
            Arc::new(NoApprover),
            None,
            json!({"fixture":"route-plan"}),
            false,
        )
        .unwrap();
        Self {
            broker,
            blender,
            ui,
            _dir: dir,
            session: unique_id(),
        }
    }
    async fn call(&self, command: &str, args: Value) -> Envelope {
        self.broker
            .clone()
            .execute(
                self.session.clone(),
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
    fn dispatched(&self) -> usize {
        self.blender.calls.load(Ordering::SeqCst) + self.ui.calls.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn route_plan_prefers_native_blender_over_accessibility_without_executing() {
    let f = RouteFixture::new(true, &[]);
    let r = f
        .call(
            "route.plan",
            json!({"candidates":[
                {"command":"ui.invoke"},
                {"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}}
            ]}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    let selected = &plan["selected"];
    assert_eq!(selected["index"], 1);
    assert_eq!(selected["command"], "blender.object.transform");
    assert_eq!(selected["route"], "blender");
    assert_eq!(selected["provider_id"], "blender-native");
    assert_eq!(selected["route_level"], 1);
    assert_eq!(selected["level"], "native");
    assert_eq!(selected["fidelity"], "exact");
    assert_eq!(plan["candidates"][1]["status"], "selected");
    let ui = &plan["candidates"][0];
    assert_eq!(ui["status"], "eligible");
    assert_eq!(ui["route"], "windows");
    assert_eq!(ui["route_level"], 3);
    assert_eq!(ui["fidelity"], "semantic");
    assert_eq!(plan["escalation"]["automatic"], false);
    assert_eq!(plan["equivalence"], "asserted_by_caller");
    assert_eq!(f.dispatched(), 0, "planning must never dispatch");
}

#[tokio::test]
async fn route_plan_names_the_route_execution_takes() {
    let f = RouteFixture::new(true, &[]);
    let plan = f
        .call(
            "route.plan",
            json!({"candidates":[{"command":"blender.object.list"}]}),
        )
        .await;
    assert!(plan.ok, "{plan:?}");
    let planned = plan.data.unwrap()["selected"]["route"].clone();
    let executed = f.call("blender.object.list", json!({})).await;
    assert!(executed.ok, "{executed:?}");
    assert_eq!(planned, json!(executed.execution.backend));
    assert_eq!(f.blender.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn route_plan_shows_unavailable_native_route_instead_of_falling_back() {
    let f = RouteFixture::new(false, &[]);
    let r = f
        .call(
            "route.plan",
            json!({"candidates":[
                {"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}},
                {"command":"ui.invoke"}
            ]}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    assert_eq!(plan["candidates"][0]["status"], "unavailable");
    assert!(plan["candidates"][0]["route"].is_null());
    assert_eq!(plan["selected"]["command"], "ui.invoke");
    assert_eq!(plan["selected"]["route_level"], 3);
    assert_eq!(f.dispatched(), 0);
    // Execution of the native command still fails closed; the plan did not reroute it.
    let executed = f
        .call(
            "blender.object.transform",
            json!({"name":"Cube","location":[1,2,3]}),
        )
        .await;
    assert!(!executed.ok);
    assert_eq!(executed.error.unwrap().code, ErrorCode::Unavailable);
    assert_eq!(f.dispatched(), 0);
}

#[tokio::test]
async fn route_plan_never_selects_denied_or_unknown_candidates() {
    let f = RouteFixture::new(true, &["org.example.Other"]);
    let r = f
        .call(
            "route.plan",
            json!({"candidates":[
                {"command":"blender.object.list"},
                {"command":"example.missing.command"}
            ]}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    assert!(plan["selected"].is_null());
    assert_eq!(plan["candidates"][0]["status"], "policy_denied");
    assert_eq!(plan["candidates"][0]["route_level"], 1);
    assert_eq!(plan["candidates"][1]["status"], "unknown_command");
    assert_eq!(f.dispatched(), 0);
}

#[tokio::test]
async fn route_plan_bounds_candidate_count() {
    let f = RouteFixture::new(true, &[]);
    let candidates: Vec<Value> = (0..9)
        .map(|_| json!({"command":"blender.object.list"}))
        .collect();
    let r = f.call("route.plan", json!({"candidates":candidates})).await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().code, ErrorCode::InvalidArgument);
    let empty = f.call("route.plan", json!({"candidates":[]})).await;
    assert!(!empty.ok);
}

#[tokio::test]
async fn route_plan_proposes_routes_for_an_intent_without_executing() {
    let f = RouteFixture::new(true, &[]);
    let r = f
        .call(
            "route.plan",
            json!({
                "intent":"object.transform",
                "target":{"app":"blender","object":"Cube"},
                "value":{"location":[1,2,3]}
            }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    assert_eq!(plan["intent"]["name"], "object.transform");
    assert_eq!(plan["equivalence"], "declared_by_semwright");
    let selected = &plan["selected"];
    assert_eq!(selected["command"], "blender.object.transform");
    assert_eq!(selected["proposed_by"], "semwright");
    assert_eq!(selected["route_level"], 1);
    assert_eq!(selected["args"], json!({"name":"Cube","location":[1,2,3]}));
    assert_eq!(plan["escalation"]["automatic"], false);
    assert_eq!(plan["escalation"]["ladder"], json!([0]));
    assert_eq!(f.dispatched(), 0, "planning must never dispatch");
}

#[tokio::test]
async fn route_plan_intent_reports_what_each_level_still_needs() {
    let f = RouteFixture::new(true, &[]);
    let r = f
        .call(
            "route.plan",
            json!({
                "intent":"text.set",
                "target":{"app":"Figma","name":"Title"},
                "value":"Launch day"
            }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    let rows = plan["candidates"].as_array().unwrap();
    let commands: Vec<&str> = rows
        .iter()
        .map(|row| row["command"].as_str().unwrap())
        .collect();
    assert_eq!(
        commands,
        [
            "driver.figma.text.patch",
            "browser.element.fill",
            "ui.set_text",
            "input.type"
        ]
    );
    // No Figma driver is connected in this fixture: the native route is named, not hidden.
    assert_eq!(rows[0]["status"], "not_installed");
    assert_eq!(rows[0]["route_level"], 1);
    assert!(rows[0]["resolve_with"].is_null());
    // The accessibility route needs a live element and says how to get one.
    assert_eq!(rows[2]["status"], "needs_target");
    assert_eq!(rows[2]["missing"], "ref");
    assert_eq!(rows[2]["route_level"], 3);
    assert_eq!(
        rows[2]["resolve_with"],
        json!({"command":"ui.find","args":{"selector":{"app":"Figma","name":{"op":"exact","value":"Title"}}}})
    );
    assert!(
        plan["selected"].is_null(),
        "nothing is planned without a target"
    );
    assert_eq!(plan["escalation"]["ladder"], json!([]));
    assert_eq!(f.dispatched(), 0);
}

#[tokio::test]
async fn route_plan_intent_keeps_stale_references_and_caller_candidates_apart() {
    let f = RouteFixture::new(true, &[]);
    let r = f
        .call(
            "route.plan",
            json!({
                "intent":"element.activate",
                "target":{"ref":"ui:0123456789abcdef0123456789abcdef"},
                "candidates":[{"command":"blender.object.list"}]
            }),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let plan = r.data.unwrap();
    assert_eq!(plan["equivalence"], "mixed");
    let rows = plan["candidates"].as_array().unwrap();
    assert_eq!(rows[1]["command"], "ui.invoke");
    assert_eq!(rows[1]["status"], "stale_reference");
    // The pixel route needs a window reference; a ui: reference is not reused for it.
    assert_eq!(rows[2]["command"], "pointer.click_at");
    assert_eq!(rows[2]["status"], "needs_target");
    assert_eq!(rows[2]["missing"], "ref");
    assert_eq!(rows[3]["proposed_by"], "caller");
    assert_eq!(plan["selected"]["index"], 3);
    assert_eq!(f.dispatched(), 0);
}

#[tokio::test]
async fn route_plan_rejects_unknown_intents_and_oversized_mixes() {
    let f = RouteFixture::new(true, &[]);
    let unknown = f.call("route.plan", json!({"intent":"teleport"})).await;
    assert!(!unknown.ok);
    assert_eq!(unknown.error.unwrap().code, ErrorCode::InvalidArgument);
    let neither = f.call("route.plan", json!({})).await;
    assert!(!neither.ok);
    let candidates: Vec<Value> = (0..8)
        .map(|_| json!({"command":"blender.object.list"}))
        .collect();
    let crowded = f
        .call(
            "route.plan",
            json!({"intent":"text.set","target":{"app":"Figma"},"value":"x","candidates":candidates}),
        )
        .await;
    assert!(!crowded.ok);
    assert_eq!(crowded.error.unwrap().code, ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn executions_report_the_selected_route_and_fidelity_only_on_success() {
    let f = RouteFixture::new(true, &[]);
    let native = f.call("blender.object.list", json!({})).await;
    assert!(native.ok, "{native:?}");
    assert_eq!(native.execution.route_level, Some(1));
    assert_eq!(
        native.execution.fidelity,
        Some(semwright_types::RouteFidelity::Exact)
    );
    let wire = serde_json::to_value(&native).unwrap();
    assert_eq!(wire["execution"]["route_level"], 1);
    assert_eq!(wire["execution"]["fidelity"], "exact");

    let planned = f
        .call(
            "route.plan",
            json!({"candidates":[{"command":"blender.object.list"}]}),
        )
        .await;
    assert!(planned.ok, "{planned:?}");
    assert_eq!(planned.execution.route_level, Some(0));
    assert_eq!(
        planned.execution.fidelity,
        Some(semwright_types::RouteFidelity::Broker)
    );

    let unknown = f.call("example.missing.command", json!({})).await;
    assert!(!unknown.ok);
    assert_eq!(unknown.execution.route_level, None);
    assert_eq!(unknown.execution.fidelity, None);
    let wire = serde_json::to_value(&unknown).unwrap();
    assert!(wire["execution"].get("route_level").is_none());

    // No route is claimed for a native operation that never found a live backend.
    let offline = RouteFixture::new(false, &[]);
    let refused = offline.call("blender.object.list", json!({})).await;
    assert!(!refused.ok);
    assert_eq!(refused.execution.route_level, None);

    // A request that selected a route but did not succeed (declined confirmation or a backend
    // failure) names the selected route and claims no fidelity.
    let unsuccessful = f
        .call(
            "blender.object.transform",
            json!({"name":"Cube","location":[1,2,3]}),
        )
        .await;
    assert!(!unsuccessful.ok, "{unsuccessful:?}");
    assert_eq!(unsuccessful.execution.backend, "blender");
    assert_eq!(unsuccessful.execution.route_level, Some(1));
    assert_eq!(unsuccessful.execution.fidelity, None);
    let wire = serde_json::to_value(&unsuccessful).unwrap();
    assert!(wire["execution"].get("fidelity").is_none());
}

async fn call_with_id(f: &Fixture, session: &str, id: &str) -> Envelope {
    f.broker
        .clone()
        .execute(
            session.into(),
            id.into(),
            ExecuteRequest {
                command: "doctor".into(),
                args: json!({}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await
}

#[tokio::test]
async fn request_id_fence_is_per_session_and_never_fills_up() {
    let f = Fixture::new(Profile::Observe);
    let first = call_with_id(&f, &f.session, "first").await;
    assert!(first.ok, "{first:?}");
    let replay = call_with_id(&f, &f.session, "first").await;
    assert_eq!(replay.error.unwrap().code, ErrorCode::Conflict);
    // Another session may use the same client ID.
    let other = call_with_id(&f, "other-session", "first").await;
    assert!(other.ok, "{other:?}");
    // More calls than the per-session window never exhaust the fence.
    for index in 0..5_000 {
        let result = call_with_id(&f, &f.session, &format!("call-{index}")).await;
        assert!(result.ok, "call {index}: {:?}", result.error);
    }
    // Recent IDs stay fenced.
    let recent = call_with_id(&f, &f.session, "call-4999").await;
    assert_eq!(recent.error.unwrap().code, ErrorCode::Conflict);
}

#[tokio::test]
async fn a_project_row_for_a_program_without_a_driver_applies_to_its_windows() {
    use semwright_policy::{AppAccess, ProjectPolicy, Setting};
    use semwright_types::AppIdentity;
    let f = Fixture::new(Profile::Desktop);
    let root = f._dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    f.broker
        .configure_project_policies(&f._dir.path().join("permissions"))
        .unwrap();
    let projects = f.broker.projects().unwrap();
    let program = |executable: &str| AppIdentity {
        executable: executable.into(),
        package: None,
        pid: 4242,
        started: 7,
    };
    let editor = program("/opt/fixture/editor");
    let row = |look| AppAccess {
        look,
        edit: Setting::Ask,
        executable: None,
    };
    let mut policy = ProjectPolicy::start_working(
        "demo",
        "Demo",
        std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
        Vec::<String>::new(),
    )
    .unwrap();
    policy.apps.insert(editor.app_key(), row(Setting::Allow));
    projects.confirm(&policy).unwrap();

    // A search of the whole desktop asks once the session works in a project, so the
    // references of this test come from before that.
    let found = f.find("Export").await;
    let inspect = json!({"ref":found["nodes"][0]["ref"]});
    projects.bind(&f.session, "demo", None).unwrap();

    // A backend that cannot name the program leaves it under the row for other applications.
    let unnamed = f.call("ui.inspect", inspect.clone()).await;
    assert_eq!(unnamed.error.unwrap().code, ErrorCode::ConsentRequired);
    assert!(projects.seen_apps().is_empty());

    // The program the owner listed may be looked at without a question.
    f.desktop.set_program(Some(editor.clone()));
    let listed = f.call("ui.inspect", inspect.clone()).await;
    assert!(listed.ok, "{listed:?}");
    let seen = projects.seen_apps();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].app, editor.app_key());
    assert_eq!(seen[0].label, "editor");

    // Changing something in it still asks: it is not a typed operation.
    let invoke = f.call("ui.invoke", inspect.clone()).await;
    assert_eq!(invoke.error.unwrap().code, ErrorCode::ConsentRequired);
    assert_eq!(f.desktop.invocations(), 0);

    // A permissions check answers the same as execution for the same reference.
    let check = f
        .call(
            "permissions.check",
            json!({"steps":[
                {"command":"ui.inspect","args":inspect},
                {"command":"ui.invoke","args":inspect},
            ]}),
        )
        .await;
    assert!(check.ok, "{check:?}");
    let check = check.data.unwrap();
    assert_eq!(check["allowed"], json!([0]));
    assert_eq!(check["needed"], json!([1]));

    // The program is read once per reference; the reference goes stale with its process.
    let asked = f.desktop.identity_queries();
    assert!(f.call("ui.inspect", inspect.clone()).await.ok);
    assert_eq!(f.desktop.identity_queries(), asked);

    // Lets the next searches of the whole desktop through without a question.
    let mut searching = policy.clone();
    searching.other_apps.look = Setting::Allow;

    // A window of another program is not the listed application.
    f.desktop.set_program(Some(program("/tmp/other/editor")));
    f.desktop.disappear("toggle");
    projects.confirm(&searching).unwrap();
    let found = f.find("Export").await;
    projects.confirm(&policy).unwrap();
    let inspect = json!({"ref":found["nodes"][0]["ref"]});
    let other = f.call("ui.inspect", inspect.clone()).await;
    assert_eq!(other.error.unwrap().code, ErrorCode::ConsentRequired);
    assert_eq!(projects.seen_apps().len(), 2);

    // A row can also keep the project away from a program.
    f.desktop.set_program(Some(editor.clone()));
    f.desktop.disappear("save2");
    projects.confirm(&searching).unwrap();
    let found = f.find("Export").await;
    projects.confirm(&policy).unwrap();
    let inspect = json!({"ref":found["nodes"][0]["ref"]});
    let mut closed = (*projects.active(&f.session).unwrap().policy).clone();
    closed.apps.insert(editor.app_key(), row(Setting::Deny));
    projects.confirm(&closed).unwrap();
    let denied = f.call("ui.inspect", inspect).await;
    assert_eq!(denied.error.unwrap().code, ErrorCode::PolicyDenied);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn a_read_of_the_whole_desktop_does_not_go_around_a_project_row() {
    use semwright_policy::{AppAccess, Never, ProjectPolicy, Setting};
    use semwright_types::AppIdentity;
    let f = Fixture::new(Profile::Desktop);
    let root = f._dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    f.broker
        .configure_project_policies(&f._dir.path().join("permissions"))
        .unwrap();
    let projects = f.broker.projects().unwrap();
    let editor = AppIdentity {
        executable: "/opt/fixture/editor".into(),
        package: None,
        pid: 4242,
        started: 7,
    };
    f.desktop.set_program(Some(editor.clone()));
    let mut policy = ProjectPolicy::start_working(
        "demo",
        "Demo",
        std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
        Vec::<String>::new(),
    )
    .unwrap();
    projects.confirm(&policy).unwrap();
    projects.bind(&f.session, "demo", None).unwrap();

    let whole = [
        ("ui.snapshot", json!({})),
        (
            "ui.find",
            json!({"selector":{"name":{"value":"Export","op":"exact"}}}),
        ),
        ("ui.hit_test", json!({"x":1,"y":1})),
        // A process the backend cannot identify is not a way to name one application.
        ("ui.snapshot", json!({"app":"pid:1"})),
    ];
    let scoped = [
        ("ui.snapshot", json!({"app":"pid:4242"})),
        ("ui.find", json!({"selector":{"app":"pid:4242"}})),
    ];
    async fn outcomes(f: &Fixture, calls: &[(&str, Value)]) -> Vec<Option<ErrorCode>> {
        let mut outcomes = Vec::new();
        for (command, args) in calls {
            let result = f.call(command, args.clone()).await;
            outcomes.push(result.error.map(|error| error.code));
        }
        outcomes
    }

    // With no row about the program, both kinds of read ask, as for any unlisted application.
    let asks = Some(ErrorCode::ConsentRequired);
    let refused = Some(ErrorCode::PolicyDenied);
    assert_eq!(outcomes(&f, &whole).await, vec![asks; 4]);
    assert_eq!(outcomes(&f, &scoped).await, vec![asks; 2]);

    // A listed program is read without a question; the rest of the desktop still asks.
    let row = |look| AppAccess {
        look,
        edit: Setting::Ask,
        executable: None,
    };
    policy.apps.insert(editor.app_key(), row(Setting::Allow));
    projects.confirm(&policy).unwrap();
    assert_eq!(outcomes(&f, &scoped).await, vec![None; 2]);
    assert_eq!(outcomes(&f, &whole).await, vec![asks; 4]);

    // Keeping the project away from it also refuses the reads that would show it, even when
    // other applications may be looked at freely.
    policy.apps.insert(editor.app_key(), row(Setting::Deny));
    policy.other_apps.look = Setting::Allow;
    projects.confirm(&policy).unwrap();
    assert_eq!(outcomes(&f, &scoped).await, vec![refused; 2]);
    assert_eq!(outcomes(&f, &whole).await, vec![refused; 4]);
    let explained = f.call("ui.snapshot", json!({})).await.error.unwrap();
    assert!(
        explained.message.contains("editor"),
        "{}",
        explained.message
    );

    // A negative rule about an application does the same.
    policy.apps.clear();
    policy.never.insert(Never::App(editor.app_key()));
    projects.confirm(&policy).unwrap();
    assert_eq!(outcomes(&f, &whole).await, vec![refused; 4]);

    // Listing windows stays available: it is how a client names one of them.
    assert!(f.call("window.list", json!({})).await.ok);

    // Without anything to keep away from, the owner's choice for other applications applies.
    policy.never.clear();
    projects.confirm(&policy).unwrap();
    assert_eq!(outcomes(&f, &whole).await, vec![None; 4]);
    f.broker.shutdown().await;
}

/// Declines every question and keeps what it was about.
#[derive(Default)]
struct SubjectApprover(std::sync::Mutex<Vec<Option<semwright_core::ApprovalSubject>>>);
#[async_trait::async_trait]
impl semwright_core::Approver for SubjectApprover {
    async fn approve(
        &self,
        approval: semwright_core::Approval,
        _: CancellationToken,
    ) -> semwright_types::Result<semwright_core::ApprovalAnswer> {
        self.0.lock().unwrap().push(approval.subject);
        Ok(semwright_core::ApprovalAnswer::Declined)
    }
}

#[tokio::test]
async fn a_question_names_the_program_and_control_the_broker_found() {
    let approver = Arc::new(SubjectApprover::default());
    let f = Fixture::with_approver(
        PolicyConfig {
            profile: Profile::Desktop,
            confirm_mutations: true,
            ..Default::default()
        },
        approver.clone(),
    );
    let found = f.find("Export").await;
    let invoke = json!({"ref":found["nodes"][0]["ref"]});
    let asked = || approver.0.lock().unwrap().pop().unwrap();

    // Without a program the control is still named.
    assert!(!f.call("ui.invoke", invoke.clone()).await.ok);
    let subject = asked().unwrap();
    assert_eq!(subject.control.as_deref(), Some("Export"));
    assert_eq!((subject.program, subject.executable), (None, None));

    f.desktop.set_program(Some(semwright_types::AppIdentity {
        executable: r"C:\Program Files\Editor\Notepad.EXE".into(),
        package: None,
        pid: 4242,
        started: 7,
    }));
    assert!(!f.call("ui.invoke", invoke).await.ok);
    let subject = asked().unwrap();
    assert_eq!(subject.control.as_deref(), Some("Export"));
    assert_eq!(subject.program.as_deref(), Some("Notepad"));
    assert!(subject.executable.is_some());

    // Nothing in the arguments can stand in for what the broker did not find.
    let launch = json!({"application":"Notepad"});
    f.call("app.launch", launch).await;
    if let Some(subject) = approver.0.lock().unwrap().pop() {
        assert_eq!(subject, None);
    }
    assert_eq!(f.desktop.invocations(), 0);
    f.broker.shutdown().await;
}

/// Answers every question the same way and keeps the application offers.
struct AppApprover {
    answer: semwright_core::ApprovalAnswer,
    offers: std::sync::Mutex<Vec<Option<semwright_core::ApplicationOffer>>>,
}
impl AppApprover {
    fn new(access: semwright_core::ApprovedAccess) -> Arc<Self> {
        Arc::new(Self {
            answer: semwright_core::ApprovalAnswer::Application(access),
            offers: std::sync::Mutex::default(),
        })
    }
    /// The offers of the questions asked since the last call.
    fn asked(&self) -> Vec<Option<semwright_core::ApplicationOffer>> {
        std::mem::take(&mut self.offers.lock().unwrap())
    }
}
#[async_trait::async_trait]
impl semwright_core::Approver for AppApprover {
    async fn approve(
        &self,
        approval: semwright_core::Approval,
        _: CancellationToken,
    ) -> semwright_types::Result<semwright_core::ApprovalAnswer> {
        self.offers.lock().unwrap().push(approval.application);
        Ok(self.answer)
    }
}
fn asking() -> PolicyConfig {
    PolicyConfig {
        profile: Profile::Desktop,
        confirm_mutations: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn one_answer_covers_working_in_one_application() {
    let approver = AppApprover::new(semwright_core::ApprovedAccess::Work);
    let f = Fixture::with_approver(asking(), approver.clone());
    let field = |found: &Value| json!({"ref":found["nodes"][0]["ref"],"text":"Hello"});
    let press = |found: &Value| json!({"ref":found["nodes"][0]["ref"]});

    let name = f.find("Filename").await;
    let typed = f.call("ui.set_text", field(&name)).await;
    assert!(typed.ok, "{typed:?}");
    let asked = approver.asked();
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].as_ref().unwrap().typing_asks);

    // Another control and more typing need no further question.
    let export = f.find("Export").await;
    assert!(f.call("ui.invoke", press(&export)).await.ok);
    let name = f.find("Filename").await;
    assert!(f.call("ui.set_text", field(&name)).await.ok);
    assert!(approver.asked().is_empty());

    // The answer is for the task. It ends with it, although the client is still there.
    f.broker.end_session_task(&f.session);
    let export = f.find("Export").await;
    assert!(f.call("ui.invoke", press(&export)).await.ok);
    assert_eq!(approver.asked().len(), 1);

    // A control whose name sounds risky asks on its own, without offering the application, and
    // an application answer to that question approves nothing.
    f.desktop.rename("export", "Delete all");
    let delete = f.find("Delete all").await;
    assert!(!f.call("ui.invoke", press(&delete)).await.ok);
    assert_eq!(approver.asked(), vec![None]);

    // Another run of the program starts over.
    f.desktop.restart_app();
    f.desktop.rename("export", "Export");
    let export = f.find("Export").await;
    assert!(f.call("ui.invoke", press(&export)).await.ok);
    assert_eq!(approver.asked().len(), 1);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn an_application_answer_does_not_reach_outside_a_part_of_its_document() {
    let approver = AppApprover::new(semwright_core::ApprovedAccess::Work);
    let f = Fixture::with_approver(asking(), approver.clone());
    f.desktop.set_program(Some(semwright_types::AppIdentity {
        executable: "/opt/blender-4.5/blender".into(),
        package: None,
        pid: 4242,
        started: 7,
    }));
    let press = async || json!({"ref":f.find("Export").await["nodes"][0]["ref"]});
    for questions in [1, 0] {
        let pressed = f.call("ui.invoke", press().await).await;
        assert!(pressed.ok, "{pressed:?}");
        assert_eq!(approver.asked().len(), questions);
    }

    // Nobody can tell what a control changes in the document, so it asks each time from here on,
    // and the question offers nothing that lasts.
    let part = json!({"app":"blender","inside":["Attic"]});
    let taken = f.call("permissions.part.use", part).await;
    assert!(taken.ok, "{taken:?}");
    for _ in 0..2 {
        assert!(!f.call("ui.invoke", press().await).await.ok);
        assert_eq!(approver.asked(), vec![None]);
    }
    assert_eq!(f.desktop.invocations(), 2);

    // The same when nothing can name the program, but not in a program that is known to be
    // another one.
    f.desktop.set_program(None);
    assert!(!f.call("ui.invoke", press().await).await.ok);
    assert_eq!(approver.asked(), vec![None]);
    f.desktop.set_program(Some(semwright_types::AppIdentity {
        executable: "/usr/bin/gedit".into(),
        package: None,
        pid: 4242,
        started: 7,
    }));
    assert!(f.call("ui.invoke", press().await).await.ok);
    assert!(approver.asked().is_empty());
    f.broker.shutdown().await;
}

#[tokio::test]
async fn only_look_refuses_changes_without_asking_again() {
    let approver = AppApprover::new(semwright_core::ApprovedAccess::Look);
    let f = Fixture::with_approver(asking(), approver.clone());
    let export = f.find("Export").await;
    let press = json!({"ref":export["nodes"][0]["ref"]});
    for questions in [1, 0] {
        let refused = f.call("ui.invoke", press.clone()).await;
        assert_eq!(refused.error.unwrap().code, ErrorCode::PolicyDenied);
        assert_eq!(approver.asked().len(), questions);
    }
    assert_eq!(f.desktop.invocations(), 0);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn shared_programs_and_programs_that_run_input_keep_asking() {
    let approver = AppApprover::new(semwright_core::ApprovedAccess::Work);
    let f = Fixture::with_approver(asking(), approver.clone());
    let button = async || json!({"ref":f.find("Export").await["nodes"][0]["ref"]});
    f.desktop.set_app_kind(true, false);
    assert!(!f.call("ui.invoke", button().await).await.ok);
    assert_eq!(approver.asked(), vec![None]);

    // Expanding an item is covered; opening it, like typing, can run something.
    f.desktop.set_app_kind(false, true);
    let expanded = f.call("ui.expand", button().await).await;
    assert!(expanded.ok, "{expanded:?}");
    assert!(approver.asked()[0].as_ref().unwrap().typing_asks);
    assert!(f.call("ui.expand", button().await).await.ok);
    assert!(approver.asked().is_empty());
    assert!(!f.call("ui.invoke", button().await).await.ok);
    assert_eq!(approver.asked(), vec![None]);
    let name = f.find("Filename").await;
    let typing = json!({"ref":name["nodes"][0]["ref"],"text":"rm -rf"});
    assert!(!f.call("ui.set_text", typing).await.ok);
    assert_eq!(approver.asked(), vec![None]);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn an_application_answer_works_inside_a_project_and_a_deny_row_wins() {
    use semwright_policy::{AppAccess, ProjectPolicy, Setting};
    let approver = AppApprover::new(semwright_core::ApprovedAccess::Work);
    let f = Fixture::with_approver(asking(), approver.clone());
    let root = f._dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    f.broker
        .configure_project_policies(&f._dir.path().join("permissions"))
        .unwrap();
    let projects = f.broker.projects().unwrap();
    let editor = semwright_types::AppIdentity {
        executable: "/opt/fixture/editor".into(),
        package: None,
        pid: 4242,
        started: 7,
    };
    f.desktop.set_program(Some(editor.clone()));
    // References taken before the project applies; the fixture's nodes have no process id.
    let name = f.find("Filename").await;
    let mut policy = ProjectPolicy::start_working(
        "demo",
        "Demo",
        std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
        Vec::<String>::new(),
    )
    .unwrap();
    projects.confirm(&policy).unwrap();
    projects.bind(&f.session, "demo", None).unwrap();

    // The first look at an unlisted application asks; the answer covers the work after it.
    let find =
        |name: &str| json!({"selector":{"app":"pid:4242","name":{"value":name,"op":"exact"}}});
    let found = f.call("ui.find", find("Export")).await;
    assert!(found.ok, "{found:?}");
    assert_eq!(approver.asked().len(), 1);
    let typing = json!({"ref":name["nodes"][0]["ref"],"text":"Hello"});

    // Reading the whole desktop is not work in this application.
    assert!(!f.call("ui.snapshot", json!({})).await.ok);
    assert_eq!(approver.asked(), vec![None]);

    // The owner's row wins over the answer given before it.
    policy.apps.insert(
        editor.app_key(),
        AppAccess {
            look: Setting::Deny,
            edit: Setting::Deny,
            executable: None,
        },
    );
    projects.confirm(&policy).unwrap();
    for (command, args) in [("ui.find", find("Export")), ("ui.set_text", typing.clone())] {
        let refused = f.call(command, args).await;
        assert_eq!(refused.error.unwrap().code, ErrorCode::PolicyDenied);
    }
    assert!(approver.asked().is_empty());

    // Without the row, the answer still covers typing: nothing was asked for it.
    policy.apps.clear();
    projects.confirm(&policy).unwrap();
    let typed = f.call("ui.set_text", typing).await;
    assert!(typed.ok, "{typed:?}");
    assert!(approver.asked().is_empty());
    f.broker.shutdown().await;
}
