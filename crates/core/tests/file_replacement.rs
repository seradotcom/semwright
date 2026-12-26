//! Writing over a file that is already there is a different decision from creating one: it is
//! asked about whatever the global policy says of ordinary changes, unless the same session
//! wrote that file and nobody changed it since.
use async_trait::async_trait;
use semwright_backends::{artifact::ArtifactHandoff, filesystem::Filesystem};
use semwright_core::{Approval, ApprovalAnswer, Approver, Broker, audit::Audit};
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig, Profile, ProjectPolicy};
use semwright_types::{Envelope, ErrorCode, ExecuteRequest, Result, Risk, unique_id};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

type WhileAsking = Box<dyn Fn() + Send + Sync>;

/// Answers every question the same way and keeps what it was asked.
struct Operator {
    answer: ApprovalAnswer,
    asked: Mutex<Vec<Approval>>,
    while_asking: Mutex<Option<WhileAsking>>,
}
#[async_trait]
impl Approver for Operator {
    async fn approve(&self, approval: Approval, _: CancellationToken) -> Result<ApprovalAnswer> {
        self.asked.lock().unwrap().push(approval);
        if let Some(action) = self.while_asking.lock().unwrap().take() {
            action();
        }
        Ok(self.answer)
    }
}

struct Fixture {
    broker: Arc<Broker>,
    operator: Arc<Operator>,
    work: PathBuf,
    session: String,
    dir: tempfile::TempDir,
}
impl Fixture {
    fn new(answer: ApprovalAnswer, readable: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // Roots are pinned by their real path: the temporary folder may sit behind a link.
        let base = std::fs::canonicalize(dir.path()).unwrap();
        #[cfg(windows)]
        let base = PathBuf::from(base.to_str().unwrap().trim_start_matches(r"\\?\"));
        let work = base.join("work");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("theirs.txt"), "their work").unwrap();
        let config = PolicyConfig {
            profile: Profile::Desktop,
            confirm_mutations: false,
            filesystem: vec![FilesystemGrant {
                name: "work".into(),
                path: work.clone(),
                read: readable,
                write: true,
            }],
            ..Default::default()
        };
        let operator = Arc::new(Operator {
            answer,
            asked: Mutex::default(),
            while_asking: Mutex::default(),
        });
        let broker = Broker::new(
            Policy::new(config.clone()).unwrap(),
            vec![
                Arc::new(Filesystem::new(&config.filesystem).unwrap()),
                Arc::new(ArtifactHandoff::new(&config.filesystem).unwrap()),
            ],
            Audit::open(&dir.path().join("audit"), 65536, 2).unwrap(),
            operator.clone(),
            None,
            json!({"fixture":true}),
            true,
        )
        .unwrap();
        Self {
            broker,
            operator,
            work,
            session: unique_id(),
            dir,
        }
    }
    async fn run(&self, session: &str, command: &str, args: Value, dry_run: bool) -> Envelope {
        self.broker
            .clone()
            .execute(
                session.into(),
                unique_id(),
                ExecuteRequest {
                    command: command.into(),
                    args,
                    dry_run,
                    backend: None,
                },
                CancellationToken::new(),
            )
            .await
    }
    async fn call(&self, command: &str, args: Value) -> Envelope {
        self.run(&self.session, command, args, false).await
    }
    async fn write(&self, path: &str, text: &str) -> Envelope {
        self.call(
            "filesystem.write",
            json!({"root":"work","path":path,"text":text}),
        )
        .await
    }
    fn text(&self, path: &str) -> String {
        std::fs::read_to_string(self.work.join(path)).unwrap()
    }
    fn asked(&self) -> usize {
        self.operator.asked.lock().unwrap().len()
    }
}
fn code(envelope: Envelope) -> ErrorCode {
    envelope.error.expect("the request should fail").code
}

#[tokio::test]
async fn a_declined_replacement_leaves_the_file_as_it_was() {
    let f = Fixture::new(ApprovalAnswer::Declined, true);
    // A new file is an ordinary change, and the session may keep working on its own file.
    assert!(f.write("mine.txt", "draft").await.ok);
    assert!(f.write("mine.txt", "final").await.ok);
    assert_eq!((f.text("mine.txt").as_str(), f.asked()), ("final", 0));

    assert_eq!(
        code(f.write("theirs.txt", "gone").await),
        ErrorCode::PolicyDenied
    );
    let copy = json!({"source_root":"work","source_path":"mine.txt",
        "destination_root":"work","destination_path":"theirs.txt"});
    assert_eq!(
        code(f.call("artifact.handoff", copy.clone()).await),
        ErrorCode::PolicyDenied
    );
    assert_eq!(f.text("theirs.txt"), "their work");
    assert_eq!(f.asked(), 2);
    for question in f.operator.asked.lock().unwrap().iter() {
        assert_eq!(question.risk, Risk::Destructive);
        assert!(
            question
                .summary
                .starts_with("This replaces a file that already exists."),
            "{}",
            question.summary
        );
        assert!(question.summary.contains("theirs.txt"));
        assert!(question.grant_offer.is_none() && question.remember.is_none());
    }

    // The same write from inside a job is the same question.
    let job = f
        .call(
            "jobs.start",
            json!({"request":{"command":"filesystem.write",
                "args":{"root":"work","path":"theirs.txt","text":"gone"}}}),
        )
        .await;
    assert!(job.ok, "{job:?}");
    let id = job.data.unwrap()["job"]["id"].clone();
    for _ in 0..200 {
        let state = f.call("jobs.get", json!({"job_id":id})).await.data.unwrap();
        if !["queued", "running"].contains(&state["job"]["state"].as_str().unwrap()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        (f.text("theirs.txt").as_str(), f.asked()),
        ("their work", 3)
    );

    // What one session wrote is somebody else's file for another one.
    let other = f
        .run(
            "another-session",
            "filesystem.write",
            json!({"root":"work","path":"mine.txt","text":"gone"}),
            false,
        )
        .await;
    assert_eq!(code(other), ErrorCode::PolicyDenied);
    assert_eq!((f.text("mine.txt").as_str(), f.asked()), ("final", 4));

    // Nobody can set the broker's own argument, and asking for no replacement still refuses.
    let forged = json!({"root":"work","path":"theirs.txt","text":"gone","_replace":"unread"});
    assert!(!f.call("filesystem.write", forged).await.ok);
    let mut new_only = copy;
    new_only["overwrite"] = json!(false);
    assert_eq!(
        code(f.call("artifact.handoff", new_only).await),
        ErrorCode::Conflict
    );
    assert_eq!(
        (f.text("theirs.txt").as_str(), f.asked()),
        ("their work", 4)
    );
}

#[tokio::test]
async fn an_approved_replacement_covers_only_the_contents_that_were_there() {
    let f = Fixture::new(ApprovalAnswer::Once, true);
    assert!(f.write("theirs.txt", "agreed").await.ok);
    assert_eq!((f.text("theirs.txt").as_str(), f.asked()), ("agreed", 1));
    // The session wrote what is there now, so it goes on without another question.
    assert!(f.write("theirs.txt", "agreed again").await.ok);
    assert_eq!(f.asked(), 1);

    // Somebody saves while the question is open: their file wins.
    std::fs::write(f.work.join("theirs.txt"), "newer work").unwrap();
    let path = f.work.join("theirs.txt");
    *f.operator.while_asking.lock().unwrap() = Some(Box::new(move || {
        std::fs::write(&path, "saved meanwhile").unwrap();
    }));
    assert_eq!(
        code(f.write("theirs.txt", "stale").await),
        ErrorCode::Conflict
    );
    assert_eq!(
        (f.text("theirs.txt").as_str(), f.asked()),
        ("saved meanwhile", 2)
    );
}

#[tokio::test]
async fn a_folder_that_cannot_be_read_refuses_and_then_asks() {
    let f = Fixture::new(ApprovalAnswer::Once, false);
    assert_eq!(
        code(f.write("theirs.txt", "gone").await),
        ErrorCode::Conflict
    );
    assert_eq!(
        (f.text("theirs.txt").as_str(), f.asked()),
        ("their work", 0)
    );
    assert!(f.write("theirs.txt", "agreed").await.ok);
    assert_eq!((f.text("theirs.txt").as_str(), f.asked()), ("agreed", 1));
    // Nobody can notice a change there, so the owner is told before answering.
    let asked = f.operator.asked.lock().unwrap();
    assert!(
        asked[0]
            .summary
            .contains("changes saved there before you answer will be lost too"),
        "{}",
        asked[0].summary
    );
}

#[tokio::test]
async fn a_file_too_large_to_compare_is_refused_without_a_question() {
    let f = Fixture::new(ApprovalAnswer::Once, true);
    let path = f.work.join("theirs.txt");
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    assert_eq!(
        code(f.write("theirs.txt", "gone").await),
        ErrorCode::Conflict
    );
    assert_eq!(f.asked(), 0);
    assert_eq!(file.metadata().unwrap().len(), 64 * 1024 * 1024 + 1);
}

#[tokio::test]
async fn a_dry_run_and_a_permissions_check_say_that_it_will_ask() {
    let f = Fixture::new(ApprovalAnswer::Declined, true);
    let args = |path: &str| json!({"root":"work","path":path,"text":"x"});
    for (path, asks) in [("theirs.txt", true), ("new.txt", false)] {
        let dry = f
            .run(&f.session, "filesystem.write", args(path), true)
            .await;
        assert_eq!(dry.data.unwrap()["requires_confirmation"], asks, "{path}");
    }
    let check = f
        .call(
            "permissions.check",
            json!({"steps":[
                {"command":"filesystem.write","args":args("new.txt")},
                {"command":"filesystem.write","args":args("theirs.txt")},
            ]}),
        )
        .await;
    assert!(check.ok, "{check:?}");
    let check = check.data.unwrap();
    assert_eq!(check["allowed"], json!([0]));
    assert_eq!(check["needed"], json!([1]));
    assert_eq!(
        (f.text("theirs.txt").as_str(), f.asked()),
        ("their work", 0)
    );
    assert!(!f.work.join("new.txt").exists());
}

#[tokio::test]
async fn a_project_asks_once_and_says_that_the_file_will_be_lost() {
    let f = Fixture::new(ApprovalAnswer::Once, true);
    let permissions = f.dir.path().join("permissions");
    f.broker.configure_project_policies(&permissions).unwrap();
    let projects = f.broker.projects().unwrap();
    let policy = ProjectPolicy::start_working(
        "demo",
        "Demo",
        f.work.to_str().unwrap(),
        Vec::<String>::new(),
    )
    .unwrap();
    projects.confirm(&policy).unwrap();
    projects.bind(&f.session, "demo", None).unwrap();
    let written = f.write("theirs.txt", "agreed").await;
    assert!(written.ok, "{written:?}");
    assert_eq!((f.text("theirs.txt").as_str(), f.asked()), ("agreed", 1));
    let asked = f.operator.asked.lock().unwrap();
    assert_eq!(asked[0].risk, Risk::Destructive);
    assert!(asked[0].summary.starts_with("This replaces a file"));
    assert!(!asked[0].summary.contains("before you answer"));
}
