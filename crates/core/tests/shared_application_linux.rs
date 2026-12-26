//! An application that two sessions share, with the real Driver Host and sandbox.
#![cfg(target_os = "linux")]
use semwright_backend_api::{Context, Provider};
use semwright_core::{Broker, NoApprover, audit::Audit};
use semwright_driver_host::DriverProvider;
use semwright_policy::{FilesystemGrant, Policy, PolicyConfig};
use semwright_types::{Result, unique_id};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

fn required(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("{name} is required"))
        .into()
}

/// A private copy of a fixture built with `semwright-driver-host --features test-tools`.
fn fixture(name: &str, directory: &Path) -> (PathBuf, String) {
    let copy = directory.join(name);
    std::fs::copy(required("SEMWRIGHT_TEST_FIXTURES").join(name), &copy).unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o500)).unwrap();
    let digest = hex::encode(Sha256::digest(std::fs::read(&copy).unwrap()));
    (copy.canonicalize().unwrap(), digest)
}

async fn call(provider: &DriverProvider, user: &str, args: Value) -> Result<Value> {
    let command = provider.capabilities().await?;
    let command = command
        .into_iter()
        .find(|command| command.descriptor.name == "driver.fixture.tool_session")
        .unwrap();
    let context = Context {
        session: user.into(),
        request_id: unique_id(),
        cancellation: CancellationToken::new(),
    };
    provider.execute(&context, &command.descriptor, &args).await
}

/// One session ends while the other has a command running: that is not a stop, so the command has
/// no limit of 10 seconds and the application keeps what is not saved.
#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support and the built driver fixtures"]
async fn ending_one_session_leaves_the_running_command_of_the_other() {
    let directory = tempfile::tempdir().unwrap();
    let (driver, driver_digest) = fixture("semwright-driver-fixture", directory.path());
    let (tool, tool_digest) = fixture("semwright-tool-fixture", directory.path());
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let manifest = json!({
        "manifest_version":1,
        "protocol":8,
        "id":"fixture",
        "version":env!("CARGO_PKG_VERSION"),
        "publisher":"semwright-tests",
        "executable":driver,
        "sha256":driver_digest,
        "application":{"desktop_id":"org.semwright.DriverFixture"},
        "transport":"stdio_v1",
        "mounts":[{"root":"tool-workspace","read_only":false}],
        "tools":[{
            "root":"tool","name":"probe","sha256":tool_digest,"mounts":["tool-workspace"]
        }],
        "request_timeout_ms":5000,
        "interfaces":{
            "dynamic_capabilities":true,"cooperative_cancellation":true,"events":true,
            "progress":true,"artifacts":true,"health":true,"host_tools":true
        }
    });
    let grant = |name: &str, path: &Path, write| FilesystemGrant {
        name: name.into(),
        path: path.canonicalize().unwrap(),
        read: true,
        write,
    };
    let provider = DriverProvider::connect(
        serde_json::from_value(manifest).unwrap(),
        state.path(),
        &required("SEMWRIGHT_TEST_SANDBOX_HELPER"),
        &[
            grant("tool-workspace", workspace.path(), true),
            grant("tool", &tool, false),
        ],
        false,
    )
    .await
    .unwrap();
    let broker = Broker::new(
        Policy::new(PolicyConfig::default()).unwrap(),
        vec![],
        Audit::open(&directory.path().join("audit"), 65536, 2).unwrap(),
        Arc::new(NoApprover),
        None,
        json!({}),
        false,
    )
    .unwrap();
    broker
        .mount_driver_provider(provider.clone())
        .await
        .unwrap();

    let start = json!({"action":"start","cwd_mount":"tool-workspace"});
    let opened = call(&provider, "leaves", start).await.unwrap();
    let ask =
        |payload: &str| json!({"action":"request","session":opened["session"],"payload":payload});
    call(&provider, "stays", ask("change:kept")).await.unwrap();
    // 13 seconds of work, one step every 100 ms. The fixture itself waits only 2 seconds for it.
    let log = workspace.path().join("work.log");
    let written = || std::fs::metadata(&log).map_or(0, |file| file.len());
    let (_, ()) = tokio::join!(call(&provider, "stays", ask("work:130")), async {
        while written() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        broker.revoke_session("leaves");
    });
    for _ in 0..200 {
        if written() == 130 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(written(), 130, "the command of the other session finishes");
    assert!(!provider.has_open_application("leaves"));
    let kept = call(&provider, "stays", ask("unsaved")).await.unwrap();
    assert_eq!(kept["payload"], "kept");
    broker.shutdown().await;
}
