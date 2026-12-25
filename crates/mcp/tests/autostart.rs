//! A client that starts the broker learns why it did not start.
#![cfg(target_os = "linux")]

use rmcp::{
    ServiceExt,
    model::{CallToolRequestParams, ClientConfig},
};
use std::{os::unix::fs::PermissionsExt, path::Path, process::Stdio};

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn a_broker_that_refuses_its_configuration_says_why_to_the_client() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (programs, runtime) = (base.join("programs"), base.join("runtime"));
    for folder in [&programs, &runtime] {
        std::fs::create_dir(folder).unwrap();
        std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700)).unwrap();
    }
    // The real server beside programs that answer as an installed Semwright with a configuration
    // that the broker refuses.
    let server = programs.join("semwright-mcp");
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-mcp"), &server).unwrap();
    let report = serde_json::json!({
        "next": {"broker": [programs.join("semwrightd"), "--config", base.join("daemon.toml")]}
    });
    script(&programs.join("semwright"), &format!("echo '{report}'"));
    let starts = base.join("starts");
    script(
        &programs.join("semwrightd"),
        &format!(
            "echo >> '{}'\necho 'PolicyDenied: Filesystem grant \"work\" reaches \"game\"' >&2\nexit 1",
            starts.display()
        ),
    );
    let mut child = tokio::process::Command::new(&server)
        .arg("--start-broker")
        .env_clear()
        .env("HOME", &base)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let client = ClientConfig::default().serve(transport).await.unwrap();
    // The second question comes too soon for another start and gets the same answer.
    for _ in 0..2 {
        let answer = client
            .call_tool(CallToolRequestParams::new("semwright_doctor"))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(message.contains("The broker did not start"), "{message}");
        assert!(
            message.contains("grant \"work\" reaches \"game\""),
            "{message}"
        );
        let log = runtime.join("semwright/broker-autostart.log");
        assert!(message.ends_with(log.to_str().unwrap()), "{message}");
    }
    assert_eq!(std::fs::read_to_string(starts).unwrap().lines().count(), 1);
}
