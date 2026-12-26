//! What the person's stop does to open applications; run by the Linux and the Windows host tests.
use semwright_backend_api::{Context, Provider};
use semwright_driver_host::DriverProvider;
use semwright_types::{CommandDescriptor, ErrorCode, Result};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

struct Client {
    provider: Arc<DriverProvider>,
    command: CommandDescriptor,
}

impl Client {
    async fn run(&self, user: &str, args: Value, stop: &CancellationToken) -> Result<Value> {
        let context = Context {
            session: user.into(),
            request_id: semwright_types::unique_id(),
            cancellation: stop.child_token(),
        };
        self.provider.execute(&context, &self.command, &args).await
    }
    async fn open(&self, user: &str) -> String {
        let args = json!({"action":"start","cwd_mount":"tool-workspace"});
        let opened = self.run(user, args, &CancellationToken::new()).await;
        opened.unwrap()["session"].as_str().unwrap().to_owned()
    }
    async fn ask(&self, user: &str, session: &str, payload: &str) -> Result<String> {
        let args = json!({"action":"request","session":session,"payload":payload});
        self.run(user, args, &CancellationToken::new())
            .await
            .map(|answer| answer["payload"].as_str().unwrap().to_owned())
    }
    /// End the chat of `user` in the middle of a minute of work, with the person's stop before or
    /// after that.
    async fn leaves_at_work(
        &self,
        user: &str,
        written: impl Fn() -> u64,
        stopped_first: Option<bool>,
    ) -> Instant {
        let session = self.open(user).await;
        let before = written();
        let stop = CancellationToken::new();
        let args = json!({"action":"request","session":session,"payload":"work:600"});
        let (_, left) = tokio::join!(self.run(user, args, &stop), async {
            while written() == before {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stop.cancel();
            if stopped_first == Some(true) {
                self.provider.stop_user_session(user);
            }
            self.provider.end_user_session(user);
            if stopped_first == Some(false) {
                self.provider.stop_ending_applications();
            }
            Instant::now()
        });
        left
    }
}

/// Idle applications keep their unsaved change, a short command finishes, a long one is closed at
/// the limit with what it was writing, and the same session goes on.
pub async fn keeps_applications_open(provider: Arc<DriverProvider>, workspace: &Path) {
    let command = Provider::capabilities(provider.as_ref())
        .await
        .unwrap()
        .into_iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_session")
        .unwrap()
        .descriptor;
    let client = Client { provider, command };
    let log = workspace.join("work.log");
    let written = || std::fs::metadata(&log).map_or(0, |file| file.len());

    let idle = client.open("quiet-chat").await;
    let busy = client.open("busy-chat").await;
    for (user, session) in [("quiet-chat", &idle), ("busy-chat", &busy)] {
        client.ask(user, session, "change:kept").await.unwrap();
    }
    // 1.5 seconds of work ends in time; 60 seconds does not.
    for (payload, finishes) in [("work:15", true), ("work:600", false)] {
        let before = written();
        let stop = CancellationToken::new();
        let args = json!({"action":"request","session":busy,"payload":payload});
        let (answer, stopped) = tokio::join!(client.run("busy-chat", args, &stop), async {
            while written() == before {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // What the broker does for every session when the person presses stop.
            stop.cancel();
            for user in ["quiet-chat", "busy-chat"] {
                client.provider.stop_user_session(user);
            }
            Instant::now()
        });
        assert!(answer.is_err(), "the stopped request has no result");
        assert!(stopped.elapsed() < Duration::from_secs(1), "{payload}");
        if finishes {
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(written(), before + 15);
            let kept = client.ask("busy-chat", &busy, "unsaved").await.unwrap();
            assert_eq!(kept, "kept");
            continue;
        }
        tokio::time::sleep_until(stopped + Duration::from_secs(8)).await;
        assert!(client.provider.has_open_application("busy-chat"));
        tokio::time::sleep_until(stopped + Duration::from_secs(12)).await;
        assert!(!client.provider.has_open_application("busy-chat"));
        let end = written();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(written(), end, "nothing is written after the limit");
        assert!(end < before + 600);
    }
    // A chat that ends, before the stop or after it, gives the stopped command no more time. Neither
    // does one whose driver is closed.
    for (user, stopped_first) in [("gone-chat", Some(true)), ("left-chat", Some(false))] {
        let stopped = client.leaves_at_work(user, &written, stopped_first).await;
        tokio::time::sleep_until(stopped + Duration::from_secs(12)).await;
        let end = written();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(written(), end, "{user}: nothing is written after the limit");
    }
    let kept = client.ask("quiet-chat", &idle, "unsaved").await.unwrap();
    assert_eq!(kept, "kept");
    let closed = client.ask("busy-chat", &busy, "unsaved").await.unwrap_err();
    assert_eq!(closed.code, ErrorCode::NotFound, "{closed:?}");
    let again = client.open("busy-chat").await;
    client.ask("busy-chat", &again, "hello").await.unwrap();
    client.leaves_at_work("last-chat", &written, None).await;
    Provider::shutdown(client.provider.as_ref()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let end = written();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(written(), end, "nothing is written without a driver");
}
