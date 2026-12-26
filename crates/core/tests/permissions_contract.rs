//! permissions.check / explain / list / revoke against a real broker with project policies.
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_policy::{
    Effect, Policy, PolicyConfig, Profile, ProjectPolicy, ProjectRequest, Rule, RuleState,
};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, Risk, unique_id};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio_util::sync::CancellationToken;

/// Native Blender stand-in that counts executions, so reports can prove they never dispatch.
struct Blender {
    calls: Arc<AtomicUsize>,
}
#[async_trait::async_trait]
impl semwright_backend_api::Backend for Blender {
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
            true,
            "Permissions Blender fixture",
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
            _ => Ok(json!({"name":"Cube"})),
        }
    }
}

/// Accessibility stand-in for a live UI backend.
struct Accessibility;
#[async_trait::async_trait]
impl semwright_backend_api::Backend for Accessibility {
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
            "Permissions accessibility fixture",
            "",
        )]
    }
    async fn execute(
        &self,
        _: &semwright_backend_api::Context,
        _: &str,
        _: &Value,
    ) -> semwright_types::Result<Value> {
        Ok(json!({"invoked":true}))
    }
}

struct Fixture {
    broker: Arc<Broker>,
    calls: Arc<AtomicUsize>,
    _dirs: Vec<tempfile::TempDir>,
    session: String,
}

impl Fixture {
    fn new(with_project: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let policy = Policy::new(PolicyConfig {
            profile: Profile::Desktop,
            allow: ["blender.observe", "blender.modify", "ui.invoke"]
                .into_iter()
                .map(String::from)
                .collect(),
            ..Default::default()
        })
        .unwrap();
        let broker = Broker::new(
            policy,
            vec![
                Arc::new(Blender {
                    calls: calls.clone(),
                }),
                Arc::new(Accessibility),
            ],
            audit,
            Arc::new(NoApprover),
            None,
            json!({"fixture":"permissions"}),
            false,
        )
        .unwrap();
        let session = unique_id();
        let mut dirs = vec![dir];
        if with_project {
            let store = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o700))
                    .unwrap();
            }
            let project = tempfile::tempdir().unwrap();
            broker.configure_project_policies(store.path()).unwrap();
            let projects = broker.projects().unwrap();
            // The broker compares the stored folder with its canonical path, as first run
            // records it (`\\?\` on Windows, `/private/var` on macOS).
            let root = std::fs::canonicalize(project.path()).unwrap();
            let policy = ProjectPolicy::start_working(
                "robotgame",
                "RobotGame",
                root.to_str().unwrap(),
                ["org.blender.Blender".to_string()],
            )
            .unwrap();
            projects.confirm(&policy).unwrap();
            projects.bind(&session, "robotgame", None).unwrap();
            dirs.push(store);
            dirs.push(project);
        }
        Self {
            broker,
            calls,
            _dirs: dirs,
            session,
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

    fn remember(&self, id: &str) {
        let effects = BTreeSet::from([Effect::ModifyFile]);
        let request = ProjectRequest {
            command: "blender.scene.save",
            risk: Risk::Mutating,
            app: Some("org.blender.Blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: Some("scenes/robot.blend"),
            effects: &effects,
        };
        let rule = Rule::from_request(&request, id, "approval card", 1).unwrap();
        self.broker
            .projects()
            .unwrap()
            .remember("robotgame", rule)
            .unwrap();
    }
}

#[tokio::test]
async fn check_without_a_project_reports_the_global_policy_and_never_dispatches() {
    let f = Fixture::new(false);
    let r = f
        .call(
            "permissions.check",
            json!({"steps":[
                {"command":"blender.object.list"},
                {"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}},
                {"command":"ui.invoke"},
                {"command":"no.such.command"}
            ]}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let report = r.data.unwrap();
    assert_eq!(report["policy"]["state"], "missing");
    assert_eq!(report["allowed"], json!([0, 1]));
    assert_eq!(report["unknown"], json!([2, 3]));
    assert_eq!(report["compatible"], "partially");
    // ui.invoke is an accessibility route: it needs a real, unlocked desktop.
    assert_eq!(report["needs_interactive_desktop"], true);
    assert_eq!(report["interactive_steps"], json!([2]));
    assert_eq!(
        f.calls.load(Ordering::SeqCst),
        0,
        "a check must never dispatch"
    );
}

#[tokio::test]
async fn check_agrees_with_execution_under_a_project_policy() {
    let f = Fixture::new(true);
    let r = f
        .call(
            "permissions.check",
            json!({"steps":[
                {"command":"blender.object.list"},
                {"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}}
            ]}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let report = r.data.unwrap();
    assert_eq!(report["policy"]["state"], "confirmed");
    assert_eq!(report["policy"]["id"], "robotgame");
    assert_eq!(report["allowed"], json!([0]));
    assert_eq!(report["needed"], json!([1]));
    let transform = &report["steps"][1];
    // A built-in route is not a typed driver operation, so it cannot be remembered.
    assert_eq!(transform["proposal"]["rememberable"], false);
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);

    // Execution takes the same decision: the allowed step runs, the needed one asks, and with
    // nobody to answer it does not run.
    assert!(f.call("blender.object.list", json!({})).await.ok);
    let asked = f
        .call(
            "blender.object.transform",
            json!({"name":"Cube","location":[1,2,3]}),
        )
        .await;
    assert!(!asked.ok, "{asked:?}");
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn check_takes_a_route_plan_with_the_selected_route_required() {
    let f = Fixture::new(true);
    let r = f
        .call(
            "permissions.check",
            json!({"plan":{"candidates":[
                {"command":"ui.invoke"},
                {"command":"blender.object.list"}
            ]}}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let report = r.data.unwrap();
    assert_eq!(
        report["route_plan"]["selected"]["command"],
        "blender.object.list"
    );
    assert_eq!(report["steps"][1]["optional"], false);
    assert_eq!(report["steps"][1]["bucket"], "allowed");
    // The alternative is optional and cannot be decided without a live reference.
    assert_eq!(report["steps"][0]["optional"], true);
    assert_eq!(report["unknown"], json!([0]));
    assert_eq!(report["compatible"], "yes");
}

#[tokio::test]
async fn explain_names_the_layers_and_the_owner() {
    let f = Fixture::new(true);
    let r = f
        .call(
            "permissions.explain",
            json!({"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}}),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let explanation = r.data.unwrap();
    assert_eq!(explanation["decision"], "ask");
    assert_eq!(explanation["layers"][0]["layer"], "global");
    assert_eq!(explanation["layers"][1]["layer"], "project");
    assert_eq!(explanation["layers"][1]["verdict"], "ask");
    assert!(
        explanation["note"]
            .as_str()
            .unwrap()
            .contains("Only the owner")
    );
    let unknown = f
        .call("permissions.explain", json!({"command":"ui.invoke"}))
        .await;
    assert!(!unknown.ok);
}

#[tokio::test]
async fn list_and_revoke_only_narrow() {
    let f = Fixture::new(true);
    f.remember("save-scenes");
    f.remember("save-again");
    let listed = f.call("permissions.list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
    let listing = listed.data.unwrap();
    assert_eq!(listing["name"], "RobotGame");
    assert_eq!(listing["rules"].as_array().unwrap().len(), 2);
    assert!(
        listing["rules"][0]["scope"]
            .as_str()
            .unwrap()
            .contains("blender.scene.save")
    );

    let suspended = f
        .call(
            "permissions.revoke",
            json!({"rules":["save-again"],"action":"suspend"}),
        )
        .await;
    assert!(suspended.ok, "{suspended:?}");
    let revoked = f
        .call("permissions.revoke", json!({"rules":["save-scenes"]}))
        .await;
    assert!(revoked.ok, "{revoked:?}");
    assert_eq!(revoked.data.unwrap()["rules"][0]["id"], "save-scenes");

    let policy = f
        .broker
        .projects()
        .unwrap()
        .active(&f.session)
        .unwrap()
        .policy;
    assert_eq!(policy.rules.len(), 1);
    assert_eq!(policy.rules[0].id, "save-again");
    assert_eq!(policy.rules[0].state, RuleState::Suspended);

    // A rule that does not exist is refused, and nothing changes.
    let missing = f
        .call("permissions.revoke", json!({"rules":["nope"]}))
        .await;
    assert!(!missing.ok);
    // Suspending again never resumes it.
    let again = f
        .call(
            "permissions.revoke",
            json!({"rules":["save-again"],"action":"suspend"}),
        )
        .await;
    assert!(again.ok, "{again:?}");
}

#[tokio::test]
async fn revoke_without_a_project_is_refused() {
    let f = Fixture::new(false);
    let r = f
        .call("permissions.revoke", json!({"rules":["anything"]}))
        .await;
    assert_eq!(r.error.unwrap().code, ErrorCode::PolicyDenied);
}

#[test]
fn no_permissions_command_can_widen_a_policy() {
    let commands: Vec<Value> = serde_json::from_str(semwright_registry::BUILTIN_COMMANDS).unwrap();
    let names: Vec<&str> = commands
        .iter()
        .filter_map(|command| command["name"].as_str())
        .filter(|name| name.starts_with("permissions."))
        .collect();
    assert_eq!(
        names,
        [
            "permissions.check",
            "permissions.explain",
            "permissions.list",
            "permissions.part.use",
            "permissions.project.use",
            "permissions.revoke"
        ]
    );
    let revoke = commands
        .iter()
        .find(|command| command["name"] == "permissions.revoke")
        .unwrap();
    assert_eq!(
        revoke["input_schema"]["properties"]["action"]["enum"],
        json!(["revoke", "suspend"])
    );
    // This command waits for the owner's answer to the first-run question while it runs, so
    // its limit must outlast the five minutes that question stays open.
    let setup = commands
        .iter()
        .find(|command| command["name"] == "permissions.project.use")
        .unwrap();
    let limit = setup["timeout_ms"].as_u64().unwrap();
    assert!(limit > 300_000, "{limit}");
}

#[tokio::test]
async fn project_use_binds_and_a_task_limit_cannot_be_escaped() {
    let f = Fixture::new(true);
    let unknown = f
        .call("permissions.project.use", json!({"project":"elsewhere"}))
        .await;
    assert!(unknown.ok, "{unknown:?}");
    assert_eq!(unknown.data.unwrap()["needs_setup"], true);

    let bound = f
        .call(
            "permissions.project.use",
            json!({"project":"robotgame","task_limit":{"read_only":true}}),
        )
        .await;
    assert!(bound.ok, "{bound:?}");
    let bound = bound.data.unwrap();
    assert_eq!(bound["needs_setup"], false);
    assert_eq!(bound["name"], "RobotGame");
    assert_eq!(bound["task_limit"]["read_only"], true);

    // Binding the same project again without a limit keeps the limit.
    let again = f
        .call("permissions.project.use", json!({"project":"robotgame"}))
        .await;
    assert_eq!(again.data.unwrap()["task_limit"]["read_only"], true);
    // Switching projects would drop it, so it is refused.
    let switch = f
        .call("permissions.project.use", json!({"project":"elsewhere"}))
        .await;
    assert_eq!(switch.error.unwrap().code, ErrorCode::PolicyDenied);
    let check = f
        .call(
            "permissions.check",
            json!({"steps":[{"command":"blender.object.transform","args":{"name":"Cube","location":[1,2,3]}}]}),
        )
        .await;
    assert_eq!(check.data.unwrap()["forbidden"], json!([0]));
}

#[tokio::test]
async fn a_moved_project_reports_its_hold() {
    let f = Fixture::new(true);
    let root = f
        .broker
        .projects()
        .unwrap()
        .active(&f.session)
        .unwrap()
        .policy
        .root
        .clone();
    std::fs::remove_dir_all(&root).unwrap();
    let bound = f
        .call("permissions.project.use", json!({"project":"robotgame"}))
        .await;
    assert!(bound.ok, "{bound:?}");
    let bound = bound.data.unwrap();
    assert!(bound["policy"]["held"].is_string(), "{bound}");
    let listed = f.call("permissions.list", json!({})).await;
    assert!(listed.ok, "{listed:?}");
}
