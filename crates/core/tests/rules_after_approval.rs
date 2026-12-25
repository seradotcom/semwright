//! The owner's rules can change while an approval question is open. The rules in force when an
//! operation is about to run decide, not the ones the question was asked under.
use async_trait::async_trait;
use semwright_backends::fake::FakeDesktop;
use semwright_core::{Approval, ApprovalAnswer, ApprovedAccess, Approver, Broker, audit::Audit};
use semwright_policy::{AppAccess, Policy, PolicyConfig, Profile, ProjectPolicy, Setting};
use semwright_types::{AppIdentity, Envelope, ErrorCode, ExecuteRequest, Result, unique_id};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Answers after the test has had time to act while the question is open: approves once, or for
/// the whole application when the test says so.
#[derive(Default)]
struct Owner {
    asked: Notify,
    answer: Notify,
    whole_application: AtomicBool,
}
#[async_trait]
impl Approver for Owner {
    async fn approve(&self, _: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        self.asked.notify_one();
        self.answer.notified().await;
        Ok(if self.whole_application.load(Ordering::SeqCst) {
            ApprovalAnswer::Application(ApprovedAccess::Work)
        } else {
            ApprovalAnswer::Once
        })
    }
}

struct Fixture {
    broker: Arc<Broker>,
    desktop: Arc<FakeDesktop>,
    owner: Arc<Owner>,
    session: String,
    editor: AppIdentity,
    _dir: tempfile::TempDir,
}
impl Fixture {
    /// A project that may look at one editor and asks before changing it.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let desktop = Arc::new(FakeDesktop::new());
        let owner = Arc::new(Owner::default());
        let broker = Broker::new(
            Policy::new(PolicyConfig {
                profile: Profile::Desktop,
                ..Default::default()
            })
            .unwrap(),
            vec![desktop.clone()],
            audit,
            owner.clone(),
            None,
            json!({"fixture":true}),
            true,
        )
        .unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        broker
            .configure_project_policies(&dir.path().join("permissions"))
            .unwrap();
        let editor = AppIdentity {
            executable: "/opt/fixture/editor".into(),
            package: None,
            pid: 4242,
            started: 7,
        };
        desktop.set_program(Some(editor.clone()));
        let mut policy = ProjectPolicy::start_working(
            "demo",
            "Demo",
            std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
            Vec::<String>::new(),
        )
        .unwrap();
        // Finding the button looks at the whole desktop; that is not what these tests are about.
        policy.other_apps.look = Setting::Allow;
        policy.apps.insert(
            editor.app_key(),
            AppAccess {
                look: Setting::Allow,
                edit: Setting::Ask,
                executable: None,
            },
        );
        let session = unique_id();
        let projects = broker.projects().unwrap();
        projects.confirm(&policy).unwrap();
        projects.bind(&session, "demo", None).unwrap();
        Self {
            broker,
            desktop,
            owner,
            session,
            editor,
            _dir: dir,
        }
    }
    async fn call(&self, command: &str, args: Value) -> Envelope {
        let call = self.broker.clone().execute(
            self.session.clone(),
            unique_id(),
            ExecuteRequest {
                command: command.into(),
                args,
                dry_run: false,
                backend: None,
            },
            CancellationToken::new(),
        );
        // A question the test does not answer would otherwise wait forever.
        tokio::time::timeout(Duration::from_secs(20), call)
            .await
            .unwrap_or_else(|_| panic!("{command} waited for an answer nobody gives"))
    }
    async fn export_button(&self) -> Value {
        let found = self
            .call(
                "ui.find",
                json!({"selector":{"name":{"op":"exact","value":"Export"}}}),
            )
            .await;
        assert!(found.ok, "{found:?}");
        json!({"ref":found.data.unwrap()["nodes"][0]["ref"]})
    }
    fn set_editor(&self, look: Setting, edit: Setting) {
        let projects = self.broker.projects().unwrap();
        let mut policy = (*projects.active(&self.session).unwrap().policy).clone();
        policy.apps.insert(
            self.editor.app_key(),
            AppAccess {
                look,
                edit,
                executable: None,
            },
        );
        projects.confirm(&policy).unwrap();
    }
}

#[tokio::test]
async fn a_late_approval_does_not_outlive_a_rule_that_now_denies() {
    let f = Fixture::new();
    let button = f.export_button().await;
    let (result, ()) = tokio::join!(f.call("ui.invoke", button.clone()), async {
        f.owner.asked.notified().await;
        f.set_editor(Setting::Allow, Setting::Deny);
        f.owner.answer.notify_one();
    });
    let error = result.error.unwrap();
    assert_eq!(error.code, ErrorCode::PolicyDenied, "{error:?}");
    assert_eq!(f.desktop.invocations(), 0);

    // The refusal is the one the rule gives when it is asked first.
    let again = f.call("ui.invoke", button).await.error.unwrap();
    assert_eq!(again.message, error.message);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn a_late_approval_for_the_application_keeps_nothing_and_is_audited_with_the_new_rule() {
    let f = Fixture::new();
    f.owner.whole_application.store(true, Ordering::SeqCst);
    let button = f.export_button().await;
    let (result, ()) = tokio::join!(f.call("ui.invoke", button.clone()), async {
        f.owner.asked.notified().await;
        f.set_editor(Setting::Allow, Setting::Deny);
        f.owner.answer.notify_one();
    });
    assert_eq!(result.error.unwrap().code, ErrorCode::PolicyDenied);
    let records = f.call("audit.tail", json!({"limit":50})).await;
    let records = records.data.unwrap()["events"].clone();
    let refused = records
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["command"] == "ui.invoke" && record["phase"] != "start")
        .unwrap();
    assert_eq!(refused["decision"], "deny", "{refused}");
    assert_eq!(refused["project"]["verdict"], "deny", "{refused}");
    assert!(refused["grant"].is_null(), "{refused}");

    // Once the owner asks again about changes, the old answer covers nothing.
    f.set_editor(Setting::Allow, Setting::Ask);
    let (result, ()) = tokio::join!(f.call("ui.invoke", button), async {
        f.owner.asked.notified().await;
        f.owner.answer.notify_one();
    });
    assert!(result.ok, "{result:?}");
    f.broker.shutdown().await;
}

#[tokio::test]
async fn an_approval_still_runs_when_the_rules_did_not_take_it_away() {
    let f = Fixture::new();
    let button = f.export_button().await;
    let (result, ()) = tokio::join!(f.call("ui.invoke", button), async {
        f.owner.asked.notified().await;
        // Another change to the project is not a reason to lose the answer.
        f.set_editor(Setting::Ask, Setting::Ask);
        f.owner.answer.notify_one();
    });
    assert!(result.ok, "{result:?}");
    assert_eq!(f.desktop.invocations(), 1);
    f.broker.shutdown().await;
}

#[tokio::test]
async fn a_read_that_waited_is_about_the_program_that_has_the_process_now() {
    let f = Fixture::new();
    let button = f.export_button().await;
    let projects = f.broker.projects().unwrap();
    let mut policy = (*projects.active(&f.session).unwrap().policy).clone();
    policy.other_apps.look = Setting::Ask;
    projects.confirm(&policy).unwrap();
    let looking = async {
        f.owner.asked.notified().await;
        let look_at = f.call(
            "ui.snapshot",
            json!({"app":format!("pid:{}", f.editor.pid)}),
        );
        let owner = async {
            // Long enough for the read to pass its first check and queue.
            tokio::time::sleep(Duration::from_millis(100)).await;
            f.desktop.set_program(Some(AppIdentity {
                executable: "/tmp/other/program".into(),
                ..f.editor.clone()
            }));
            f.owner.answer.notify_one();
        };
        tokio::join!(look_at, owner).0
    };
    let (_, looked) = tokio::join!(f.call("ui.invoke", button), looking);
    let error = looked.error.unwrap();
    assert_eq!(error.code, ErrorCode::ConsentRequired, "{error:?}");
    f.broker.shutdown().await;
}

#[tokio::test]
async fn an_answer_about_one_program_does_not_cover_another() {
    let f = Fixture::new();
    // Reading asks for this editor and for every other program.
    f.set_editor(Setting::Ask, Setting::Ask);
    let projects = f.broker.projects().unwrap();
    let mut policy = (*projects.active(&f.session).unwrap().policy).clone();
    policy.other_apps.look = Setting::Ask;
    projects.confirm(&policy).unwrap();
    let look_at = json!({"app":format!("pid:{}", f.editor.pid)});

    let (looked, ()) = tokio::join!(f.call("ui.snapshot", look_at.clone()), async {
        f.owner.asked.notified().await;
        f.desktop.set_program(Some(AppIdentity {
            executable: "/tmp/other/program".into(),
            ..f.editor.clone()
        }));
        f.owner.answer.notify_one();
    });
    assert!(looked.data.is_none(), "{looked:?}");
    let error = looked.error.unwrap();
    assert_eq!(error.code, ErrorCode::ConsentRequired, "{error:?}");

    // The same answer is enough while the program stays the same.
    let (looked, ()) = tokio::join!(f.call("ui.snapshot", look_at), async {
        f.owner.asked.notified().await;
        f.owner.answer.notify_one();
    });
    assert!(looked.ok, "{looked:?}");
    f.broker.shutdown().await;
}

#[tokio::test]
async fn an_operation_that_waited_behind_a_question_follows_the_rules_of_now() {
    for (look, code) in [
        (Setting::Deny, ErrorCode::PolicyDenied),
        (Setting::Ask, ErrorCode::ConsentRequired),
    ] {
        let f = Fixture::new();
        let button = f.export_button().await;
        let looking = async {
            f.owner.asked.notified().await;
            let look_at = f.call("ui.inspect", button.clone());
            let owner = async {
                // Long enough for the read to pass its first check and queue.
                tokio::time::sleep(Duration::from_millis(100)).await;
                f.set_editor(look, Setting::Ask);
                f.owner.answer.notify_one();
            };
            tokio::join!(look_at, owner).0
        };
        let (_, looked) = tokio::join!(f.call("ui.invoke", button.clone()), looking);
        let error = looked.error.unwrap();
        assert_eq!(error.code, code, "{error:?}");
        f.broker.shutdown().await;
    }
}
