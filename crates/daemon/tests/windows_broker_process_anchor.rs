#![cfg(target_os = "windows")]

use semwright_protocol::{ClientMessage, ServerMessage, read_frame, write_frame};
use semwright_types::PROTOCOL_VERSION;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, net::windows::named_pipe::NamedPipeClient, process::Child};

const FAKE_PIPE: &str = "SEMWRIGHT_TEST_ANCHOR_FAKE_PIPE";
const CLOSED: &str = "ANCHOR_FIXTURE_CLOSED_WITHOUT_BYTES";
const RECEIVED: &str = "ANCHOR_FIXTURE_RECEIVED_BYTES";

// Diagnostic only: the caller is the process that directly created and retained
// the trusted broker. This does not establish trust in an arbitrary PID or image.
async fn connect_to_spawned_broker(
    path: &Path,
    broker: &mut Child,
) -> Result<NamedPipeClient, String> {
    let expected_pid = broker.id().ok_or("broker process ID unavailable")?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let stream = loop {
        if let Some(status) = broker.try_wait().map_err(|error| error.to_string())? {
            return Err(format!("broker exited before connection: {status}"));
        }
        match semwright_platform_services::windows_pipe_client(path) {
            Ok(stream) => break stream,
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(format!("pipe connection failed: {error}"));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(30)).await,
        }
    };
    let peer = semwright_platform_services::validate_windows_client_peer(&stream)
        .map_err(|error| error.to_string())?;
    if peer != expected_pid {
        return Err("connected pipe belongs to a different process".into());
    }
    if broker
        .try_wait()
        .map_err(|error| error.to_string())?
        .is_some()
    {
        return Err("broker exited during peer validation".into());
    }
    Ok(stream)
}

#[tokio::test]
async fn spawned_broker_anchor_accepts_real_daemon_and_rejects_fake_peer() {
    if let Some(path) = std::env::var_os(FAKE_PIPE) {
        let mut server = semwright_platform_services::windows_pipe_server(Path::new(&path), true)
            .expect("fake pipe creation failed");
        tokio::time::timeout(Duration::from_secs(25), server.connect())
            .await
            .expect("fake pipe connection timed out")
            .expect("fake pipe connection failed");
        let mut byte = [0u8; 1];
        let result = tokio::time::timeout(Duration::from_secs(10), server.read(&mut byte))
            .await
            .expect("fake pipe read timed out");
        match result {
            Ok(count) if count > 0 => println!("{RECEIVED}"),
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
            Err(error) => panic!("fake pipe read failed: {error}"),
        }
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data");
    semwright_platform_services::private_data_directory(&root).unwrap();
    let daemon_pipe = format!(r"\\.\pipe\semwright-test-anchor-{}", uuid::Uuid::new_v4());
    let log_path = temp.path().join("daemon.stderr");
    let log_file = std::fs::File::create(&log_path).unwrap();
    let mut daemon = tokio::process::Command::new(env!("CARGO_BIN_EXE_semwrightd"))
        .args(["--fake", "--socket", &daemon_pipe])
        .env("SEMWRIGHT_DATA_DIR", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .kill_on_drop(true)
        .spawn()
        .expect("real daemon did not start");
    let mut stream = connect_to_spawned_broker(Path::new(&daemon_pipe), &mut daemon)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "real broker anchor failed: {error}; daemon stderr: {}",
                std::fs::read_to_string(&log_path).unwrap_or_default()
            )
        });
    write_frame(
        &mut stream,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
            session: None,
        },
    )
    .await
    .expect("real broker hello failed");
    let reply = tokio::time::timeout(
        Duration::from_secs(10),
        read_frame::<_, ServerMessage>(&mut stream),
    )
    .await
    .expect("real broker welcome timed out")
    .unwrap_or_else(|error| {
        panic!(
            "real broker welcome failed: {error}; daemon stderr: {}",
            std::fs::read_to_string(&log_path).unwrap_or_default()
        )
    });
    assert!(matches!(
        reply,
        ServerMessage::Welcome {
            version: PROTOCOL_VERSION,
            ..
        }
    ));
    println!("ANCHOR_REAL_BROKER_WELCOME");
    drop(stream);

    let fake_pipe = format!(
        r"\\.\pipe\semwright-test-anchor-fake-{}",
        uuid::Uuid::new_v4()
    );
    let fake = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "spawned_broker_anchor_accepts_real_daemon_and_rejects_fake_peer",
            "--exact",
            "--nocapture",
        ])
        .env(FAKE_PIPE, &fake_pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("fake peer process did not start");
    assert_ne!(fake.id(), daemon.id());
    let rejected = connect_to_spawned_broker(Path::new(&fake_pipe), &mut daemon).await;
    assert!(
        matches!(rejected, Err(ref error) if error == "connected pipe belongs to a different process"),
        "different same-user server must be rejected by the process anchor"
    );
    let fake_output = tokio::time::timeout(Duration::from_secs(10), fake.wait_with_output())
        .await
        .expect("fake peer did not exit")
        .expect("fake peer output unavailable");
    let stdout = String::from_utf8_lossy(&fake_output.stdout);
    let stderr = String::from_utf8_lossy(&fake_output.stderr);
    assert!(
        fake_output.status.success(),
        "fake fixture failed: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains(CLOSED) && !stdout.contains(RECEIVED),
        "fake peer received bytes: {stdout}"
    );
    println!("ANCHOR_FAKE_BROKER_REJECTED_WITHOUT_BYTES");
    assert!(
        daemon.try_wait().unwrap().is_none(),
        "broker must remain live during rejection"
    );
    daemon.kill().await.unwrap();
    daemon.wait().await.unwrap();
    assert!(
        connect_to_spawned_broker(Path::new(&daemon_pipe), &mut daemon)
            .await
            .is_err(),
        "a terminated broker cannot remain an authority"
    );
    println!("ANCHOR_TERMINATED_BROKER_REJECTED");
}
