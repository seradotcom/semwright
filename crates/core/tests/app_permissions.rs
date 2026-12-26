//! A session permission for one app's controls: pinned to one run of the app, covering the
//! typed accessibility actions, and asked again for controls whose names sound risky.
use async_trait::async_trait;
use semwright_backends::fake::FakeDesktop;
use semwright_core::{
    Approval, ApprovalAnswer, ApprovedAccess, Approver, Broker, DesktopHold, GrantScope,
    audit::Audit,
};
use semwright_policy::{Policy, PolicyConfig, Profile, SessionGrantConfig};
use semwright_types::{Envelope, Error, ErrorCode, ExecuteRequest, Result, unique_id};
use serde_json::{Value, json};
use std::{
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Operator {
    asked: Mutex<Vec<Approval>>,
    /// Paused by the person while the question is open.
    pauses: Mutex<Option<Arc<Pause>>>,
    /// Keeps the next question open until notified, then declines it.
    blocks: Mutex<Option<Arc<Notify>>>,
    /// Answers for the whole application instead of one command.
    whole_app: AtomicBool,
}
#[async_trait]
impl Approver for Operator {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        let offered = approval.grant_offer.is_some();
        let app = approval.application.is_some() && self.whole_app.load(Ordering::SeqCst);
        self.asked.lock().unwrap().push(approval);
        if let Some(pause) = self.pauses.lock().unwrap().take() {
            pause.set(true);
        }
        let block = self.blocks.lock().unwrap().take();
        if let Some(block) = block {
            block.notified().await;
            return Ok(ApprovalAnswer::Declined);
        }
        Ok(if app {
            ApprovalAnswer::Application(ApprovedAccess::Work)
        } else if offered {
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
        Self::with_grants(SessionGrantConfig::default())
    }
    fn with_grants(session_grants: SessionGrantConfig) -> Self {
        Self::with_policy(session_grants, true)
    }
    fn with_policy(session_grants: SessionGrantConfig, confirm_mutations: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let desktop = Arc::new(FakeDesktop::new());
        let operator = Arc::new(Operator::default());
        let broker = Broker::new(
            Policy::new(PolicyConfig {
                profile: Profile::Desktop,
                allow: ["input.pointer", "clipboard.read"].map(String::from).into(),
                confirm_mutations,
                session_grants,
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

/// The person's pause, as a host would report it.
#[derive(Default)]
struct Pause {
    paused: AtomicBool,
    changed: Notify,
    waits: AtomicUsize,
}
impl Pause {
    fn set(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
        self.changed.notify_waiters();
    }
    async fn waited(&self, times: usize) {
        while self.waits.load(Ordering::SeqCst) < times {
            tokio::task::yield_now().await;
        }
    }
}
#[async_trait]
impl DesktopHold for Pause {
    fn clear(&self) -> bool {
        !self.paused.load(Ordering::SeqCst)
    }
    async fn wait_until_clear(&self, cancellation: &CancellationToken) -> Result<()> {
        loop {
            let changed = self.changed.notified();
            if self.clear() {
                return Ok(());
            }
            self.waits.fetch_add(1, Ordering::SeqCst);
            tokio::select! {
                _ = cancellation.cancelled() => {
                    return Err(Error::new(ErrorCode::Cancelled, "Cancelled while paused"));
                }
                _ = changed => {}
            }
        }
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("finished in time")
}

/// The reference of the control called `name`.
async fn control(f: &Fixture, name: &str) -> Value {
    let found = f
        .call(
            "ui.find",
            json!({"selector":{"name":{"op":"exact","value":name}}}),
        )
        .await;
    found.data.unwrap()["nodes"][0]["ref"].clone()
}

/// One `ui.invoke` held by the pause. `f` must already hold a permission for the app or have
/// an operator who answers.
async fn held_invoke(
    f: &Arc<Fixture>,
    pause: &Arc<Pause>,
    export: &Value,
) -> (tokio::task::JoinHandle<Envelope>, CancellationToken) {
    let waits = pause.waits.load(Ordering::SeqCst);
    let token = CancellationToken::new();
    let held = tokio::spawn(f.broker.clone().execute(
        f.session.clone(),
        unique_id(),
        ExecuteRequest {
            command: "ui.invoke".into(),
            args: json!({"ref":export,"action":"click"}),
            dry_run: false,
            backend: None,
        },
        token.clone(),
    ));
    within(pause.waited(waits + 1)).await;
    (held, token)
}

/// A fixture whose app controls the person already approved, and a pause.
async fn approved(grants: SessionGrantConfig) -> (Arc<Fixture>, Arc<Pause>) {
    let f = Arc::new(Fixture::with_grants(grants));
    let pause = Arc::new(Pause::default());
    f.broker.configure_desktop_hold(pause.clone()).unwrap();
    assert!(f.act("ui.invoke", "Export").await.ok);
    assert_eq!(f.asked(), 1);
    (f, pause)
}

#[tokio::test]
async fn a_pause_holds_requests_and_recipe_steps_but_not_reads() {
    let (f, pause) = approved(SessionGrantConfig::default()).await;
    for recipe in [false, true] {
        let export = control(&f, "Export").await;
        let press = json!({"ref":export,"action":"click"});
        let (command, args) = if recipe {
            (
                "recipe.run",
                json!({"recipe":{"version":1,"name":"press","steps":[
                    {"id":"press","command":"ui.invoke","timeout_ms":5000,"args":press}
                ]}}),
            )
        } else {
            ("ui.invoke", press)
        };
        let done_before = f.desktop.invocations();
        let waits = pause.waits.load(Ordering::SeqCst);
        pause.set(true);
        let held = {
            let f = f.clone();
            tokio::spawn(async move { f.call(command, args).await })
        };
        within(pause.waited(waits + 1)).await;
        assert!(within(f.call("ui.snapshot", json!({}))).await.ok);
        assert!(!held.is_finished());
        assert_eq!(f.desktop.invocations(), done_before);
        pause.set(false);
        let done = within(held).await.unwrap();
        assert!(done.ok, "{command}: {done:?}");
        assert_eq!(f.desktop.invocations(), done_before + 1);
    }
}

#[tokio::test]
async fn an_approved_action_waits_for_a_pause_that_came_with_the_question() {
    for stopped in [false, true] {
        let f = Arc::new(Fixture::new());
        let pause = Arc::new(Pause::default());
        f.broker.configure_desktop_hold(pause.clone()).unwrap();
        *f.operator.pauses.lock().unwrap() = Some(pause.clone());
        let export = control(&f, "Export").await;
        let (held, _token) = held_invoke(&f, &pause, &export).await;
        assert_eq!(f.asked(), 1);
        // The action no longer holds up anything else.
        assert!(within(f.call("ui.snapshot", json!({}))).await.ok);
        assert_eq!(f.desktop.invocations(), 0);
        if stopped {
            // What the person's stop does to every session.
            f.broker.stop_session(&f.session);
            let ended = within(held).await.unwrap();
            assert_eq!(ended.error.unwrap().code, ErrorCode::Cancelled);
            pause.set(false);
            assert_eq!(f.desktop.invocations(), 0);
        } else {
            pause.set(false);
            let done = within(held).await.unwrap();
            assert!(done.ok, "{done:?}");
            assert_eq!(f.desktop.invocations(), 1);
        }
    }
}

/// Hold an action after it was let through, by pausing while it waits behind a question.
async fn held_after_it_was_let_through(
    f: &Arc<Fixture>,
    pause: &Arc<Pause>,
) -> tokio::task::JoinHandle<Envelope> {
    // A control with a risky name asks whatever was approved before.
    f.desktop.rename("filename", "Delete file");
    let delete = control(f, "Delete file").await;
    let export = control(f, "Export").await;
    // Answering a question keeps the gate, so the next action passes its first check and queues.
    let release = Arc::new(Notify::new());
    *f.operator.blocks.lock().unwrap() = Some(release.clone());
    let asked = f.asked();
    let question = {
        let f = f.clone();
        tokio::spawn(async move {
            f.call("ui.invoke", json!({"ref":delete,"action":"click"}))
                .await
        })
    };
    within(async {
        while f.asked() == asked {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let waits = pause.waits.load(Ordering::SeqCst);
    let held = {
        let f = f.clone();
        tokio::spawn(async move {
            f.call("ui.invoke", json!({"ref":export,"action":"click"}))
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    pause.set(true);
    release.notify_one();
    within(question).await.unwrap();
    within(pause.waited(waits + 1)).await;
    held
}

#[tokio::test]
async fn an_action_that_queued_before_the_pause_waits_too() {
    let (f, pause) = approved(SessionGrantConfig::default()).await;
    let done_before = f.desktop.invocations();
    let held = held_after_it_was_let_through(&f, &pause).await;
    assert!(within(f.call("ui.snapshot", json!({}))).await.ok);
    assert_eq!(f.desktop.invocations(), done_before);
    pause.set(false);
    let done = within(held).await.unwrap();
    assert!(done.ok, "{done:?}");
    assert_eq!(done.execution.policy_decision, "allow_under_grant");
    assert_eq!(f.desktop.invocations(), done_before + 1);
}

#[tokio::test]
async fn an_answer_for_the_whole_app_still_counts_after_the_wait() {
    for ended in [false, true] {
        let f = Arc::new(Fixture::new());
        let pause = Arc::new(Pause::default());
        f.broker.configure_desktop_hold(pause.clone()).unwrap();
        f.operator.whole_app.store(true, Ordering::SeqCst);
        assert!(f.act("ui.invoke", "Export").await.ok);
        let done_before = f.desktop.invocations();
        let held = held_after_it_was_let_through(&f, &pause).await;
        // The first answer and the question that kept the action waiting.
        assert_eq!(f.asked(), 2);
        if ended {
            // Another run of the program is not the one the answer was about.
            f.desktop.restart_app();
        }
        pause.set(false);
        let done = within(held).await.unwrap();
        assert_eq!(done.ok, !ended, "{done:?}");
        assert_eq!(f.desktop.invocations(), done_before + u64::from(!ended));
    }
}

#[tokio::test]
async fn a_permission_that_ended_during_the_wait_no_longer_counts() {
    let (f, pause) = approved(SessionGrantConfig {
        ttl_seconds: 2,
        ..Default::default()
    })
    .await;
    let done_before = f.desktop.invocations();
    let held = held_after_it_was_let_through(&f, &pause).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    pause.set(false);
    let ended = within(held).await.unwrap();
    assert_eq!(ended.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(ended.execution.policy_decision, "deny");
    assert_eq!(f.desktop.invocations(), done_before);
}

#[tokio::test]
async fn a_control_that_changed_during_the_wait_is_not_pressed() {
    let (f, pause) = approved(SessionGrantConfig::default()).await;
    let done_before = f.desktop.invocations();
    let held = held_after_it_was_let_through(&f, &pause).await;
    f.desktop.rename("export", "Delete all");
    pause.set(false);
    let ended = within(held).await.unwrap();
    assert_eq!(ended.error.unwrap().code, ErrorCode::StaleReference);
    assert_eq!(f.desktop.invocations(), done_before);
}

#[tokio::test]
async fn a_project_that_closed_during_the_wait_stops_the_action() {
    use semwright_policy::{AppAccess, ProjectPolicy, Setting};
    let (f, pause) = approved(SessionGrantConfig::default()).await;
    let root = f._dir.path().join("project");
    std::fs::create_dir(&root).unwrap();
    f.broker
        .configure_project_policies(&f._dir.path().join("permissions"))
        .unwrap();
    let projects = f.broker.projects().unwrap();
    let mut policy = ProjectPolicy::start_working(
        "demo",
        "Demo",
        std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
        Vec::<String>::new(),
    )
    .unwrap();
    projects.confirm(&policy).unwrap();
    projects.bind(&f.session, "demo", None).unwrap();
    let done_before = f.desktop.invocations();
    let held = held_after_it_was_let_through(&f, &pause).await;
    policy.other_apps = AppAccess {
        look: Setting::Ask,
        edit: Setting::Deny,
        executable: None,
    };
    projects.confirm(&policy).unwrap();
    pause.set(false);
    let ended = within(held).await.unwrap();
    assert_eq!(ended.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(f.desktop.invocations(), done_before);
}

#[tokio::test]
async fn a_click_at_the_pointer_never_follows_the_persons_mouse() {
    let code = |result: Envelope| result.error.unwrap().code;
    for confirm in [false, true] {
        let f = Arc::new(Fixture::with_policy(SessionGrantConfig::default(), confirm));
        let pause = Arc::new(Pause::default());
        let windows = f.call("window.list", json!({})).await.data.unwrap();
        let click = json!({"ref":windows["windows"][0]["ref"],"button":"left"});
        // The click got through: this fixture's desktop has no input consent.
        let reached = ErrorCode::ConsentRequired;
        assert_eq!(code(f.call("pointer.click", click.clone()).await), reached);
        let asked = f.asked();
        assert_eq!(asked, usize::from(confirm));
        f.broker.configure_desktop_hold(pause.clone()).unwrap();
        if confirm {
            // On the card the answer itself would move the pointer, so nobody is asked.
            assert_eq!(
                code(f.call("pointer.click", click).await),
                ErrorCode::StaleReference
            );
            assert_eq!(f.asked(), asked);
            continue;
        }
        assert_eq!(code(f.call("pointer.click", click.clone()).await), reached);
        for queued in [false, true] {
            let waits = pause.waits.load(Ordering::SeqCst);
            // An open question keeps the gate, so the click passes its first check and queues.
            let question = if queued {
                let release = Arc::new(Notify::new());
                *f.operator.blocks.lock().unwrap() = Some(release.clone());
                let question = {
                    let f = f.clone();
                    tokio::spawn(async move { f.call("clipboard.read", json!({})).await })
                };
                within(async {
                    while f.asked() == asked {
                        tokio::task::yield_now().await;
                    }
                })
                .await;
                Some((release, question))
            } else {
                pause.set(true);
                None
            };
            let held = {
                let (f, click) = (f.clone(), click.clone());
                tokio::spawn(async move { f.call("pointer.click", click).await })
            };
            if let Some((release, question)) = question {
                tokio::time::sleep(Duration::from_millis(50)).await;
                pause.set(true);
                release.notify_one();
                within(question).await.unwrap();
            }
            within(pause.waited(waits + 1)).await;
            pause.set(false);
            assert_eq!(
                code(within(held).await.unwrap()),
                ErrorCode::StaleReference,
                "queued: {queued}"
            );
        }
    }
}
