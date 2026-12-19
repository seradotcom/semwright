#![cfg(unix)]

use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn missing_broker_endpoint_is_actionable_in_json_cli() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("private-broker.sock");
    let ticket = directory.path().join("client.session");
    let output = Command::new(env!("CARGO_BIN_EXE_semwright"))
        .args(["--json", "--socket"])
        .arg(&socket)
        .arg("--session-file")
        .arg(&ticket)
        .arg("doctor")
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let result: Value = serde_json::from_str(&stdout).unwrap();
    println!("missing broker CLI result: {result}");
    assert_eq!(output.status.code(), Some(5), "{result}");
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "Unavailable");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.to_ascii_lowercase().contains("broker"), "{message}");
    assert!(message.to_ascii_lowercase().contains("config"), "{message}");
    assert!(!message.contains(socket.to_str().unwrap()));
    assert_eq!(result["error"]["outcome_known"], true);
}

#[test]
fn missing_broker_endpoint_is_actionable_in_human_cli() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("private-broker.sock");
    let ticket = directory.path().join("client.session");
    let output = Command::new(env!("CARGO_BIN_EXE_semwright"))
        .arg("--socket")
        .arg(&socket)
        .arg("--session-file")
        .arg(&ticket)
        .arg("doctor")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(5), "{stderr}");
    assert!(output.stdout.is_empty());
    assert!(stderr.contains("Unavailable"), "{stderr}");
    assert!(stderr.to_ascii_lowercase().contains("broker"), "{stderr}");
    assert!(stderr.to_ascii_lowercase().contains("config"), "{stderr}");
    assert!(!stderr.contains(socket.to_str().unwrap()));
    println!("missing broker human diagnostic: {stderr}");
}
