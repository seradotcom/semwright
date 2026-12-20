//! A session permission for one app's controls: pinned to one run of the app, covering the
//! typed accessibility actions, and asked again for controls whose names sound risky.
use async_trait::async_trait;
use semwright_backends::fake::FakeDesktop;
use semwright_core::{Approval, ApprovalAnswer, Approver, Broker, GrantScope, audit::Audit};
use semwright_policy::{Policy, PolicyConfig, Profile};
use semwright_types::{Envelope, ExecuteRequest, Result, unique_id};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Operator {
    asked: Mutex<Vec<Approval>>,
}
#[async_trait]
impl Approver for Operator {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        let offered = approval.grant_offer.is_some();
        self.asked.lock().unwrap().push(approval);
        Ok(if offered {
            ApprovalAnswer::Session(GrantScope::Command)
        } else {
            ApprovalAnswer::Once
        })
    }
}

struct Fixture {
    broker: Arc<Broker>,
    desktop: Arc<FakeDesktop>,
    operator: Arc<Operator>,
    session: String,
    _dir: tempfile::TempDir,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let desktop = Arc::new(FakeDesktop::new());
        let operator = Arc::new(Operator::default());
        let broker = Broker::new(
            Policy::new(PolicyConfig {
                profile: Profile::Desktop,
                confirm_mutations: true,
                ..Default::default()
            })
            .unwrap(),
            vec![desktop.clone()],
            audit,
            operator.clone(),
            None,
            json!({"fixture":true}),
            true,
        )
        .unwrap();
        Self {
            broker,
            desktop,
            operator,
            session: unique_id(),
            _dir: dir,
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
    async fn act(&self, command: &str, name: &str) -> Envelope {
        let found = self
            .call(
                "ui.find",
                json!({"selector":{"name":{"op":"exact","value":name}}}),
            )
            .await;
        assert!(found.ok, "{found:?}");
        let reference = found.data.unwrap()["nodes"][0]["ref"].clone();
        let args = if command == "ui.toggle" {
            json!({"ref":reference})
        } else {
            json!({"ref":reference,"action":"click"})
        };
        self.call(command, args).await
    }
    fn asked(&self) -> usize {
        self.operator.asked.lock().unwrap().len()
    }
}

#[tokio::test]
async fn one_approval_covers_the_apps_controls_until_it_restarts() {
    let f = Fixture::new();
    let first = f.act("ui.invoke", "Export").await;
    assert!(first.ok, "{first:?}");
    assert_eq!(f.asked(), 1);
    let offer = f.operator.asked.lock().unwrap()[0]
        .grant_offer
        .clone()
        .expect("an app permission is offered");
    assert!(offer.app_actions && !offer.window_capture);

    for (command, name) in [("ui.invoke", "Export"), ("ui.toggle", "Enabled")] {
        let result = f.act(command, name).await;
        assert!(result.ok, "{command}: {result:?}");
        assert_eq!(result.execution.policy_decision, "allow_under_grant");
    }
    assert_eq!(f.asked(), 1);

    // A new run of the app is not the app the person approved.
    f.desktop.restart_app();
    let after_restart = f.act("ui.invoke", "Export").await;
    assert!(after_restart.ok, "{after_restart:?}");
    assert_eq!(f.asked(), 2);
}

#[tokio::test]
async fn a_control_named_like_a_risky_action_still_asks() {
    let f = Fixture::new();
    assert!(f.act("ui.invoke", "Export").await.ok);
    assert_eq!(f.asked(), 1);
    f.desktop.rename("export", "Delete all");
    let risky = f.act("ui.invoke", "Delete all").await;
    assert!(risky.ok, "{risky:?}");
    assert_eq!(f.asked(), 2);
    let reason = f.operator.asked.lock().unwrap()[1].escalation;
    assert_eq!(reason, Some("the control may delete or discard something"));
    // The permission itself is kept for the app's other controls.
    let other = f.act("ui.toggle", "Enabled").await;
    assert_eq!(other.execution.policy_decision, "allow_under_grant");
    assert_eq!(f.asked(), 2);
}

#[tokio::test]
async fn typing_text_is_never_covered_by_an_app_permission() {
    let f = Fixture::new();
    assert!(f.act("ui.invoke", "Export").await.ok);
    for expected in [2, 3] {
        let found = f
            .call(
                "ui.find",
                json!({"selector":{"name":{"op":"exact","value":"Filename"}}}),
            )
            .await;
        let reference = found.data.unwrap()["nodes"][0]["ref"].clone();
        let typed = f
            .call("ui.set_text", json!({"ref":reference,"text":"x"}))
            .await;
        assert!(typed.ok, "{typed:?}");
        assert_eq!(typed.execution.policy_decision, "allow_after_confirmation");
        assert_eq!(f.asked(), expected);
    }
}

#[tokio::test]
async fn web_content_never_gets_an_app_permission() {
    let f = Fixture::new();
    f.desktop
        .add_node("page-button", "document", "Continue", &["click"]);
    for expected in [1, 2] {
        let result = f.act("ui.invoke", "Continue").await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.execution.policy_decision, "allow_after_confirmation");
        assert_eq!(f.asked(), expected);
        assert!(
            f.operator.asked.lock().unwrap()[expected - 1]
                .grant_offer
                .is_none(),
            "no session offer for web content"
        );
    }
}

#[tokio::test]
async fn a_control_without_a_name_still_asks() {
    let f = Fixture::new();
    assert!(f.act("ui.invoke", "Export").await.ok);
    f.desktop.add_node("icon", "button", "", &["click"]);
    let found = f
        .call("ui.find", json!({"selector":{"role":"button"}}))
        .await;
    let nodes = found.data.unwrap()["nodes"].as_array().unwrap().clone();
    let reference = nodes
        .iter()
        .find(|node| node["name"] == "")
        .expect("the unnamed button is found")["ref"]
        .clone();
    let result = f
        .call("ui.invoke", json!({"ref":reference,"action":"click"}))
        .await;
    assert!(result.ok, "{result:?}");
    assert_eq!(f.asked(), 2);
    assert_eq!(
        f.operator.asked.lock().unwrap()[1].escalation,
        Some("the control has no name, so what it does is unknown")
    );
}
