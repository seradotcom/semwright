#![cfg(all(target_os = "linux", feature = "test-tools"))]

mod stop;

use semwright_backend_api::{Context, Provider};
use semwright_driver_host::{DriverProvider, HostStdinCustody};
use semwright_driver_sdk::{
    ApplicationMatch, DriverInterfaces, DriverMount, DriverResources, DriverToolMount, Manifest,
    SystemConfigMount, Transport,
};
use semwright_policy::FilesystemGrant;
use semwright_types::ErrorCode;
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};
use tokio_util::sync::CancellationToken;

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(
        std::fs::read(path).expect("read runtime-tool fixture"),
    ))
}

fn harden(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o500))
        .expect("harden runtime-tool fixture");
}

fn sandbox_helper() -> PathBuf {
    PathBuf::from(
        std::env::var_os("SEMWRIGHT_TEST_SANDBOX_HELPER")
            .expect("SEMWRIGHT_TEST_SANDBOX_HELPER must point to semwright-sandbox"),
    )
}

fn manifest(executable: PathBuf, tool_digest: String, protocol: u32) -> Manifest {
    Manifest {
        manifest_version: 1,
        protocol,
        id: "fixture".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        publisher: "semwright-tests".into(),
        executable: executable.clone(),
        sha256: digest(&executable),
        application: ApplicationMatch {
            desktop_id: Some("org.semwright.DriverFixture".into()),
            process_names: vec![],
            supported_versions: vec![],
        },
        transport: Transport::StdioV1,
        mounts: vec![
            DriverMount {
                root: "tool-workspace".into(),
                read_only: false,
                execute: false,
            },
            DriverMount {
                root: "other-workspace".into(),
                read_only: false,
                execute: false,
            },
        ],
        system_config: vec![],
        secrets: vec![],
        tools: vec![DriverToolMount {
            root: "fixture-tool-root".into(),
            name: "probe".into(),
            sha256: tool_digest,
            mounts: vec!["tool-workspace".into()],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            open_files: 128,
            processes: 16,
            cpu_seconds: 20,
            operation_cpu_seconds: 0,
            address_space_bytes: 512 * 1024 * 1024,
            file_size_bytes: 16 * 1024 * 1024,
        },
        request_timeout_ms: 5_000,
        interfaces: DriverInterfaces {
            dynamic_capabilities: true,
            cooperative_cancellation: true,
            events: true,
            progress: true,
            artifacts: true,
            health: true,
            native_refs: false,
            host_tools: true,
            pairing: false,
        },
    }
}

fn manifest_v7(executable: PathBuf, probe_digest: String, helper_digest: String) -> Manifest {
    let mut candidate = manifest(executable, probe_digest, 7);
    candidate.tools[0].dependencies = vec!["helper".into()];
    candidate.tools.push(DriverToolMount {
        root: "helper-tool-root".into(),
        name: "helper".into(),
        sha256: helper_digest,
        mounts: vec![],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    });
    candidate
}

fn manifest_v8(executable: PathBuf, probe_digest: String) -> Manifest {
    let mut candidate = manifest(executable, probe_digest, 8);
    candidate.system_config = vec![
        SystemConfigMount {
            root: "tool-config-root".into(),
            destination: "/etc/runtime-config".into(),
        },
        SystemConfigMount {
            root: "other-config-root".into(),
            destination: "/etc/other-config".into(),
        },
    ];
    candidate.tools[0].system_config = vec!["tool-config-root".into()];
    candidate
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v5_runtime_tool_is_host_mediated_and_mount_scoped() {
    assert!(Path::new("/usr/bin/bwrap").is_file());

    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(&driver_source, &driver).expect("copy driver fixture");
    std::fs::copy(&tool_source, &tool).expect("copy tool fixture");
    harden(&driver);
    harden(&tool);

    let allowed = tempfile::tempdir().expect("allowed tool workspace");
    let denied = tempfile::tempdir().expect("driver-only workspace");
    std::fs::write(allowed.path().join("allowed.txt"), b"allowed").unwrap();
    std::fs::write(denied.path().join("denied.txt"), b"denied").unwrap();

    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: tool.canonicalize().expect("canonical tool"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: allowed
                .path()
                .canonicalize()
                .expect("canonical allowed workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: denied
                .path()
                .canonicalize()
                .expect("canonical denied workspace"),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("harden driver state");
    let provider = DriverProvider::connect(
        manifest(driver, digest(&tool), 5),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v5 runtime-tool Driver Host");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_probe")
        .expect("fixture tool capability")
        .descriptor
        .clone();

    let output = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "linux-runtime-tool-cwd".into(),
            request_id: "linux-runtime-tool-cwd-allowed".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({"cwd_mount":"tool-workspace","cwd_relative":""}),
    )
    .await
    .expect("runtime tool should execute inside delegated Linux cwd");

    assert_eq!(output["exit_code"], 0);
    assert_eq!(
        output["read_ok"], false,
        "protocol-v5 Linux driver must not resolve a direct sealed-tool path: {output}"
    );
    assert_eq!(
        output["stdout"], "tool-ok|cwd=/workspace/tool-workspace",
        "Host-mediated Linux runtime tool must start at the logical delegated mount: {output}"
    );

    let error = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "linux-runtime-tool-cwd".into(),
            request_id: "linux-runtime-tool-cwd-denied".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({"cwd_mount":"other-workspace","cwd_relative":""}),
    )
    .await
    .expect_err("Linux runtime tool must not inherit an undeclared workspace mount");
    assert_eq!(error.code, ErrorCode::PolicyDenied);

    Provider::shutdown(provider.as_ref())
        .await
        .expect("runtime-tool Driver Host shutdown");
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v7_runtime_tool_paths_are_mount_and_dependency_scoped() {
    assert!(Path::new("/usr/bin/bwrap").is_file());

    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let probe_tool = binary_dir.path().join("probe-tool");
    let helper_tool = binary_dir.path().join("helper-tool");
    std::fs::copy(&driver_source, &driver).expect("copy driver fixture");
    std::fs::copy(&tool_source, &probe_tool).expect("copy probe fixture");
    std::fs::copy(&tool_source, &helper_tool).expect("copy helper fixture");
    harden(&driver);
    harden(&probe_tool);
    harden(&helper_tool);

    let allowed = tempfile::tempdir().expect("typed tool workspace");
    let denied = tempfile::tempdir().expect("undelegated tool workspace");
    std::fs::write(allowed.path().join("allowed.txt"), b"allowed").unwrap();
    std::fs::write(denied.path().join("denied.txt"), b"denied").unwrap();

    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: probe_tool.canonicalize().expect("canonical probe"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "helper-tool-root".into(),
            path: helper_tool.canonicalize().expect("canonical helper"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: allowed.path().canonicalize().expect("canonical workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: denied.path().canonicalize().expect("canonical denied"),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("harden driver state");
    let provider = DriverProvider::connect(
        manifest_v7(driver, digest(&probe_tool), digest(&helper_tool)),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v7 runtime-tool Driver Host");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_probe")
        .expect("fixture tool capability")
        .descriptor
        .clone();

    let call = |request_id: &str, args: serde_json::Value| {
        let provider = provider.clone();
        let probe = probe.clone();
        let context = Context {
            session: "linux-v7-runtime-tools".into(),
            request_id: request_id.into(),
            cancellation: CancellationToken::new(),
        };
        async move { Provider::execute(provider.as_ref(), &context, &probe, &args).await }
    };

    let output = call(
        "linux-v7-typed-success",
        serde_json::json!({
            "path_mount":"tool-workspace",
            "path_relative":"",
            "dependency":"helper"
        }),
    )
    .await
    .expect("typed Linux runtime-tool path/dependency should execute");
    assert_eq!(output["exit_code"], 0);
    assert_eq!(output["read_ok"], false);
    assert_eq!(output["stdout"], "tool-ok|path=allowed|dependency=tool-ok");

    let repeated = call(
        "linux-v7-typed-success-repeat",
        serde_json::json!({
            "path_mount":"tool-workspace",
            "path_relative":"",
            "dependency":"helper"
        }),
    )
    .await
    .expect("the same sealed dependency must be reusable with a fresh file offset");
    assert_eq!(repeated["exit_code"], 0);
    assert_eq!(
        repeated["stdout"],
        "tool-ok|path=allowed|dependency=tool-ok"
    );

    let mount_error = call(
        "linux-v7-typed-mount-denied",
        serde_json::json!({
            "path_mount":"other-workspace",
            "path_relative":""
        }),
    )
    .await
    .expect_err("typed path must not exceed the tool mount allowlist");
    assert_eq!(mount_error.code, ErrorCode::PolicyDenied);

    let dependency_error = call(
        "linux-v7-typed-dependency-denied",
        serde_json::json!({"dependency":"missing"}),
    )
    .await
    .expect_err("typed dependency must be explicitly declared for the primary tool");
    assert_eq!(dependency_error.code, ErrorCode::PolicyDenied);

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v7 runtime-tool Driver Host shutdown");
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v8_runtime_tool_receives_only_declared_system_config() {
    assert!(Path::new("/usr/bin/bwrap").is_file());

    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(&driver_source, &driver).expect("copy driver fixture");
    std::fs::copy(&tool_source, &tool).expect("copy tool fixture");
    harden(&driver);
    harden(&tool);

    let workspace = tempfile::tempdir().expect("tool workspace");
    let other_workspace = tempfile::tempdir().expect("other workspace");
    let configs = tempfile::tempdir().expect("system config sources");
    let allowed_config = configs.path().join("runtime-config");
    let other_config = configs.path().join("other-config");
    std::fs::write(&allowed_config, b"delegated-config").unwrap();
    std::fs::write(&other_config, b"driver-only-config").unwrap();

    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: tool.canonicalize().expect("canonical tool"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace
                .path()
                .canonicalize()
                .expect("canonical workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: other_workspace
                .path()
                .canonicalize()
                .expect("canonical other workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "tool-config-root".into(),
            path: allowed_config
                .canonicalize()
                .expect("canonical allowed config"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "other-config-root".into(),
            path: other_config.canonicalize().expect("canonical other config"),
            read: true,
            write: false,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("harden driver state");
    let provider = DriverProvider::connect(
        manifest_v8(driver, digest(&tool)),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v8 runtime-tool Driver Host");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_probe")
        .expect("fixture tool capability")
        .descriptor
        .clone();
    let call = |request_id: &str, mode: &str| {
        let provider = provider.clone();
        let probe = probe.clone();
        let context = Context {
            session: "linux-v8-system-config".into(),
            request_id: request_id.into(),
            cancellation: CancellationToken::new(),
        };
        let args = serde_json::json!({"system_config":mode});
        async move { Provider::execute(provider.as_ref(), &context, &probe, &args).await }
    };

    let allowed = call("linux-v8-config-allowed", "allowed")
        .await
        .expect("delegated system config must be readable");
    assert_eq!(allowed["exit_code"], 0);
    assert_eq!(allowed["stdout"], "tool-ok|system-config=delegated-config");

    let denied = call("linux-v8-config-not-delegated", "other")
        .await
        .expect("tool failure is returned as bounded execution output");
    assert_eq!(denied["exit_code"], 12);
    assert_eq!(
        denied["stdout"], "",
        "driver-only system config must not be inherited by the tool child"
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v8 runtime-tool Driver Host shutdown");
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v8_runtime_tool_sessions_are_provider_scoped_and_reaped() {
    assert!(Path::new("/usr/bin/bwrap").is_file());

    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(&driver_source, &driver).expect("copy driver fixture");
    std::fs::copy(&tool_source, &tool).expect("copy tool fixture");
    harden(&driver);
    harden(&tool);

    let workspace = tempfile::tempdir().expect("session workspace");
    let other_workspace = tempfile::tempdir().expect("unused workspace");
    let configs = tempfile::tempdir().expect("session system config sources");
    let allowed_config = configs.path().join("runtime-config");
    let other_config = configs.path().join("other-config");
    std::fs::write(&allowed_config, b"delegated-config").unwrap();
    std::fs::write(&other_config, b"driver-only-config").unwrap();
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: tool.canonicalize().expect("canonical tool"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace
                .path()
                .canonicalize()
                .expect("canonical workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: other_workspace
                .path()
                .canonicalize()
                .expect("canonical unused workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "tool-config-root".into(),
            path: allowed_config
                .canonicalize()
                .expect("canonical session config"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "other-config-root".into(),
            path: other_config
                .canonicalize()
                .expect("canonical other session config"),
            read: true,
            write: false,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("harden driver state");
    let provider = DriverProvider::connect(
        manifest_v8(driver, digest(&tool)),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v8 runtime-tool Driver Host");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let session_capability = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_session")
        .expect("fixture tool-session capability")
        .descriptor
        .clone();

    let run = |session: &str, request_id: &str, args: serde_json::Value| {
        let provider = provider.clone();
        let capability = session_capability.clone();
        let context = Context {
            session: session.into(),
            request_id: request_id.into(),
            cancellation: CancellationToken::new(),
        };
        async move { Provider::execute(provider.as_ref(), &context, &capability, &args).await }
    };

    let started_marker = workspace.path().join("started.marker");
    let finished_marker = workspace.path().join("finished.marker");
    let started = run(
        "session-a",
        "linux-tool-session-start",
        serde_json::json!({
            "action":"start",
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true,
            "session_config":"read"
        }),
    )
    .await
    .expect("start provider-scoped runtime-tool session");
    let session_id = started["session"].as_str().expect("session id").to_owned();
    assert_eq!(started["state"], "open");
    for _ in 0..40 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(started_marker.exists(), "persistent tool must start");

    // Tokio's default blocking-worker idle timeout is ten seconds. A persistent
    // native session must survive its launcher's retirement window before its
    // next frame, while retaining parent-death protection and owned cleanup.
    tokio::time::sleep(std::time::Duration::from_secs(12)).await;

    let frame = run(
        "session-b",
        "linux-tool-session-frame",
        serde_json::json!({
            "action":"request",
            "session":session_id,
            "payload":"provider-scope"
        }),
    )
    .await
    .expect("another driver session may use provider-scoped runtime session");
    assert_eq!(frame["state"], "frame");
    assert_eq!(frame["payload"], "delegated-config|provider-scope");

    let forged = run(
        "session-b",
        "linux-tool-session-forged",
        serde_json::json!({
            "action":"request",
            "session":"tool-session-forged",
            "payload":"denied"
        }),
    )
    .await
    .expect_err("forged provider session handle must fail closed");
    assert_eq!(forged.code, ErrorCode::NotFound);

    let closed = run(
        "session-b",
        "linux-tool-session-close",
        serde_json::json!({"action":"close","session":session_id}),
    )
    .await
    .expect("another driver session may close provider-scoped runtime session");
    assert_eq!(closed["state"], "closed");
    assert!(!finished_marker.exists());

    let _ = std::fs::remove_file(&started_marker);
    let second = run(
        "session-c",
        "linux-tool-session-shutdown-start",
        serde_json::json!({
            "action":"start",
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true
        }),
    )
    .await
    .expect("start persistent tool for provider shutdown");
    assert_eq!(second["state"], "open");
    for _ in 0..40 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(started_marker.exists(), "shutdown fixture must start");

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v8 runtime-tool Driver Host shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert!(
        !finished_marker.exists(),
        "provider shutdown must reap persistent runtime-tool session"
    );
}

/// What the person's stop does to applications that are open.
#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_stop_keeps_applications_open_and_limits_the_running_command() {
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-driver-fixture"), &driver).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-tool-fixture"), &tool).unwrap();
    harden(&driver);
    harden(&tool);
    let workspaces = tempfile::tempdir().unwrap();
    let config = workspaces.path().join("config");
    std::fs::write(&config, b"config").unwrap();
    let mut roots = vec![];
    for (name, write) in [("tool-workspace", true), ("other-workspace", true)] {
        let path = workspaces.path().join(name);
        std::fs::create_dir(&path).unwrap();
        roots.push((name, path, write));
    }
    roots.push(("fixture-tool-root", tool.clone(), false));
    roots.push(("tool-config-root", config.clone(), false));
    roots.push(("other-config-root", config, false));
    let roots = roots
        .into_iter()
        .map(|(name, path, write)| FilesystemGrant {
            name: name.into(),
            path: path.canonicalize().unwrap(),
            read: true,
            write,
        })
        .collect::<Vec<_>>();
    let state = tempfile::tempdir().unwrap();
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let provider = DriverProvider::connect(
        manifest_v8(driver, digest(&tool)),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v8 runtime-tool Driver Host");
    stop::keeps_applications_open(provider, &workspaces.path().join("tool-workspace")).await;
}

/// An application stays open for as long as a user session needs it: there is room for many, each
/// ends with the last user session that used it, and quiet time counts from the last request.
#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_runtime_tool_sessions_last_as_long_as_their_user_sessions() {
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-driver-fixture"), &driver).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-tool-fixture"), &tool).unwrap();
    harden(&driver);
    harden(&tool);
    let workspaces = tempfile::tempdir().unwrap();
    let config = workspaces.path().join("config");
    std::fs::write(&config, b"config").unwrap();
    let mut roots = vec![];
    for (name, write) in [("tool-workspace", true), ("other-workspace", true)] {
        let path = workspaces.path().join(name);
        std::fs::create_dir(&path).unwrap();
        roots.push((name, path, write));
    }
    roots.push(("fixture-tool-root", tool.clone(), false));
    roots.push(("tool-config-root", config.clone(), false));
    roots.push(("other-config-root", config, false));
    let roots = roots
        .into_iter()
        .map(|(name, path, write)| FilesystemGrant {
            name: name.into(),
            path: path.canonicalize().unwrap(),
            read: true,
            write,
        })
        .collect::<Vec<_>>();
    let state = tempfile::tempdir().unwrap();
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let provider = DriverProvider::connect(
        manifest_v8(driver, digest(&tool)),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v8 runtime-tool Driver Host");
    let descriptor = Provider::capabilities(provider.as_ref())
        .await
        .unwrap()
        .into_iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_session")
        .unwrap()
        .descriptor;
    let mut request = 0;
    let mut run = |session: &str, args: serde_json::Value| {
        request += 1;
        let (provider, descriptor) = (provider.clone(), descriptor.clone());
        let context = Context {
            session: session.into(),
            request_id: format!("linux-session-life-{request}"),
            cancellation: CancellationToken::new(),
        };
        async move { Provider::execute(provider.as_ref(), &context, &descriptor, &args).await }
    };
    let ask = |id: &str, payload: &str| serde_json::json!({"action":"request","session":id,"payload":payload});
    let say = |id: &str| ask(id, "hello");

    let mut open = vec![];
    for user in 0..16 {
        let started = run(
            &format!("user-{user}"),
            if user == 0 {
                serde_json::json!({"action":"start","cwd_mount":"tool-workspace","lifecycle_marker":true})
            } else {
                serde_json::json!({"action":"start"})
            },
        )
        .await
        .unwrap_or_else(|error| panic!("session {user}: {error:?}"));
        open.push(started["session"].as_str().unwrap().to_owned());
    }
    // The next one hears why, in words of the Host, and that nothing was started.
    let full = run("user-16", serde_json::json!({"action":"start"}))
        .await
        .unwrap_err();
    assert_eq!(full.code, ErrorCode::ResourceExhausted);
    assert!(
        full.message.starts_with("16 sessions already have"),
        "{full:?}"
    );
    assert!(full.outcome_known, "{full:?}");

    // Session 1 is also used by user 2, so it outlives user 1. Session 0 ends with user 0.
    run("user-2", say(&open[1])).await.expect("shared session");
    provider.end_user_session("user-0");
    provider.end_user_session("user-1");
    let mut ended = String::new();
    for _ in 0..80 {
        ended = run("user-2", serde_json::json!({"action":"ended"}))
            .await
            .unwrap()["session"]
            .as_str()
            .unwrap()
            .to_owned();
        if !ended.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(ended, open[0], "the driver hears which session is over");
    // Nobody stopped it: it could keep what was not saved before it ended.
    let finished = workspaces.path().join("tool-workspace/finished.marker");
    for _ in 0..80 {
        if finished.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(finished.exists(), "the application ends by itself");
    let gone = run("user-0", say(&open[0])).await.unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
    // A request that comes late from a user session that is over neither keeps an application open
    // nor starts one.
    for late in [say(&open[1]), serde_json::json!({"action":"start"})] {
        let refused = run("user-1", late).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::Cancelled, "{refused:?}");
    }
    assert!(!provider.has_open_application("user-1"));
    assert!(provider.has_open_application("user-2"));
    for id in &open[1..] {
        run("user-2", say(id)).await.expect("the others stay open");
    }

    // The manifest allows a request five seconds. One that needs longer ends alone.
    let slow = run("user-5", ask(&open[5], "slow")).await.unwrap_err();
    assert_eq!(slow.code, ErrorCode::Timeout, "{slow:?}");
    assert!(!slow.outcome_known);
    run("user-4", say(&open[4])).await.expect("still there");
    run("user-5", say(&open[5])).await.expect("still open");

    // An answer that is too large costs only the answer. A crash is told as what it is.
    let large = run("user-3", ask(&open[3], "answer-too-large"))
        .await
        .unwrap_err();
    assert_eq!(large.code, ErrorCode::ResourceExhausted);
    assert!(large.message.contains("stays open"), "{large:?}");
    run("user-3", say(&open[3])).await.expect("still open");
    let crash = run("user-3", ask(&open[3], "crash")).await.unwrap_err();
    assert_eq!(crash.code, ErrorCode::Unavailable);
    assert!(crash.message.contains("not saved are lost"), "{crash:?}");
    run("user-4", say(&open[4])).await.expect("only its own");

    // Its place is free again. This one ends after 1.5 seconds without a request, not in total.
    let brief = run(
        "user-16",
        serde_json::json!({"action":"start","lifetime_ms":1500}),
    )
    .await
    .expect("a free place");
    let brief = brief["session"].as_str().unwrap().to_owned();
    for _ in 0..5 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        run("user-16", say(&brief)).await.expect("still in use");
    }
    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    let quiet = run("user-16", say(&brief)).await.unwrap_err();
    assert_eq!(quiet.code, ErrorCode::NotFound);

    Provider::shutdown(provider.as_ref()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v6_runtime_tool_jobs_are_detached_session_bound_and_cancellable() {
    assert!(Path::new("/usr/bin/bwrap").is_file());

    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let driver = binary_dir.path().join("driver");
    let tool = binary_dir.path().join("tool");
    std::fs::copy(&driver_source, &driver).expect("copy driver fixture");
    std::fs::copy(&tool_source, &tool).expect("copy tool fixture");
    harden(&driver);
    harden(&tool);

    let workspace = tempfile::tempdir().expect("tool workspace");
    let other_workspace = tempfile::tempdir().expect("unused workspace");
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: tool.canonicalize().expect("canonical tool"),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace
                .path()
                .canonicalize()
                .expect("canonical tool workspace"),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: other_workspace
                .path()
                .canonicalize()
                .expect("canonical unused workspace"),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700))
        .expect("harden driver state");
    let provider = DriverProvider::connect(
        manifest(driver, digest(&tool), 6),
        state.path(),
        &sandbox_helper(),
        &roots,
        false,
    )
    .await
    .expect("Linux v6 runtime-tool Driver Host");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let job_capability = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.tool_job")
        .expect("fixture tool-job capability")
        .descriptor
        .clone();

    let run = |session: &str, request_id: &str, args: serde_json::Value| {
        let provider = provider.clone();
        let capability = job_capability.clone();
        let context = Context {
            session: session.into(),
            request_id: request_id.into(),
            cancellation: CancellationToken::new(),
        };
        async move { Provider::execute(provider.as_ref(), &context, &capability, &args).await }
    };

    let started = run(
        "session-a",
        "linux-tool-job-start",
        serde_json::json!({"action":"start","sleep_ms":250}),
    )
    .await
    .expect("start detached runtime-tool job");
    let job = started["job"].as_str().expect("job id").to_owned();
    assert_eq!(started["state"], "running");

    let cross_session = run(
        "session-b",
        "linux-tool-job-cross-session",
        serde_json::json!({"action":"status","job":job}),
    )
    .await
    .expect_err("another driver session must not observe the detached job");
    assert_eq!(cross_session.code, ErrorCode::PolicyDenied);

    let mut succeeded = None;
    for attempt in 0..40u32 {
        let status = run(
            "session-a",
            &format!("linux-tool-job-status-{attempt}"),
            serde_json::json!({"action":"status","job":job}),
        )
        .await
        .expect("poll detached runtime-tool job");
        match status["state"].as_str() {
            Some("succeeded") => {
                succeeded = Some(status);
                break;
            }
            Some("running" | "cancelling") => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => panic!("unexpected detached job state: {other:?}"),
        }
    }
    let succeeded = succeeded.expect("detached job should reach success");
    assert_eq!(succeeded["exit_code"], 0);
    assert_eq!(succeeded["stdout"], "tool-ok");

    let collected = run(
        "session-a",
        "linux-tool-job-collected",
        serde_json::json!({"action":"status","job":job}),
    )
    .await
    .expect_err("terminal job result is collected exactly once");
    assert_eq!(collected.code, ErrorCode::NotFound);

    let started = run(
        "session-a",
        "linux-tool-job-cancel-start",
        serde_json::json!({"action":"start","sleep_ms":5000}),
    )
    .await
    .expect("start cancellable runtime-tool job");
    let cancel_job = started["job"].as_str().expect("cancel job id").to_owned();
    let cancelled = run(
        "session-a",
        "linux-tool-job-cancel",
        serde_json::json!({"action":"cancel","job":cancel_job}),
    )
    .await
    .expect("request detached job cancellation");
    assert!(matches!(
        cancelled["state"].as_str(),
        Some("cancelling" | "cancelled")
    ));

    let mut terminal_cancelled = false;
    for attempt in 0..40u32 {
        let status = run(
            "session-a",
            &format!("linux-tool-job-cancel-status-{attempt}"),
            serde_json::json!({"action":"status","job":cancel_job}),
        )
        .await
        .expect("poll cancelled detached runtime-tool job");
        match status["state"].as_str() {
            Some("cancelled") => {
                terminal_cancelled = true;
                break;
            }
            Some("running" | "cancelling") => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => panic!("unexpected cancelled job state: {other:?}"),
        }
    }
    assert!(terminal_cancelled, "detached job should become cancelled");

    let started_marker = workspace.path().join("started.marker");
    let finished_marker = workspace.path().join("finished.marker");
    let _shutdown_job = run(
        "session-a",
        "linux-tool-job-shutdown-start",
        serde_json::json!({
            "action":"start",
            "sleep_ms":1000,
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true
        }),
    )
    .await
    .expect("start job that must be killed by provider shutdown");
    for _ in 0..40 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        started_marker.exists(),
        "detached tool must start before provider shutdown"
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("runtime-tool job Driver Host shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert!(
        !finished_marker.exists(),
        "provider shutdown must reap a detached runtime-tool child"
    );
}

struct StderrHostFixture {
    provider: std::sync::Arc<DriverProvider>,
    capability: semwright_types::CommandDescriptor,
    workspace: tempfile::TempDir,
    _binary_dir: tempfile::TempDir,
    _other_workspace: tempfile::TempDir,
    _state: tempfile::TempDir,
}

impl StderrHostFixture {
    async fn connect() -> Self {
        Self::connect_with_custody(None).await
    }

    async fn connect_with_custody(custody: Option<HostStdinCustody>) -> Self {
        Self::connect_with(custody, None).await
    }

    async fn connect_with(
        custody: Option<HostStdinCustody>,
        workload: Option<DriverResources>,
    ) -> Self {
        assert!(Path::new("/usr/bin/bwrap").is_file());
        let binary_dir = tempfile::tempdir().unwrap();
        let driver = binary_dir.path().join("driver");
        let tool = binary_dir.path().join("tool");
        std::fs::copy(env!("CARGO_BIN_EXE_semwright-driver-fixture"), &driver).unwrap();
        std::fs::copy(env!("CARGO_BIN_EXE_semwright-tool-fixture"), &tool).unwrap();
        harden(&driver);
        harden(&tool);
        let workspace = tempfile::tempdir().unwrap();
        let other_workspace = tempfile::tempdir().unwrap();
        let roots = vec![
            FilesystemGrant {
                name: "fixture-tool-root".into(),
                path: tool.canonicalize().unwrap(),
                read: true,
                write: false,
            },
            FilesystemGrant {
                name: "tool-workspace".into(),
                path: workspace.path().canonicalize().unwrap(),
                read: true,
                write: true,
            },
            FilesystemGrant {
                name: "other-workspace".into(),
                path: other_workspace.path().canonicalize().unwrap(),
                read: true,
                write: true,
            },
        ];
        let state = tempfile::tempdir().unwrap();
        std::fs::set_permissions(state.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut manifest = manifest(driver, digest(&tool), 7);
        manifest.tools[0].resources = workload;
        let provider = DriverProvider::connect_with_gpu_and_stdin_custody(
            manifest,
            state.path(),
            &sandbox_helper(),
            &roots,
            false,
            false,
            custody,
        )
        .await
        .expect("real Linux Host for stderr regression");
        let capability = Provider::capabilities(provider.as_ref())
            .await
            .unwrap()
            .into_iter()
            .find(|capability| capability.descriptor.name == "driver.fixture.tool_job")
            .unwrap()
            .descriptor;
        Self {
            provider,
            capability,
            workspace,
            _binary_dir: binary_dir,
            _other_workspace: other_workspace,
            _state: state,
        }
    }

    async fn run(&self, args: serde_json::Value) -> semwright_types::Result<serde_json::Value> {
        Provider::execute(
            self.provider.as_ref(),
            &Context {
                session: "stderr-regression".into(),
                request_id: semwright_types::unique_id(),
                cancellation: CancellationToken::new(),
            },
            &self.capability,
            &args,
        )
        .await
    }

    async fn start(&self, case: &str, typed: bool) -> String {
        let started = self
            .run(serde_json::json!({
                "action": if typed { "start_stdin_custody" } else { "start" },
                "sleep_ms": 100,
                "stderr_case": case,
                "cwd_mount": "tool-workspace",
            }))
            .await
            .unwrap();
        assert_eq!(started["state"], "running");
        started["job"].as_str().unwrap().to_owned()
    }

    async fn terminal(&self, job: &str) -> serde_json::Value {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let state = self
                    .run(serde_json::json!({"action":"status","job":job}))
                    .await
                    .unwrap();
                match state["state"].as_str() {
                    Some("running" | "cancelling") => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    _ => return state,
                }
            }
        })
        .await
        .expect("runtime-tool terminal result within the test bound")
    }

    async fn ready(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !self.workspace.path().join("stderr.ready").is_file() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("real runtime tool wrote stderr before termination");
    }

    async fn shutdown(&self) {
        Provider::shutdown(self.provider.as_ref()).await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_v7_runtime_tool_workload_reserves_without_writing_more() {
    let workload = DriverResources {
        open_files: 128,
        processes: 16,
        cpu_seconds: 3_600,
        operation_cpu_seconds: 0,
        address_space_bytes: 256 * 1024 * 1024 * 1024,
        file_size_bytes: 2 * 1024 * 1024 * 1024,
    };
    // The driver's own 512 MiB still bounds what the tool can write.
    for (workload, expected) in [
        (None, "reserve=0 small=1 large=0"),
        (Some(workload), "reserve=1 small=1 large=0"),
    ] {
        let fixture = StderrHostFixture::connect_with(None, workload).await;
        let job = fixture.start("memory", false).await;
        let terminal = fixture.terminal(&job).await;
        assert_eq!(terminal["state"], "succeeded", "{terminal}");
        assert_eq!(terminal["stderr"], expected);
        fixture.shutdown().await;
    }
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_runtime_tool_stderr_exit2_is_real_separate_and_collected_once() {
    let (custody, mut captured) = HostStdinCustody::channel_for_tool("probe", 1).unwrap();
    let fixture = StderrHostFixture::connect_with_custody(Some(custody)).await;
    for typed in [false, true] {
        let job = fixture.start("exit2", typed).await;
        let terminal = fixture.terminal(&job).await;
        // Runtime-tool completion is distinct from the child exit code.
        assert_eq!(terminal["state"], "succeeded");
        assert_eq!(terminal["exit_code"], 2);
        assert_eq!(terminal["stdout"], "fixture-stdout");
        assert_eq!(terminal["stderr"], "fixture diagnostic\0stderr\n");
        if typed {
            let record = tokio::time::timeout(std::time::Duration::from_secs(5), captured.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record.job_id(), job);
            assert_eq!(record.session_id(), "stderr-regression");
            assert_eq!(record.original_stdin(), b"semwright-custody-v7\0payload\n");
            let child =
                tokio::time::timeout(std::time::Duration::from_secs(5), record.completed_child())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(child.exit_code(), 2);
            assert_eq!(child.stdout_bytes(), b"fixture-stdout".len());
            assert_eq!(
                child.stdout_sha256(),
                hex::encode(Sha256::digest(b"fixture-stdout"))
            );
            assert_eq!(child.stderr_bytes(), b"fixture diagnostic\0stderr\n".len());
        }
        let collected = fixture
            .run(serde_json::json!({"action":"status","job":job}))
            .await
            .unwrap_err();
        assert_eq!(collected.code, ErrorCode::NotFound);
    }
    fixture.shutdown().await;
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_runtime_tool_stderr_limit_is_exact_and_overflow_is_uncertain() {
    let fixture = StderrHostFixture::connect().await;
    let exact = fixture.start("exact_limit", true).await;
    let terminal = fixture.terminal(&exact).await;
    assert_eq!(terminal["state"], "succeeded");
    assert_eq!(terminal["exit_code"], 0);
    assert_eq!(terminal["stdout"], "fixture-stdout");
    assert!(terminal.get("stderr").is_none());
    assert_eq!(terminal["stderr_bytes"], 256 * 1024);
    assert_eq!(
        terminal["stderr_sha256"],
        hex::encode(Sha256::digest(vec![1u8; 256 * 1024]))
    );

    let overflow = fixture.start("overflow", true).await;
    let terminal = fixture.terminal(&overflow).await;
    assert_eq!(terminal["state"], "failed");
    assert_eq!(terminal["error_code"], "ResourceExhausted");
    assert_eq!(terminal["outcome_known"], false);
    assert!(terminal.get("stdout").is_none());
    assert!(terminal.get("stderr").is_none());
    // The terminal reply and lack of published bytes do not attest reaping.
    // An immediate absence of the fixture's delayed marker is not an oracle.

    // One real launch mutates its granted workspace before overflowing stdout.
    // The original effect prevents a known-failure classification from hiding it.
    let effect = fixture.workspace.path().join("stdout.effect");
    assert!(!effect.exists());
    let stdout_overflow = fixture.start("stdout_overflow", true).await;
    let terminal = fixture.terminal(&stdout_overflow).await;
    assert_eq!(
        std::fs::read(&effect).unwrap(),
        b"effect before stdout overflow\n"
    );
    assert_eq!(terminal["state"], "failed");
    assert_eq!(terminal["error_code"], "ResourceExhausted");
    assert_eq!(terminal["outcome_known"], false);
    assert!(terminal.get("stdout").is_none());
    assert!(terminal.get("stderr").is_none());
    assert!(terminal.get("stderr_bytes").is_none());
    let collected = fixture
        .run(serde_json::json!({"action":"status","job":stdout_overflow}))
        .await
        .unwrap_err();
    assert_eq!(collected.code, ErrorCode::NotFound);

    // ASCII 101 stays within the stderr channel limit but its exact JSON
    // representation exceeds MAX_FRAME. The Host must reject that reply,
    // retain uncertainty, collect the failure once, and remain usable.
    let frame_overflow = fixture.start("frame_overflow", true).await;
    let terminal = fixture.terminal(&frame_overflow).await;
    assert_eq!(terminal["state"], "failed");
    assert_eq!(terminal["error_code"], "ResourceExhausted");
    assert_eq!(terminal["outcome_known"], false);
    assert!(terminal.get("stdout").is_none());
    assert!(terminal.get("stderr").is_none());
    assert!(terminal.get("stderr_bytes").is_none());
    let collected = fixture
        .run(serde_json::json!({"action":"status","job":frame_overflow}))
        .await
        .unwrap_err();
    assert_eq!(collected.code, ErrorCode::NotFound);
    let next_job = fixture.start("exit2", true).await;
    let next = fixture.terminal(&next_job).await;
    assert_eq!(next["state"], "succeeded");
    assert_eq!(next["exit_code"], 2);
    assert_eq!(next["stdout"], "fixture-stdout");
    assert_eq!(next["stderr"], "fixture diagnostic\0stderr\n");
    fixture.shutdown().await;
}

#[tokio::test]
#[ignore = "requires real Bubblewrap + Landlock support"]
async fn linux_runtime_tool_stderr_cancel_and_deadline_do_not_publish_partial_output() {
    let fixture = StderrHostFixture::connect().await;
    let cancel_job = fixture.start("hold", true).await;
    fixture.ready().await;
    let cancelled = fixture
        .run(serde_json::json!({"action":"cancel","job":cancel_job}))
        .await
        .unwrap();
    let terminal = match cancelled["state"].as_str() {
        Some("cancelled") => cancelled,
        Some("cancelling") => fixture.terminal(&cancel_job).await,
        other => panic!("unexpected cancellation state: {other:?}"),
    };
    assert_eq!(terminal["state"], "cancelled");
    assert!(terminal.get("stdout").is_none());
    assert!(terminal.get("stderr").is_none());
    // The terminal reply and lack of published bytes do not attest reaping.
    // An immediate absence of the fixture's delayed marker is not an oracle.
    std::fs::remove_file(fixture.workspace.path().join("stderr.ready")).unwrap();

    let deadline_job = fixture.start("deadline", true).await;
    fixture.ready().await;
    let terminal = fixture.terminal(&deadline_job).await;
    assert_eq!(terminal["state"], "failed");
    assert_eq!(terminal["error_code"], "Timeout");
    assert_eq!(terminal["outcome_known"], false);
    assert!(terminal.get("stdout").is_none());
    assert!(terminal.get("stderr").is_none());
    // The terminal reply and lack of published bytes do not attest reaping.
    // An immediate absence of the fixture's delayed marker is not an oracle.
    fixture.shutdown().await;
}
