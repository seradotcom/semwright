//! `governed.propose` through the broker with the real file backend instead of an in-memory one.
//! A plan used to copy the document into a new folder of its own, which `artifact.handoff`
//! refuses because it creates no folder, so every proposal failed with `NotFound`. The code tool
//! and the Blender driver are stand-ins; the broker and the file backend are real.
use async_trait::async_trait;
use semwright_backend_api::{Context, ProvidedCapability, Provider, ProviderInterfaces, feature};
use semwright_backends::artifact::ArtifactHandoff;
use semwright_core::{Approval, ApprovalAnswer, Approver, Broker, audit::Audit};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::*;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const RUN: &str = "external.studio.run_code";
const PLAN: &str = "driver.blender.effect.plan";

struct Agrees;
#[async_trait]
impl Approver for Agrees {
    async fn approve(&self, _: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        Ok(ApprovalAnswer::Once)
    }
}

struct Fixed(ProviderIdentity, CommandDescriptor, Value);
impl Fixed {
    fn new(kind: SourceKind, id: &str, command: &str, answer: Value) -> Arc<Self> {
        let identity = ProviderIdentity::external(kind, id, "1").unwrap();
        let descriptor = CommandDescriptor {
            name: command.into(),
            version: "1".into(),
            description: "Stand-in".into(),
            input_schema: json!({"type":"object"}),
            output_schema: json!({"type":"object"}),
            requires: vec![identity.id.clone()],
            risk: Risk::Mutating,
            idempotency: Idempotency::NonIdempotent,
            timeout_ms: 1000,
            dry_run: false,
            interactive_consent: false,
            backends: vec![identity.id.clone()],
        };
        Arc::new(Self(identity, descriptor, answer))
    }
}
#[async_trait]
impl Provider for Fixed {
    fn identity(&self) -> &ProviderIdentity {
        &self.0
    }
    fn supports(&self, name: &str) -> bool {
        self.1.name == name
    }
    async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        Ok(vec![self.1.clone().into()])
    }
    async fn probe(&self) -> Vec<Feature> {
        vec![feature(&self.0.id, &self.1.name, true, "stand-in", "")]
    }
    fn interfaces(&self) -> ProviderInterfaces {
        ProviderInterfaces::default()
    }
    async fn execute(&self, _: &Context, _: &CommandDescriptor, _: &Value) -> Result<Value> {
        Ok(self.2.clone())
    }
}

/// Proposes once through a profile whose two folders the owner made, and nothing else.
async fn propose(document: &str, profile: Value, adapter: bool) {
    let dir = tempfile::tempdir().unwrap();
    // Roots are pinned by their real path: the temporary folder may sit behind a link.
    let base = std::fs::canonicalize(dir.path()).unwrap();
    #[cfg(windows)]
    let base = std::path::PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
    let work = base.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join(document), "contents").unwrap();
    for folder in ["semwright-shadow", "semwright-frozen"] {
        std::fs::create_dir(work.join(folder)).unwrap();
    }
    let filesystem = vec![FilesystemGrant {
        name: "work".into(),
        path: work.clone(),
        read: true,
        write: true,
    }];
    let tool = Fixed::new(SourceKind::ExternalMcp, "studio", RUN, json!({}));
    let plan = json!({
        "typed":[],"opaque":[],"base_state":"b","replay_state":"r","fully_typed":true,"rounds":0
    });
    let driver = Fixed::new(SourceKind::Driver, "blender", PLAN, plan);
    let broker = Broker::new(
        Policy::new(PolicyConfig {
            allow: [
                tool.0.id.clone(),
                driver.0.id.clone(),
                "governed".into(),
                "filesystem.read:work".into(),
                "filesystem.write:work".into(),
            ]
            .into(),
            filesystem: filesystem.clone(),
            ..Default::default()
        })
        .unwrap(),
        vec![Arc::new(ArtifactHandoff::new(&filesystem).unwrap())],
        Audit::open(&dir.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(Agrees),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker.mount_provider(tool).await.unwrap();
    if adapter {
        broker.mount_provider(driver).await.unwrap();
    }
    broker
        .configure_governed(vec![serde_json::from_value(profile).unwrap()])
        .unwrap();
    let proposed = broker
        .clone()
        .execute(
            "session".into(),
            unique_id(),
            ExecuteRequest {
                command: "governed.propose".into(),
                args: json!({"profile":"studio","document":document,"code":"pass"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(proposed.ok, "{document}: {:?}", proposed.error);
    // Every plan file sits in one of the two folders, and the plan made no folder of its own.
    for folder in ["semwright-shadow", "semwright-frozen"] {
        let entries: Vec<_> = std::fs::read_dir(work.join(folder))
            .unwrap()
            .map(|entry| entry.unwrap())
            .collect();
        assert!(!entries.is_empty(), "{folder} holds the plan's copies");
        for entry in entries {
            assert!(entry.file_type().unwrap().is_file(), "{folder}");
        }
    }
}

#[tokio::test]
async fn a_plan_can_be_proposed_on_real_files_with_an_adapter() {
    propose(
        "house.blend",
        json!({
            "name":"studio","tool":RUN,"code_argument":"code","path_argument":"path","root":"work",
            "upstream_shadow_directory":"/shadow","document_suffix":".blend","adapter":"driver.blender"
        }),
        true,
    )
    .await;
}

#[tokio::test]
async fn a_plan_can_be_proposed_on_real_files_without_an_adapter() {
    propose(
        "notes.txt",
        json!({
            "name":"studio","tool":RUN,"code_argument":"code","path_argument":"path","root":"work",
            "upstream_shadow_directory":"/shadow","document_suffix":".txt"
        }),
        false,
    )
    .await;
}

/// A shadow or frozen folder nobody made is named before anything is copied.
#[tokio::test]
async fn a_missing_governed_folder_is_named() {
    let dir = tempfile::tempdir().unwrap();
    // Roots are pinned by their real path: the temporary folder may sit behind a link.
    let base = std::fs::canonicalize(dir.path()).unwrap();
    #[cfg(windows)]
    let base = std::path::PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
    let work = base.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("notes.txt"), "contents").unwrap();
    std::fs::create_dir(work.join("semwright-shadow")).unwrap();
    let filesystem = vec![FilesystemGrant {
        name: "work".into(),
        path: work.clone(),
        read: true,
        write: true,
    }];
    let tool = Fixed::new(SourceKind::ExternalMcp, "studio", RUN, json!({}));
    let broker = Broker::new(
        Policy::new(PolicyConfig {
            allow: [
                tool.0.id.clone(),
                "governed".into(),
                "filesystem.read:work".into(),
                "filesystem.write:work".into(),
            ]
            .into(),
            filesystem: filesystem.clone(),
            ..Default::default()
        })
        .unwrap(),
        vec![Arc::new(ArtifactHandoff::new(&filesystem).unwrap())],
        Audit::open(&dir.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(Agrees),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker.mount_provider(tool).await.unwrap();
    broker
        .configure_governed(vec![
            serde_json::from_value(json!({
                "name":"studio","tool":RUN,"code_argument":"code","path_argument":"path",
                "root":"work","upstream_shadow_directory":"/shadow","document_suffix":".txt"
            }))
            .unwrap(),
        ])
        .unwrap();
    let proposed = broker
        .clone()
        .execute(
            "session".into(),
            unique_id(),
            ExecuteRequest {
                command: "governed.propose".into(),
                args: json!({"profile":"studio","document":"notes.txt","code":"pass"}),
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        )
        .await;
    let error = proposed.error.unwrap();
    assert_eq!(error.code, ErrorCode::NotFound);
    assert!(
        error.message.contains("semwright-frozen"),
        "{}",
        error.message
    );
    assert_eq!(
        std::fs::read_dir(work.join("semwright-shadow"))
            .unwrap()
            .count(),
        0
    );
}

/// Agrees with everything and keeps the questions.
struct Remembers(std::sync::Mutex<Vec<(String, String)>>);
#[async_trait]
impl Approver for Remembers {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        self.0
            .lock()
            .unwrap()
            .push((approval.command, approval.summary));
        Ok(ApprovalAnswer::Once)
    }
}

/// The owner reads what the changes do to datablocks they do not name, as the broker knows it from
/// the plan. The same request made directly says that nobody worked it out.
#[tokio::test]
async fn the_question_names_the_consequences_of_the_plan() {
    const APPLY: &str = "driver.blender.effect.apply";
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    #[cfg(windows)]
    let base = std::path::PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
    let work = base.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("house.blend"), "contents").unwrap();
    for folder in ["semwright-shadow", "semwright-frozen"] {
        std::fs::create_dir(work.join(folder)).unwrap();
    }
    let filesystem = vec![FilesystemGrant {
        name: "work".into(),
        path: work.clone(),
        read: true,
        write: true,
    }];
    let tool = Fixed::new(SourceKind::ExternalMcp, "studio", RUN, json!({}));
    let table = json!({"root": "objects", "name": "Table"});
    let typed =
        json!([{"op":"set_property","id":table,"property":"location","value":[1.0,0.0,0.0]}]);
    let plan = json!({
        "typed":typed,"opaque":[],"base_state":"b","replay_state":"r","fully_typed":true,"rounds":1,
        "consequences":{"items":[
            {"id":{"root":"objects","name":"Lamp"},"effects":["moved"],"because":[table]}
        ],"more":0,"not_checked":[]}
    });
    struct Blender(Arc<Fixed>, Arc<Fixed>);
    #[async_trait]
    impl Provider for Blender {
        fn identity(&self) -> &ProviderIdentity {
            &self.0.0
        }
        fn supports(&self, name: &str) -> bool {
            self.0.supports(name) || self.1.supports(name)
        }
        async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
            Ok(vec![self.0.1.clone().into(), self.1.1.clone().into()])
        }
        async fn probe(&self) -> Vec<Feature> {
            let mut features = self.0.probe().await;
            features.extend(self.1.probe().await);
            features
        }
        fn interfaces(&self) -> ProviderInterfaces {
            ProviderInterfaces::default()
        }
        async fn execute(&self, c: &Context, d: &CommandDescriptor, a: &Value) -> Result<Value> {
            let part = if d.name == PLAN { &self.0 } else { &self.1 };
            part.execute(c, d, a).await
        }
    }
    let driver = Arc::new(Blender(
        Fixed::new(SourceKind::Driver, "blender", PLAN, plan),
        Fixed::new(
            SourceKind::Driver,
            "blender",
            APPLY,
            json!({"applied":1,"verified":true,"persisted":true}),
        ),
    ));
    let owner = Arc::new(Remembers(Default::default()));
    let broker = Broker::new(
        Policy::new(PolicyConfig {
            allow: [
                tool.0.id.clone(),
                driver.identity().id.clone(),
                "governed".into(),
                "filesystem.read:work".into(),
                "filesystem.write:work".into(),
            ]
            .into(),
            confirm_mutations: true,
            filesystem: filesystem.clone(),
            ..Default::default()
        })
        .unwrap(),
        vec![Arc::new(ArtifactHandoff::new(&filesystem).unwrap())],
        Audit::open(&dir.path().join("audit"), 65536, 2).unwrap(),
        owner.clone(),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker.mount_provider(tool).await.unwrap();
    broker.mount_provider(driver).await.unwrap();
    broker
        .configure_governed(vec![
            serde_json::from_value(json!({
                "name":"studio","tool":RUN,"code_argument":"code","path_argument":"path",
                "root":"work","upstream_shadow_directory":"/shadow","document_suffix":".blend",
                "adapter":"driver.blender"
            }))
            .unwrap(),
        ])
        .unwrap();
    let call = async |command: &str, args: Value| {
        let response = broker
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
            .await;
        assert!(response.ok, "{command}: {:?}", response.error);
        serde_json::to_value(response).unwrap()["data"].clone()
    };
    let proposed = call(
        "governed.propose",
        json!({"profile":"studio","document":"house.blend","code":"pass"}),
    )
    .await;
    let chosen = call(
        "governed.select",
        json!({"plan_id":proposed["plan_id"],"plan_digest":proposed["plan_digest"],"keep":[0]}),
    )
    .await;
    call(
        "governed.apply",
        json!({"plan_id":chosen["plan_id"],"plan_digest":chosen["plan_digest"]}),
    )
    .await;
    call(
        APPLY,
        json!({"path":"house.blend","typed":typed,"expected_base":"b","expected_state":"r"}),
    )
    .await;
    let asked: Vec<String> = owner
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(command, _)| command == APPLY)
        .map(|(_, summary)| summary.clone())
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked[0].contains(r#""also objects/Lamp":"moves, because of objects/Table""#),
        "{}",
        asked[0]
    );
    assert!(
        asked[1].contains(r#""consequences":"not worked out""#),
        "{}",
        asked[1]
    );
}
