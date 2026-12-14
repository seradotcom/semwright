#![cfg(target_os = "windows")]

use semwright_protocol::{Client, ClientMessage, ServerMessage, read_frame, write_frame};
use semwright_types::{ErrorCode, PROTOCOL_VERSION};
use std::{path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::NamedPipeClient,
    process::Child,
};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, HANDLE},
    Storage::FileSystem::SYNCHRONIZE,
    System::Threading::{GetCurrentProcess, GetProcessId, PROCESS_QUERY_LIMITED_INFORMATION},
};

const FAKE_PIPE: &str = "SEMWRIGHT_TEST_ANCHOR_FAKE_PIPE";
const CLOSED: &str = "ANCHOR_FIXTURE_CLOSED_WITHOUT_BYTES";
const RECEIVED: &str = "ANCHOR_FIXTURE_RECEIVED_BYTES";
const HANDOFF_ROLE: &str = "SEMWRIGHT_TEST_HANDLE_HANDOFF_ROLE";
const HANDOFF_PIPE: &str = "SEMWRIGHT_TEST_HANDLE_HANDOFF_PIPE";
const HANDOFF_PID: &str = "SEMWRIGHT_TEST_HANDLE_HANDOFF_PID";
const HANDLE_ENV: &str = "SEMWRIGHT_BROKER_PROCESS_HANDLE";
const HANDLE_TEST: &str = "duplicated_broker_handle_reaches_client_and_rejects_fake";
const HANDLE_OK: &str = "HANDOFF_PROCESS_HANDLE_VALID";
const CLIENT_ACCEPTED: &str = "HANDOFF_CLIENT_ACCEPTED";
const CLIENT_DENIED: &str = "HANDOFF_CLIENT_DENIED";

#[tokio::test]
async fn endpoint_reservation_releases_on_drop() {
    let pipe = format!(
        r"\\.\pipe\semwright-test-reservation-{}",
        uuid::Uuid::new_v4()
    );
    let reservation = semwright_daemon::server::reserve_windows_endpoint(Path::new(&pipe)).unwrap();
    assert!(semwright_daemon::server::reserve_windows_endpoint(Path::new(&pipe)).is_err());
    drop(reservation);
    let replacement = semwright_daemon::server::reserve_windows_endpoint(Path::new(&pipe)).unwrap();
    drop(replacement);
}

#[tokio::test]
async fn endpoint_reservation_survives_early_client_disconnect() {
    let temp = tempfile::tempdir().unwrap();
    let pipe = format!(
        r"\\.\pipe\semwright-test-reservation-{}",
        uuid::Uuid::new_v4()
    );
    let reservation = semwright_daemon::server::reserve_windows_endpoint(Path::new(&pipe)).unwrap();
    let early = semwright_platform_services::windows_pipe_client(Path::new(&pipe))
        .expect("reserved endpoint must expose the early connection case");
    drop(early);

    let broker = semwright_core::Broker::new(
        semwright_policy::Policy::new(semwright_policy::PolicyConfig::default()).unwrap(),
        Vec::new(),
        semwright_core::audit::Audit::open(&temp.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(semwright_core::NoApprover),
        None,
        serde_json::json!({"test": "early-disconnect"}),
        true,
    )
    .unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let _cancel = stop.clone().drop_guard();
    let task = tokio::spawn(semwright_daemon::server::serve_reserved_windows_endpoint(
        reservation,
        broker,
        None,
        stop.clone(),
        semwright_daemon::server::DEFAULT_MAX_SESSIONS,
    ));
    let mut client = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match semwright_platform_services::windows_pipe_client(Path::new(&pipe)) {
                Ok(client) => break client,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("broker did not accept a client after early disconnect");
    write_frame(
        &mut client,
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
            session: None,
        },
    )
    .await
    .expect("normal client hello failed");
    let reply = tokio::time::timeout(
        Duration::from_secs(8),
        read_frame::<_, ServerMessage>(&mut client),
    )
    .await
    .expect("normal client welcome timed out")
    .expect("normal client welcome failed");
    assert!(matches!(
        reply,
        ServerMessage::Welcome {
            version: PROTOCOL_VERSION,
            ..
        }
    ));
    drop(client);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("server did not stop")
        .unwrap()
        .expect("server failed after the early disconnect");
}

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

async fn spawned_client_with_broker_handle(
    pipe: &str,
    broker: &Child,
    fake: bool,
) -> std::process::Output {
    let expected_pid = broker.id().expect("broker must be live");
    let mut client = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([HANDLE_TEST, "--exact", "--nocapture"])
        .env(
            HANDOFF_ROLE,
            if fake { "fake-client" } else { "real-client" },
        )
        .env(HANDOFF_PIPE, pipe)
        .env(HANDOFF_PID, expected_pid.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("client process did not start");
    let broker_handle = broker.raw_handle().expect("broker handle unavailable");
    let client_handle = client.raw_handle().expect("client handle unavailable");
    let mut remote: HANDLE = std::ptr::null_mut();
    // SAFETY: both process handles belong to this parent and stay live for the call;
    // remote is written into the client handle table, with query/wait rights only.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            broker_handle.cast(),
            client_handle.cast(),
            &mut remote,
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
            0,
            0,
        )
    };
    assert_ne!(duplicated, 0, "broker process handle duplication failed");
    let mut bootstrap = client.stdin.take().expect("client bootstrap unavailable");
    bootstrap
        .write_all(format!("{:x}\n", remote as usize).as_bytes())
        .await
        .expect("client bootstrap write failed");
    bootstrap.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), client.wait_with_output())
        .await
        .expect("client process did not exit")
        .expect("client output unavailable")
}

#[tokio::test]
async fn duplicated_broker_handle_reaches_client_and_rejects_fake() {
    let role = std::env::var(HANDOFF_ROLE).unwrap_or_default();
    if role == "fake-server" {
        let pipe = std::env::var_os(HANDOFF_PIPE).unwrap();
        let mut server =
            semwright_platform_services::windows_pipe_server(Path::new(&pipe), true).unwrap();
        tokio::time::timeout(Duration::from_secs(25), server.connect())
            .await
            .expect("fake connection timed out")
            .unwrap();
        let mut byte = [0u8; 1];
        match tokio::time::timeout(Duration::from_secs(10), server.read(&mut byte))
            .await
            .unwrap()
        {
            Ok(count) if count > 0 => {
                println!("{RECEIVED}");
                write_frame(
                    &mut server,
                    &ServerMessage::Welcome {
                        version: PROTOCOL_VERSION,
                        session: "00000000-0000-4000-8000-000000000001".into(),
                        approval_questions: false,
                    },
                )
                .await
                .unwrap();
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
                println!("{CLOSED}")
            }
            Err(error) => panic!("fake pipe read failed: {error}"),
        }
        return;
    }
    if role == "real-client" || role == "fake-client" {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        let mut bootstrap = BufReader::new(tokio::io::stdin());
        let mut value = String::new();
        bootstrap.read_line(&mut value).await.unwrap();
        let raw = usize::from_str_radix(value.trim(), 16).unwrap() as HANDLE;
        let expected_pid: u32 = std::env::var(HANDOFF_PID).unwrap().parse().unwrap();
        // SAFETY: the parent duplicated a process handle into this process and supplied
        // its value on this fixture's private bootstrap pipe; this call only queries it.
        let pid = unsafe { GetProcessId(raw) };
        assert_ne!(pid, 0, "transferred handle is not a queryable process");
        assert_eq!(
            pid, expected_pid,
            "transferred handle is for another process"
        );
        // SAFETY: after successful query, the child takes sole ownership of the handle
        // that the parent explicitly duplicated into this child process.
        let authority = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        println!("{HANDLE_OK}");
        // SAFETY: Windows process environment updates are safe; this fixture has its
        // own process and the handle is kept alive until after the connection attempt.
        unsafe {
            std::env::set_var(
                HANDLE_ENV,
                format!("{:x}", authority.as_raw_handle() as usize),
            )
        };
        let pipe = std::env::var_os(HANDOFF_PIPE).unwrap();
        let session =
            (role == "fake-client").then(|| "00000000-0000-4000-8000-000000000002".to_owned());
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            Client::connect(Path::new(&pipe), session),
        )
        .await
        .expect("client connection timed out");
        match result {
            Ok(_) => println!("{CLIENT_ACCEPTED}"),
            Err(error) if error.code == ErrorCode::PermissionDenied => println!("{CLIENT_DENIED}"),
            Err(error) => panic!("unexpected client error: {error}"),
        }
        drop(authority);
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("data");
    semwright_platform_services::private_data_directory(&root).unwrap();
    let daemon_pipe = format!(r"\\.\pipe\semwright-test-handoff-{}", uuid::Uuid::new_v4());
    let mut daemon = tokio::process::Command::new(env!("CARGO_BIN_EXE_semwrightd"))
        .args(["--fake", "--socket", &daemon_pipe])
        .env("SEMWRIGHT_DATA_DIR", &root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let ready = connect_to_spawned_broker(Path::new(&daemon_pipe), &mut daemon)
        .await
        .unwrap();
    drop(ready);
    let positive = spawned_client_with_broker_handle(&daemon_pipe, &daemon, false).await;
    let positive_stdout = String::from_utf8_lossy(&positive.stdout);
    let positive_stderr = String::from_utf8_lossy(&positive.stderr);
    assert!(
        positive.status.success(),
        "real client fixture failed: {positive_stdout}\n{positive_stderr}"
    );
    assert!(positive_stdout.contains(HANDLE_OK) && positive_stdout.contains(CLIENT_ACCEPTED));
    println!("HANDOFF_REAL_BROKER_CLIENT_ACCEPTED");

    let fake_pipe = format!(
        r"\\.\pipe\semwright-test-handoff-fake-{}",
        uuid::Uuid::new_v4()
    );
    let fake = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([HANDLE_TEST, "--exact", "--nocapture"])
        .env(HANDOFF_ROLE, "fake-server")
        .env(HANDOFF_PIPE, &fake_pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let negative = spawned_client_with_broker_handle(&fake_pipe, &daemon, true).await;
    let fake_output = tokio::time::timeout(Duration::from_secs(15), fake.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    let client_stdout = String::from_utf8_lossy(&negative.stdout);
    let client_stderr = String::from_utf8_lossy(&negative.stderr);
    let fake_stdout = String::from_utf8_lossy(&fake_output.stdout);
    let fake_stderr = String::from_utf8_lossy(&fake_output.stderr);
    assert!(
        negative.status.success(),
        "fake client fixture failed: {client_stdout}\n{client_stderr}"
    );
    assert!(
        fake_output.status.success(),
        "fake server fixture failed: {fake_stdout}\n{fake_stderr}"
    );
    assert!(
        client_stdout.contains(HANDLE_OK),
        "client did not receive the broker handle"
    );
    assert!(
        fake_stdout.contains(CLOSED) && !fake_stdout.contains(RECEIVED),
        "fake received client bytes: {fake_stdout}"
    );
    assert!(
        client_stdout.contains(CLIENT_DENIED),
        "fake client was not denied: {client_stdout}"
    );
    daemon.kill().await.unwrap();
    daemon.wait().await.unwrap();
}
