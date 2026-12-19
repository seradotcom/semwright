//! Real Unix IPC: abandoned one-shot clients must not exhaust the session limit, and
//! connected clients must never be evicted to make room.
#![cfg(unix)]
use semwright_backends::fake::FakeDesktop;
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_daemon::server::{MIN_MAX_SESSIONS, serve_with_limit};
use semwright_policy::{Policy, PolicyConfig};
use semwright_protocol::Client;
use semwright_types::{ErrorCode, ExecuteRequest, unique_id};
use serde_json::json;
use std::{path::Path, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Connection teardown is observed by the server asynchronously; allow it to settle.
async fn connect_when_admitted(socket: &Path) -> Client {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match Client::connect(socket, None).await {
            Ok(client) => return client,
            Err(error)
                if error.code == ErrorCode::ResourceExhausted
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("unexpected handshake failure: {error:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_shot_clients_do_not_exhaust_sessions_and_live_clients_are_kept() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = directory.path().join("runtime");
    semwright_protocol::private_directory(&runtime).unwrap();
    let socket = runtime.join("broker.sock");
    let broker = Broker::new(
        Policy::new(PolicyConfig::default()).unwrap(),
        vec![Arc::new(FakeDesktop::new())],
        Audit::open(&directory.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(NoApprover),
        None,
        json!({"test":"session-limit"}),
        true,
    )
    .unwrap();
    let stop = CancellationToken::new();
    let _stop_on_drop = stop.clone().drop_guard();
    let daemon = tokio::spawn({
        let socket = socket.clone();
        let stop = stop.clone();
        async move { serve_with_limit(&socket, broker, stop, MIN_MAX_SESSIONS).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !socket.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // Three times the limit of one-shot clients, each running a command and disconnecting.
    let mut first = None;
    for _ in 0..MIN_MAX_SESSIONS * 3 {
        let mut client = connect_when_admitted(&socket).await;
        let envelope = client
            .execute(
                unique_id(),
                ExecuteRequest {
                    command: "doctor".into(),
                    args: json!({}),
                    dry_run: false,
                    backend: None,
                },
            )
            .await
            .unwrap();
        assert!(envelope.ok, "{envelope:?}");
        first.get_or_insert(client.session.clone());
    }
    let first = first.unwrap();

    // Hold every slot with a live connection: no further client is admitted.
    let mut held = Vec::new();
    for _ in 0..MIN_MAX_SESSIONS {
        held.push(connect_when_admitted(&socket).await);
    }
    let error = match Client::connect(&socket, None).await {
        Ok(_) => panic!("a connected session was evicted"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::ResourceExhausted);
    assert!(
        error.message.contains(&format!(
            "{MIN_MAX_SESSIONS} sessions have a connected client"
        )),
        "{}",
        error.message
    );
    for client in &held {
        assert!(!error.message.contains(client.session.as_str()));
    }
    // A held session can still be resumed on a second connection.
    let resumed = Client::connect(&socket, Some(held[0].session.clone()))
        .await
        .unwrap();
    assert_eq!(resumed.session, held[0].session);
    // The earliest abandoned session was reclaimed and cannot be resumed.
    assert_eq!(
        Client::connect(&socket, Some(first))
            .await
            .err()
            .map(|error| error.code),
        Some(ErrorCode::StaleReference)
    );

    drop(resumed);
    drop(held);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), daemon)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
