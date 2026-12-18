#![cfg(target_os = "windows")]

use semwright_protocol::{Client, ServerMessage, write_frame};
use semwright_types::{ErrorCode, PROTOCOL_VERSION};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

const FAKE_SERVER_PATH: &str = "SEMWRIGHT_TEST_FAKE_BROKER_PIPE";
const IDLE_AUTHORITY: &str = "SEMWRIGHT_TEST_IDLE_BROKER_AUTHORITY";
const BROKER_HANDLE_ENV: &str = "SEMWRIGHT_BROKER_PROCESS_HANDLE";
const TEST_NAME: &str = "broker_bound_client_rejects_other_same_user_server";
const RECEIVED: &str = "FIXTURE_RECEIVED_CLIENT_BYTES";
const CLOSED: &str = "FIXTURE_CLOSED_WITHOUT_CLIENT_BYTES";

/// A client launched with a broker process handle sends nothing to a same-user
/// server that is not that process. Clients without a handle use the same-user,
/// same-session check instead, so the binding is what this test exercises.
#[tokio::test]
async fn broker_bound_client_rejects_other_same_user_server() {
    if std::env::var_os(IDLE_AUTHORITY).is_some() {
        // Stands in for the launcher-designated broker; it never serves the pipe.
        tokio::time::sleep(Duration::from_secs(30)).await;
        return;
    }
    if let Some(path) = std::env::var_os(FAKE_SERVER_PATH) {
        let mut server =
            semwright_platform_services::windows_pipe_server(&PathBuf::from(path), true).unwrap();
        tokio::time::timeout(Duration::from_secs(8), server.connect())
            .await
            .expect("fixture client did not connect")
            .expect("fixture pipe connection failed");
        let mut bytes = [0u8; 256];
        let observed = tokio::time::timeout(Duration::from_secs(8), server.read(&mut bytes))
            .await
            .expect("fixture read timed out");
        match observed {
            Ok(count) if count > 0 => {
                println!("{RECEIVED}");
                write_frame(
                    &mut server,
                    &ServerMessage::Welcome {
                        version: PROTOCOL_VERSION,
                        session: "00000000-0000-4000-8000-000000000001".to_owned(),
                        approval_questions: false,
                    },
                )
                .await
                .expect("fixture welcome failed");
            }
            Ok(_) => println!("{CLOSED}"),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::UnexpectedEof
                ) =>
            {
                println!("{CLOSED}");
            }
            Err(error) => panic!("fixture pipe read failed: {error}"),
        }
        return;
    }

    let pipe = PathBuf::from(format!(
        r"\\.\pipe\semwright-test-attestation-{}",
        uuid::Uuid::new_v4()
    ));
    let authority = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([TEST_NAME, "--exact", "--nocapture"])
        .env(IDLE_AUTHORITY, "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("authority process could not start");
    let authority_handle = authority
        .raw_handle()
        .expect("authority process handle unavailable");
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([TEST_NAME, "--exact", "--nocapture"])
        .env_remove(BROKER_HANDLE_ENV)
        .env(FAKE_SERVER_PATH, &pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .expect("fixture server process could not start");
    assert_ne!(child.id(), Some(std::process::id()));
    assert_ne!(child.id(), authority.id());
    // SAFETY: this test binary holds a single test, so no other thread reads or
    // writes the environment while the launcher handle is published.
    unsafe {
        std::env::set_var(
            BROKER_HANDLE_ENV,
            format!("{:x}", authority_handle as usize),
        );
    }

    let session = "00000000-0000-4000-8000-000000000002".to_owned();
    let connection = tokio::time::timeout(
        Duration::from_secs(10),
        Client::connect(&pipe, Some(session)),
    )
    .await
    .expect("client connection timed out");
    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("fixture server did not exit")
        .expect("fixture server output unavailable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "fixture failed: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains(CLOSED) && !stdout.contains(RECEIVED),
        "untrusted same-user server received client bytes: {stdout}\n{stderr}"
    );
    assert!(
        matches!(connection, Err(error) if error.code == ErrorCode::PermissionDenied),
        "client must reject an unattested server before sending its session"
    );
    drop(authority);
}
