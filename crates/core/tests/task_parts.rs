//! A session that was given a part of a document, through the real registry, broker and policy.
//! The Blender driver is a stand-in that answers what a change reaches; the real answer comes from
//! `crates/driver-blender/src/parts.py`, which has its own test on real Blender. The other drivers
//! are stand-ins with fixed answers: the broker itself places what their requests change.
use async_trait::async_trait;
use semwright_backend_api::{
    Backend, Context, ProvidedCapability, Provider, ProviderInterfaces, feature,
};
use semwright_core::{
    Approval, ApprovalAnswer, Approver, Broker, GrantOffer, GrantScope, audit::Audit,
};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::*;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const MOVE: &str = "driver.blender.object.transform";
const OUTSIDE: &str = "driver.blender.semantic.outside";
const SAVE: &str = "driver.blender.file.save_current";
const STILL_OPENS: &str = "driver.blender.file.still_opens";

fn descriptor(identity: &ProviderIdentity, name: &str, risk: Risk) -> CommandDescriptor {
    CommandDescriptor {
        name: name.into(),
        version: "1".into(),
        description: "Stand-in".into(),
        input_schema: json!({"type":"object"}),
        output_schema: json!({"type":"object"}),
        requires: vec![identity.id.clone()],
        risk,
        idempotency: Idempotency::NonIdempotent,
        timeout_ms: 1000,
        dry_run: false,
        interactive_consent: false,
        backends: vec![identity.id.clone()],
    }
}

/// Holds one Object per collection, `Attic Floor` and `Study Table`.
struct Blender {
    identity: ProviderIdentity,
    commands: Vec<CommandDescriptor>,
    calls: Mutex<Vec<(String, Value)>>,
    answer: Mutex<Option<Result<Value>>>,
}
impl Blender {
    fn new(tells_what_is_outside: bool) -> Arc<Self> {
        // The owner's manifest may leave the application out, so the namespace has to be enough.
        let identity = ProviderIdentity::external(SourceKind::Driver, "blender", "1").unwrap();
        let mut commands = vec![
            descriptor(&identity, MOVE, Risk::MutatingReversible),
            descriptor(&identity, "driver.blender.object.list", Risk::ReadOnly),
        ];
        if tells_what_is_outside {
            commands.push(descriptor(&identity, OUTSIDE, Risk::ReadOnly));
        }
        Arc::new(Self {
            identity,
            commands,
            calls: Mutex::default(),
            answer: Mutex::default(),
        })
    }
    fn ran(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(command, _)| command != OUTSIDE)
            .map(|(_, args)| args["name"].as_str().unwrap_or("").to_owned())
            .collect()
    }
}
#[async_trait]
impl Provider for Blender {
    fn identity(&self) -> &ProviderIdentity {
        &self.identity
    }
    fn supports(&self, name: &str) -> bool {
        self.commands.iter().any(|command| command.name == name)
    }
    async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        Ok(self.commands.iter().cloned().map(Into::into).collect())
    }
    async fn probe(&self) -> Vec<Feature> {
        self.commands
            .iter()
            .map(|command| {
                feature(
                    &self.identity.id,
                    &command.name,
                    true,
                    "stand-in",
                    "stand-in",
                )
            })
            .collect()
    }
    fn interfaces(&self) -> ProviderInterfaces {
        ProviderInterfaces::default()
    }
    async fn execute(
        &self,
        _: &Context,
        command: &CommandDescriptor,
        args: &Value,
    ) -> Result<Value> {
        let command = command.name.as_str();
        self.calls
            .lock()
            .unwrap()
            .push((command.to_owned(), args.clone()));
        if command != OUTSIDE {
            return Ok(json!({}));
        }
        if let Some(answer) = self.answer.lock().unwrap().clone() {
            return answer;
        }
        let place = |name: &str| name.split(' ').next().unwrap_or("").to_owned();
        let name = args["args"]["name"].as_str().unwrap_or("");
        let inside = args["collections"]
            .as_array()
            .unwrap()
            .contains(&json!(place(name)));
        Ok(if inside {
            json!({"known":true,"outside":[],"count":0})
        } else {
            json!({"known":true,"count":1,"outside":[{"type":"Object","name":name,"collections":[place(name)]}]})
        })
    }
}

/// The backend of the built-in `blender.*` commands, which work in the owner's own open Blender.
#[derive(Default)]
struct OpenBlender(Mutex<Vec<String>>);
#[async_trait]
impl Backend for OpenBlender {
    fn name(&self) -> &'static str {
        "blender"
    }
    fn supports(&self, command: &str) -> bool {
        command.starts_with("blender.")
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| "blender.session".into())
    }
    async fn probe(&self) -> Vec<Feature> {
        vec![feature("blender", "blender.session", true, "stand-in", "")]
    }
    async fn execute(&self, _: &Context, command: &str, _: &Value) -> Result<Value> {
        self.0.lock().unwrap().push(command.to_owned());
        Ok(match command {
            "blender.object.list" => json!({"objects":[],"truncated":false}),
            _ => json!({"changed":true}),
        })
    }
}

/// Copies nothing, and says that every copy had the same contents.
struct Copies;
#[async_trait]
impl Backend for Copies {
    fn name(&self) -> &'static str {
        "artifacts"
    }
    fn supports(&self, command: &str) -> bool {
        command == "artifact.handoff"
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| command.into())
    }
    async fn probe(&self) -> Vec<Feature> {
        vec![feature(
            "artifacts",
            "artifact.handoff",
            true,
            "stand-in",
            "",
        )]
    }
    async fn execute(&self, _: &Context, _: &str, args: &Value) -> Result<Value> {
        // What the code tool worked on reads differently from the document it started from.
        let worked = args["source_path"]
            .as_str()
            .is_some_and(|path| path.contains("-work"));
        let digest = if worked { "1" } else { "0" }.repeat(64);
        Ok(json!({
            "copied":true,"atomic":true,"bytes":7,"sha256":digest,
            "source":{"root":args["source_root"],"path":args["source_path"]},
            "destination":{"root":args["destination_root"],"path":args["destination_path"]},
            "semantic_type":args["semantic_type"],"media_type":args["media_type"]
        }))
    }
}

/// A driver whose commands always give the same answer. The ones with an answer are read-only.
struct Fixed {
    identity: ProviderIdentity,
    commands: Vec<CommandDescriptor>,
    answers: Mutex<Vec<(&'static str, Value)>>,
    ran: Mutex<Vec<String>>,
}
impl Fixed {
    fn new(app: &str, changes: &[&str], answers: Vec<(&'static str, Value)>) -> Arc<Self> {
        Self::from(SourceKind::Driver, app, changes, answers)
    }
    fn from(
        kind: SourceKind,
        id: &str,
        changes: &[&str],
        answers: Vec<(&'static str, Value)>,
    ) -> Arc<Self> {
        let identity = ProviderIdentity::external(kind, id, "1").unwrap();
        let reads = answers
            .iter()
            .map(|(name, _)| descriptor(&identity, name, Risk::ReadOnly));
        let commands = changes
            .iter()
            .map(|name| descriptor(&identity, name, Risk::MutatingReversible))
            .chain(reads)
            .collect();
        Arc::new(Self {
            identity,
            commands,
            answers: Mutex::new(answers),
            ran: Mutex::default(),
        })
    }
}
#[async_trait]
impl Provider for Fixed {
    fn identity(&self) -> &ProviderIdentity {
        &self.identity
    }
    fn supports(&self, name: &str) -> bool {
        self.commands.iter().any(|command| command.name == name)
    }
    async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        Ok(self.commands.iter().cloned().map(Into::into).collect())
    }
    async fn probe(&self) -> Vec<Feature> {
        self.commands
            .iter()
            .map(|command| {
                feature(
                    &self.identity.id,
                    &command.name,
                    true,
                    "stand-in",
                    "stand-in",
                )
            })
            .collect()
    }
    fn interfaces(&self) -> ProviderInterfaces {
        ProviderInterfaces::default()
    }
    async fn execute(
        &self,
        _: &Context,
        command: &CommandDescriptor,
        args: &Value,
    ) -> Result<Value> {
        let answers = self.answers.lock().unwrap();
        if let Some((_, answer)) = answers.iter().find(|(name, _)| *name == command.name) {
            return Ok(answer.clone());
        }
        self.ran.lock().unwrap().push(args.to_string());
        Ok(json!({}))
    }
}

#[derive(Default)]
struct Owner {
    /// While this is held, a question stays open.
    reading: tokio::sync::Mutex<()>,
    answers: Mutex<Vec<ApprovalAnswer>>,
    asked: Mutex<Vec<(String, Option<GrantOffer>)>>,
}
#[async_trait]
impl Approver for Owner {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        assert!(approval.remember.is_none());
        self.asked
            .lock()
            .unwrap()
            .push((approval.summary, approval.grant_offer));
        let _read = self.reading.lock().await;
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop()
            .unwrap_or(ApprovalAnswer::Declined))
    }
}

struct Studio<P> {
    broker: Arc<Broker>,
    driver: Arc<P>,
    owner: Arc<Owner>,
    audit: Arc<Audit>,
    _dir: tempfile::TempDir,
}
impl<P: Provider + 'static> Studio<P> {
    async fn new(confirm_mutations: bool, driver: Arc<P>) -> Self {
        Self::with(confirm_mutations, driver, vec![], vec![]).await
    }
    async fn with(
        confirm_mutations: bool,
        driver: Arc<P>,
        backends: Vec<Arc<dyn Backend>>,
        filesystem: Vec<FilesystemGrant>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let audit = Audit::open(&dir.path().join("audit"), 65536, 2).unwrap();
        let owner = Arc::new(Owner::default());
        let broker = Broker::new(
            Policy::new(PolicyConfig {
                allow: [
                    driver.identity().id.clone(),
                    "desktop.observe".into(),
                    "blender.observe".into(),
                    "blender.modify".into(),
                    "governed".into(),
                    "driver:blender".into(),
                    "filesystem.read:work".into(),
                    "filesystem.write:work".into(),
                ]
                .into(),
                filesystem,
                confirm_mutations,
                ..Default::default()
            })
            .unwrap(),
            backends,
            audit.clone(),
            owner.clone(),
            None,
            json!({}),
            false,
        )
        .unwrap();
        broker.mount_provider(driver.clone()).await.unwrap();
        Self {
            broker,
            driver,
            owner,
            audit,
            _dir: dir,
        }
    }
    async fn call(&self, session: &str, command: &str, args: Value) -> Envelope {
        self.broker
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
    async fn part(&self, session: &str, inside: &[&str]) -> Envelope {
        self.call(
            session,
            "permissions.part.use",
            json!({"app":"blender","inside":inside}),
        )
        .await
    }
    fn asked(&self) -> usize {
        self.owner.asked.lock().unwrap().len()
    }
}

#[tokio::test]
async fn a_part_is_taken_while_the_owner_reads_a_question() {
    let studio = Studio::new(false, Blender::new(true)).await;
    assert!(studio.part("attic", &["Attic"]).await.ok);
    let reading = studio.owner.reading.lock().await;
    let asking = studio.call("attic", MOVE, json!({"name":"Study Table"}));
    let second_agent = async {
        while studio.asked() == 0 {
            tokio::task::yield_now().await;
        }
        let given =
            tokio::time::timeout(Duration::from_secs(5), studio.part("study", &["Study"])).await;
        drop(reading);
        given
    };
    let (declined, given) = tokio::join!(asking, second_agent);
    assert_eq!(declined.error.unwrap().code, ErrorCode::PolicyDenied);
    assert!(given.expect("it waited for the question").ok);
}

#[tokio::test]
async fn only_a_change_outside_the_part_asks() {
    let studio = Studio::new(false, Blender::new(true)).await;
    // Without a part nothing changes.
    assert!(
        studio
            .call("free", MOVE, json!({"name":"Study Table"}))
            .await
            .ok
    );
    let given = studio.part("attic", &["Attic"]).await;
    assert_eq!(
        given.data.unwrap(),
        json!({"app":"blender","inside":["Attic"]})
    );
    assert!(
        studio
            .call("attic", MOVE, json!({"name":"Attic Floor"}))
            .await
            .ok
    );
    {
        // The Blender driver tells a change it was asked about by its arguments.
        let calls = studio.driver.calls.lock().unwrap();
        let [.., (outside, question), (ran, args)] = calls.as_slice() else {
            panic!("{calls:?}")
        };
        assert_eq!((outside.as_str(), ran.as_str()), (OUTSIDE, MOVE));
        assert_eq!(
            (&question["command"], &question["args"]),
            (&json!(MOVE), args)
        );
    }
    // Looking at everything stays free.
    assert!(
        studio
            .call("attic", "driver.blender.object.list", json!({}))
            .await
            .ok
    );
    assert_eq!(studio.asked(), 0);

    let refused = studio
        .call("attic", MOVE, json!({"name":"Study Table"}))
        .await;
    assert_eq!(refused.error.unwrap().code, ErrorCode::PolicyDenied);
    assert_eq!(studio.driver.ran(), ["Study Table", "Attic Floor", ""]);
    {
        let asked = studio.owner.asked.lock().unwrap();
        assert!(
            asked[0].0.starts_with(
                r#"This changes something outside "Attic", the part this task was given: Object "Study Table" in "Study"."#
            ),
            "{}",
            asked[0].0
        );
        assert!(asked[0].0.contains(MOVE) || asked[0].0.contains("Study Table"));
    }
    studio
        .owner
        .answers
        .lock()
        .unwrap()
        .push(ApprovalAnswer::Once);
    assert!(
        studio
            .call("attic", MOVE, json!({"name":"Study Table"}))
            .await
            .ok
    );
    let events = json!(studio.audit.tail(20).unwrap()).to_string();
    assert!(events.contains("require_confirmation") || events.contains("allow_after_confirmation"));
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn an_earlier_permission_does_not_cover_what_is_outside() {
    let studio = Studio::new(true, Blender::new(true)).await;
    studio.part("attic", &["Attic"]).await;
    studio
        .owner
        .answers
        .lock()
        .unwrap()
        .push(ApprovalAnswer::Session(GrantScope::Provider));
    for _ in 0..3 {
        assert!(
            studio
                .call("attic", MOVE, json!({"name":"Attic Floor"}))
                .await
                .ok
        );
    }
    assert_eq!(studio.asked(), 1, "the session permission covers the part");
    let refused = studio
        .call("attic", MOVE, json!({"name":"Study Table"}))
        .await;
    assert!(!refused.ok);
    {
        let asked = studio.owner.asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert!(asked[0].1.is_some());
        assert!(
            asked[1].1.is_none(),
            "no lasting permission is offered for a change outside the part"
        );
    }
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn a_part_can_only_get_smaller() {
    let studio = Studio::new(false, Blender::new(true)).await;
    assert!(studio.part("s", &["Attic", "Study"]).await.ok);
    assert!(
        studio
            .call("s", MOVE, json!({"name":"Study Table"}))
            .await
            .ok
    );
    assert!(studio.part("s", &["Attic"]).await.ok);
    // A stop takes back permissions, and the part is not one.
    studio.broker.stop_session("s");
    let wider = studio.part("s", &["Attic", "Study"]).await;
    assert_eq!(wider.error.unwrap().code, ErrorCode::PolicyDenied);
    assert!(
        !studio
            .call("s", MOVE, json!({"name":"Study Table"}))
            .await
            .ok
    );
    for invalid in [
        json!({"app":"blender","inside":[]}),
        json!({"app":"blender"}),
        json!({"app":"godot","inside":["Attic"]}),
        json!({"app":"photoshop","inside":["Attic"]}),
    ] {
        assert!(!studio.call("s", "permissions.part.use", invalid).await.ok);
    }
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn a_change_nobody_can_place_asks_or_does_not_run() {
    // A driver that has no such check.
    let old = Studio::new(false, Blender::new(false)).await;
    old.part("attic", &["Attic"]).await;
    let refused = old.call("attic", MOVE, json!({"name":"Attic Floor"})).await;
    assert!(!refused.ok);
    assert!(old.owner.asked.lock().unwrap()[0].0.starts_with(
        r#"Semwright cannot tell whether this stays inside "Attic", the part this task was given."#
    ));
    assert!(old.driver.ran().is_empty());
    old.broker.shutdown().await;

    let studio = Studio::new(false, Blender::new(true)).await;
    studio.part("attic", &["Attic"]).await;
    // The driver cannot tell: ask.
    *studio.driver.answer.lock().unwrap() = Some(Ok(json!({"known":false,"outside":[],"count":0})));
    assert!(
        !studio
            .call("attic", MOVE, json!({"name":"Attic Floor"}))
            .await
            .ok
    );
    assert_eq!(studio.asked(), 1);
    // The change names nothing that exists, or the answer makes no sense: it does not run, and
    // nobody is asked about it.
    for answer in [
        Err(Error::new(ErrorCode::StaleReference, "gone")),
        Ok(json!({"outside":"nothing"})),
    ] {
        *studio.driver.answer.lock().unwrap() = Some(answer);
        assert!(
            !studio
                .call("attic", MOVE, json!({"name":"Attic Floor"}))
                .await
                .ok
        );
    }
    assert_eq!(studio.asked(), 1);
    assert!(studio.driver.ran().is_empty());
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn a_save_that_nobody_could_open_afterwards_asks() {
    let inside = json!({"known":true,"outside":[],"count":0});
    let answers = |still_opens: &str| {
        vec![
            (OUTSIDE, inside.clone()),
            (STILL_OPENS, json!({"still_opens":still_opens})),
        ]
    };
    let driver = Fixed::new("blender", &[SAVE, MOVE], answers("yes"));
    let studio = Studio::new(false, driver).await;
    let save = json!({"path":"hall.blend"});
    studio.part("attic", &["Attic"]).await;
    assert!(studio.call("attic", SAVE, save.clone()).await.ok);
    assert_eq!(studio.asked(), 0);

    for (still_opens, question) in [
        (
            "no",
            r#"The scene got too heavy: a second Blender could not open and play it in 25 seconds. If it is saved, "hall.blend" may not open any more."#,
        ),
        (
            "unknown",
            r#"Semwright could not try whether "hall.blend" would still open after this save."#,
        ),
    ] {
        *studio.driver.answers.lock().unwrap() = answers(still_opens);
        let asked = studio.asked();
        // Only the save asks, and only the one of a task that was given a part.
        assert!(studio.call("attic", MOVE, json!({"name":"x"})).await.ok);
        assert!(studio.call("free", SAVE, save.clone()).await.ok);
        assert_eq!(studio.asked(), asked);
        let refused = studio.call("attic", SAVE, save.clone()).await;
        assert_eq!(refused.error.unwrap().code, ErrorCode::PolicyDenied);
        let summary = studio.owner.asked.lock().unwrap()[asked].0.clone();
        assert!(summary.starts_with(question), "{summary}");
    }
    assert_eq!(studio.driver.ran.lock().unwrap().len(), 5);
    // The owner may still want the heavy scene.
    let yes = ApprovalAnswer::Once;
    studio.owner.answers.lock().unwrap().push(yes);
    assert!(studio.call("attic", SAVE, save.clone()).await.ok);
    studio.broker.shutdown().await;

    // An older driver cannot try it.
    let driver = Fixed::new("blender", &[SAVE], vec![(OUTSIDE, inside)]);
    let studio = Studio::new(false, driver).await;
    studio.part("attic", &["Attic"]).await;
    assert!(!studio.call("attic", SAVE, save).await.ok);
    let summary = studio.owner.asked.lock().unwrap()[0].0.clone();
    assert!(
        summary.starts_with("Semwright could not try whether"),
        "{summary}"
    );
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn a_spreadsheet_task_keeps_to_its_cells() {
    const SET: &str = "driver.libreoffice.calc.set";
    let studio = Studio::new(false, Fixed::new("libreoffice", &[SET], vec![])).await;
    let part = json!({"app":"libreoffice","inside":["budget.ods#A1:B8"]});
    assert!(studio.call("s", "permissions.part.use", part).await.ok);
    let set = |path: &str, cell: &str| json!({"path":path,"cell":cell,"value":"7"});
    assert!(studio.call("s", SET, set("budget.ods", "B3")).await.ok);
    assert_eq!(studio.asked(), 0);
    for (path, cell) in [("budget.ods", "C3"), ("payroll.ods", "B3")] {
        assert!(!studio.call("s", SET, set(path, cell)).await.ok);
    }
    // Another session has no part.
    assert!(studio.call("free", SET, set("budget.ods", "C3")).await.ok);
    assert_eq!(studio.driver.ran.lock().unwrap().len(), 2);
    let asked = studio.owner.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    assert!(
        asked[0].0.starts_with(
            r#"This changes something outside "budget.ods#A1:B8", the part this task was given: Cell "C3" in "budget.ods"."#
        ),
        "{}",
        asked[0].0
    );
}

#[tokio::test]
async fn a_godot_task_keeps_to_its_node_of_the_open_scene() {
    const PATCH: &str = "driver.godot.node.patch";
    const SESSIONS: &str = "driver.godot.session.list";
    let project = |scene: &str| json!({"stamp":{"revision":4},"data":{"scene":scene}});
    let driver = Fixed::new(
        "godot",
        &[PATCH],
        vec![
            (SESSIONS, json!({"sessions":[{"session":"g1"}]})),
            ("driver.godot.project.inspect", project("res://main.tscn")),
        ],
    );
    let studio = Studio::new(false, driver).await;
    for session in ["s", "t"] {
        let part = json!({"app":"godot","inside":["res://main.tscn#Shelf"]});
        let taken = studio.call(session, "permissions.part.use", part).await;
        assert!(taken.ok);
    }
    let patch = |target: &str| json!({"session":"g1","target":target,"properties":[{"name":"position","value":1}]});
    let answers = |sessions: Value, scene: &str| {
        *studio.driver.answers.lock().unwrap() = vec![
            (SESSIONS, sessions),
            ("driver.godot.project.inspect", project(scene)),
        ];
    };
    assert!(studio.call("s", PATCH, patch("Shelf/Box")).await.ok);
    assert_eq!(studio.asked(), 0);
    assert!(!studio.call("s", PATCH, patch("Owner")).await.ok);
    // The same node path in another scene is somebody else's.
    answers(json!({"sessions":[{"session":"g1"}]}), "res://menu.tscn");
    assert!(!studio.call("s", PATCH, patch("Shelf/Box")).await.ok);
    // No open scene, or two projects: a node path has no single place.
    answers(json!({"sessions":[{"session":"g1"}]}), "");
    assert!(!studio.call("t", PATCH, patch("Shelf/Box")).await.ok);
    answers(
        json!({"sessions":[{"session":"g1"},{"session":"g2"}]}),
        "res://main.tscn",
    );
    assert!(!studio.call("t", PATCH, patch("Shelf/Box")).await.ok);
    assert_eq!(studio.driver.ran.lock().unwrap().len(), 1);
    // Nobody is asked about a change that was made for an earlier state of the scene.
    answers(json!({"sessions":[{"session":"g1"}]}), "res://main.tscn");
    let mut old = patch("Owner");
    old["expect"] = json!({"revision":3});
    let refused = studio.call("s", PATCH, old).await.error.unwrap();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(refused.outcome_known);
    let asked = studio.owner.asked.lock().unwrap();
    let starts = [
        r#"This changes something outside "res://main.tscn#Shelf", the part this task was given: Node "Owner" in "res://main.tscn"."#,
        r#"This changes something outside "res://main.tscn#Shelf", the part this task was given: Node "Shelf/Box" in "res://menu.tscn"."#,
        "Semwright cannot tell whether this stays inside",
        "Semwright cannot tell whether this stays inside",
    ];
    assert_eq!(asked.len(), starts.len());
    for ((question, _), start) in asked.iter().zip(starts) {
        assert!(question.starts_with(start), "{question}");
    }
}

#[tokio::test]
async fn the_owners_open_blender_is_not_a_way_around_the_part() {
    let open = Arc::new(OpenBlender::default());
    let studio = Studio::with(false, Blender::new(true), vec![open.clone()], vec![]).await;
    assert!(studio.part("attic", &["Attic"]).await.ok);
    let changes = [
        ("blender.object.transform", json!({"name":"Study Table"})),
        (
            "blender.material.assign",
            json!({"object":"Study Table","material":"Wood"}),
        ),
        (
            "blender.object.create",
            json!({"name":"Lamp","primitive":"cube"}),
        ),
    ];
    for (command, args) in &changes {
        let refused = studio.call("attic", command, args.clone()).await;
        assert_eq!(
            refused.error.unwrap().code,
            ErrorCode::PolicyDenied,
            "{command}"
        );
    }
    assert_eq!(studio.asked(), changes.len());
    assert!(
        studio
            .owner
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|(question, offer)| question
                .starts_with(r#"Semwright cannot tell whether this stays inside "Attic""#)
                && offer.is_none())
    );
    assert!(open.0.lock().unwrap().is_empty(), "nothing was changed");
    // Looking is free, and a session without a part changes it as before.
    let looked = studio.call("attic", "blender.object.list", json!({})).await;
    assert!(looked.ok, "{looked:?}");
    let (command, args) = &changes[1];
    let free = studio.call("free", command, args.clone()).await;
    assert!(free.ok, "{free:?}");
    assert_eq!(studio.asked(), changes.len());
    studio.broker.shutdown().await;
}

#[tokio::test]
async fn an_imported_tool_that_changes_something_asks_when_there_is_a_part() {
    const CHANGE: &str = "external.studio.move_object";
    const READ: &str = "external.studio.list_objects";
    let driver = Fixed::from(
        SourceKind::ExternalMcp,
        "studio",
        &[CHANGE],
        vec![(READ, json!({}))],
    );
    let studio = Studio::new(false, driver).await;
    for (app, place) in [("blender", "Attic"), ("godot", "res://main.tscn#Shelf")] {
        let part = json!({"app":app,"inside":[place]});
        let taken = studio.call(app, "permissions.part.use", part).await;
        assert!(taken.ok);
        assert!(!studio.call(app, CHANGE, json!({})).await.ok);
        assert!(studio.call(app, READ, json!({})).await.ok);
        let question = studio.owner.asked.lock().unwrap().pop().unwrap().0;
        assert!(
            question.starts_with("Semwright cannot tell whether this stays inside"),
            "{question}"
        );
    }
    assert!(studio.driver.ran.lock().unwrap().is_empty());
    assert!(studio.call("free", CHANGE, json!({})).await.ok);
    assert_eq!(studio.asked(), 0);
    studio.broker.shutdown().await;
}

/// The governed route works on a copy of the .blend and then puts the copy in its place.
#[tokio::test]
async fn a_governed_plan_asks_when_there_is_a_part() {
    const RUN: &str = "external.studio.run_code";
    let dir = tempfile::tempdir().unwrap();
    for folder in ["semwright-shadow", "semwright-frozen"] {
        std::fs::create_dir(dir.path().join(folder)).unwrap();
    }
    let grants = vec![FilesystemGrant {
        name: "work".into(),
        path: dir.path().to_owned(),
        read: true,
        write: true,
    }];
    let tool = Fixed::from(SourceKind::ExternalMcp, "studio", &[RUN], vec![]);
    let studio = Studio::with(false, tool, vec![Arc::new(Copies)], grants).await;
    let plan = json!({
        "typed":[],"opaque":[],"base_state":"b","replay_state":"r","fully_typed":true,"rounds":0
    });
    studio
        .broker
        .mount_provider(Fixed::new(
            "blender",
            &[],
            vec![("driver.blender.effect.plan", plan)],
        ))
        .await
        .unwrap();
    studio
        .broker
        .configure_governed(vec![
            serde_json::from_value(json!({
                "name":"blender","tool":RUN,"code_argument":"code","path_argument":"path",
                "root":"work","upstream_shadow_directory":"/shadow","document_suffix":".blend",
                "adapter":"driver.blender"
            }))
            .unwrap(),
        ])
        .unwrap();
    assert!(studio.part("attic", &["Attic"]).await.ok);
    let starts = r#"Semwright cannot tell whether this stays inside "Attic""#;
    let script = json!({"profile":"blender","document":"house.blend","code":"pass"});
    // The script can do anything to the copy, so running it asks, and so does adopting the copy.
    let declined = studio
        .call("attic", "governed.propose", script.clone())
        .await;
    assert!(!declined.ok);
    assert!(studio.driver.ran.lock().unwrap().is_empty());
    studio
        .owner
        .answers
        .lock()
        .unwrap()
        .push(ApprovalAnswer::Once);
    let proposed = studio.call("attic", "governed.propose", script).await;
    assert!(proposed.ok, "{proposed:?}");
    let plan = proposed.data.unwrap();
    let adopt = json!({"plan_id":plan["plan_id"],"plan_digest":plan["plan_digest"]});
    let declined = studio.call("attic", "governed.adopt", adopt).await;
    assert_eq!(declined.error.unwrap().code, ErrorCode::PolicyDenied);
    let asked = studio.owner.asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    assert!(
        asked
            .iter()
            .all(|(question, _)| question.starts_with(starts)),
        "{asked:?}"
    );
    assert!(asked[2].0.contains("house.blend"));
}

/// A profile without an adapter names no application, so its plans cannot be placed in a part:
/// running the code and adopting the copy both ask, whichever application the part is of.
#[tokio::test]
async fn a_governed_plan_without_an_adapter_asks_about_any_part() {
    const RUN: &str = "external.notes.run_script";
    let dir = tempfile::tempdir().unwrap();
    for folder in ["semwright-shadow", "semwright-frozen"] {
        std::fs::create_dir(dir.path().join(folder)).unwrap();
    }
    let grants = vec![FilesystemGrant {
        name: "work".into(),
        path: dir.path().to_owned(),
        read: true,
        write: true,
    }];
    let tool = Fixed::from(SourceKind::ExternalMcp, "notes", &[RUN], vec![]);
    let studio = Studio::with(false, tool, vec![Arc::new(Copies)], grants).await;
    studio
        .broker
        .configure_governed(vec![
            serde_json::from_value(json!({
                "name":"notes","tool":RUN,"code_argument":"script","path_argument":"file",
                "root":"work","upstream_shadow_directory":"/shadow","document_suffix":".txt"
            }))
            .unwrap(),
        ])
        .unwrap();
    let part = json!({"app":"godot","inside":["res://main.tscn#Shelf"]});
    assert!(studio.call("shelf", "permissions.part.use", part).await.ok);
    studio
        .owner
        .answers
        .lock()
        .unwrap()
        .push(ApprovalAnswer::Once);
    let script = json!({"profile":"notes","document":"todo.txt","code":"edit()"});
    let proposed = studio.call("shelf", "governed.propose", script).await;
    assert!(proposed.ok, "{proposed:?}");
    let plan = proposed.data.unwrap();
    let adopt = json!({"plan_id":plan["plan_id"],"plan_digest":plan["plan_digest"]});
    let declined = studio.call("shelf", "governed.adopt", adopt).await;
    assert_eq!(declined.error.unwrap().code, ErrorCode::PolicyDenied);
    let asked = studio.owner.asked.lock().unwrap();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|(question, _)| question
                .starts_with("Semwright cannot tell whether this stays inside")),
        "{asked:?}"
    );
    assert!(asked[1].0.contains("todo.txt"), "{asked:?}");
}
