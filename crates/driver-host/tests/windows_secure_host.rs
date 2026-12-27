#![cfg(target_os = "windows")]

mod stop;

use semwright_backend_api::{Context, Provider};
use semwright_driver_host::DriverProvider;
use semwright_driver_sdk::{
    ApplicationMatch, DriverInterfaces, DriverMount, DriverResources, DriverSecretMount,
    DriverToolMount, Manifest, SystemConfigMount, Transport,
};
use semwright_policy::FilesystemGrant;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_util::sync::CancellationToken;

fn digest(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).expect("read fixture")))
}

fn harden_fixture(path: &Path) {
    let user = std::env::var("USERNAME").expect("Windows USERNAME");
    let principal = match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
        _ => user,
    };
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/inheritance:r")
        .arg("/grant:r")
        .arg(format!("{principal}:(F)"))
        .status()
        .expect("run icacls");
    assert!(status.success(), "fixture DACL hardening must succeed");
}

const EXTERNAL_ENDPOINTS: [&str; 2] = ["1.1.1.1:443", "1.0.0.1:443"];

async fn driver_network_probe(
    provider: &DriverProvider,
    address: &str,
    host_path: &Path,
    request_id: &str,
) -> (bool, bool) {
    let capabilities = Provider::capabilities(provider)
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.network_probe")
        .expect("fixture network probe capability")
        .descriptor
        .clone();
    let context = Context {
        session: "windows-network-authority".into(),
        request_id: request_id.into(),
        cancellation: CancellationToken::new(),
    };
    let args = serde_json::json!({
        "address": address,
        "host_path": host_path.to_string_lossy(),
    });
    let output = Provider::execute(provider, &context, &probe, &args)
        .await
        .unwrap_or_else(|error| panic!("execute fixture network probe {request_id}: {error:?}"));
    let reachable = output["reachable"].as_bool().expect("reachable bool");
    let host_visible = output["host_visible"].as_bool().expect("host_visible bool");
    let error_code = output["error_code"].as_i64().expect("error_code integer");
    eprintln!(
        "driver network probe {request_id} address={address} reachable={reachable} error_code={error_code} host_visible={host_visible}"
    );
    (reachable, host_visible)
}

async fn driver_can_reach_external(
    provider: &DriverProvider,
    host_path: &Path,
    prefix: &str,
) -> bool {
    for (index, endpoint) in EXTERNAL_ENDPOINTS.iter().enumerate() {
        let (reachable, host_visible) =
            driver_network_probe(provider, endpoint, host_path, &format!("{prefix}-{index}")).await;
        assert!(
            !host_visible,
            "network authority must not grant host filesystem visibility"
        );
        if reachable {
            return true;
        }
    }
    false
}

fn manifest(executable: PathBuf) -> Manifest {
    Manifest {
        manifest_version: 1,
        protocol: 2,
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
        mounts: vec![],
        system_config: vec![],
        secrets: vec![],
        tools: vec![],
        network: false,
        nvidia_gpu: false,
        loopback_port: None,
        resources: DriverResources {
            open_files: 128,
            processes: 8,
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
            host_tools: false,
            pairing: false,
        },
    }
}

#[tokio::test]
async fn secure_windows_driver_host_roundtrips_protocol_v2() {
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let state = tempfile::tempdir().expect("driver state");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(env!("CARGO_BIN_EXE_semwright-driver-fixture"), &executable)
        .expect("copy driver fixture");
    harden_fixture(&executable);
    ping_through_driver_host(executable, &state).await;
}

/// Semwright installed under `AppData` after a packaged desktop app got full control there: the
/// programs and the broker's state inherit that access.
#[tokio::test]
async fn secure_windows_driver_starts_from_folders_that_an_installed_app_may_change() {
    let above = tempfile::tempdir().expect("folder above");
    harden_fixture(above.path());
    for grant in [
        format!("{}:(OI)(CI)(F)", std::env::var("USERNAME").unwrap()),
        "*S-1-15-3-1111111111-2222222222-3333333333-444444444-555555555-666666666-777777777:(OI)(CI)(F)"
            .into(),
    ] {
        let status = std::process::Command::new("icacls")
            .arg(above.path())
            .args(["/grant", &grant])
            .status()
            .expect("run icacls");
        assert!(status.success(), "fixture grant must succeed");
    }
    let bin = above.path().join("Programs");
    std::fs::create_dir(&bin).expect("program folder");
    let executable = bin.join("driver.exe");
    std::fs::write(
        &executable,
        std::fs::read(env!("CARGO_BIN_EXE_semwright-driver-fixture")).expect("read fixture"),
    )
    .expect("install driver fixture");
    let state = tempfile::tempdir_in(above.path()).expect("driver state");
    ping_through_driver_host(executable, &state).await;
}

async fn ping_through_driver_host(executable: PathBuf, state: &tempfile::TempDir) {
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(manifest(executable), state.path(), &helper, &[], false)
        .await
        .expect("Windows secure Driver Host connection");

    let interfaces = Provider::interfaces(provider.as_ref());
    assert!(interfaces.dynamic_capabilities);
    assert!(interfaces.cooperative_cancellation);
    assert!(interfaces.events);

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let ping = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.ping")
        .expect("fixture ping capability")
        .descriptor
        .clone();

    let output = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-secure-host".into(),
            request_id: "windows-secure-host-ping".into(),
            cancellation: CancellationToken::new(),
        },
        &ping,
        &serde_json::json!({}),
    )
    .await
    .expect("fixture ping through secure Windows Driver Host");
    assert_eq!(output["ok"], true);

    Provider::shutdown(provider.as_ref())
        .await
        .expect("secure Windows Driver Host shutdown");
}

#[tokio::test]
async fn secure_windows_driver_network_is_owner_gated_internet_only_and_restart_stable() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let host_dir = tempfile::tempdir().expect("host-only directory");
    let host_path = host_dir.path().join("host-only.txt");
    std::fs::write(&host_path, b"must-remain-host-only").expect("write host-only fixture");
    harden_fixture(&host_path);

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");

    let mut denied = manifest(executable.clone());
    denied.network = true;
    let error = match DriverProvider::connect(denied, state.path(), &helper, &[], false).await {
        Ok(_) => panic!("owner-disabled Driver network must be denied before spawn"),
        Err(error) => error,
    };
    assert_eq!(error.code, semwright_types::ErrorCode::PolicyDenied);

    let offline = DriverProvider::connect(
        manifest(executable.clone()),
        state.path(),
        &helper,
        &[],
        true,
    )
    .await
    .expect("network-denied Windows Driver Host");
    for (index, endpoint) in EXTERNAL_ENDPOINTS.iter().enumerate() {
        let (reachable, host_visible) = driver_network_probe(
            offline.as_ref(),
            endpoint,
            &host_path,
            &format!("offline-{index}"),
        )
        .await;
        assert!(!reachable, "network=false must deny outbound Internet");
        assert!(!host_visible, "network=false must not expose host files");
    }
    let denied_listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind denied host loopback");
    let denied_loopback = denied_listener
        .local_addr()
        .expect("denied loopback address")
        .to_string();
    let (reachable, host_visible) = driver_network_probe(
        offline.as_ref(),
        &denied_loopback,
        &host_path,
        "offline-loopback",
    )
    .await;
    assert!(!reachable, "network=false must deny direct host loopback");
    assert!(!host_visible, "network=false must not expose host files");
    Provider::shutdown(offline.as_ref())
        .await
        .expect("shutdown offline Driver Host");

    let mut allowed_manifest = manifest(executable.clone());
    allowed_manifest.network = true;
    let allowed = DriverProvider::connect(allowed_manifest, state.path(), &helper, &[], true)
        .await
        .expect("owner-authorized Windows Driver network");
    assert!(
        driver_can_reach_external(allowed.as_ref(), &host_path, "allowed").await,
        "internetClient must permit at least one stable outbound Internet endpoint"
    );

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind host loopback");
    let loopback = listener.local_addr().expect("loopback address").to_string();
    let (reachable, host_visible) =
        driver_network_probe(allowed.as_ref(), &loopback, &host_path, "loopback").await;
    assert!(
        !reachable,
        "internetClient must not grant direct host loopback"
    );
    assert!(
        !host_visible,
        "network=true must not increase filesystem authority"
    );
    Provider::shutdown(allowed.as_ref())
        .await
        .expect("shutdown network-enabled Driver Host");

    let mut restarted_manifest = manifest(executable);
    restarted_manifest.network = true;
    let restarted = DriverProvider::connect(restarted_manifest, state.path(), &helper, &[], true)
        .await
        .expect("restart network-enabled Windows Driver Host");
    assert!(
        driver_can_reach_external(restarted.as_ref(), &host_path, "restart").await,
        "network authority must remain deterministic after restart"
    );
    Provider::shutdown(restarted.as_ref())
        .await
        .expect("shutdown restarted Driver Host");
}

#[tokio::test]
async fn secure_windows_driver_sealed_tool_is_staged_immutable_and_executable() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = std::env::var_os("SEMWRIGHT_TEST_TOOL_FIXTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture")));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let mut candidate = manifest(executable);
    if let Ok(value) = std::env::var("SEMWRIGHT_TEST_ADDRESS_SPACE_BYTES") {
        candidate.resources.address_space_bytes = value
            .parse()
            .expect("valid sealed-tool compatibility memory budget");
    }
    candidate.protocol = 4;
    candidate.interfaces.host_tools = true;
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&owner_tool),
        mounts: vec![],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-tool-root".into(),
        path: owner_tool.clone(),
        read: true,
        write: false,
    }];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows Driver Host sealed tool");

    // The owner source is not the executable granted to the LPAC child. Mutating it after
    // connect must not change the Host-staged, re-attested tool.
    std::fs::write(&owner_tool, b"tampered-after-connect").expect("mutate owner tool source");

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
            session: "windows-sealed-tool".into(),
            request_id: "windows-sealed-tool-probe".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({}),
    )
    .await
    .expect("sealed tool probe through LPAC");

    assert_eq!(
        output["spawn_error_kind"], "",
        "sealed tool spawn diagnostics: {output}"
    );
    assert_eq!(
        output["exit_code"], 0,
        "sealed tool exit diagnostics: {output}"
    );
    assert_eq!(
        output["stdout"], "tool-ok|appcontainer=1",
        "sealed tool must execute without breaking out of AppContainer: {output}"
    );
    assert_eq!(
        output["read_ok"], false,
        "Host-mediated sealed tools must not expose a direct executable path to the driver: {output}"
    );
    assert_eq!(output["execute_open_ok"], false);
    assert_eq!(output["self_spawn_ok"], false);
    assert_eq!(output["null_spawn_ok"], false);
    assert_eq!(output["write_ok"], false);

    Provider::shutdown(provider.as_ref())
        .await
        .expect("sealed tool Driver Host shutdown");
}

#[tokio::test]
async fn secure_windows_runtime_tool_cwd_is_bound_to_declared_mounts() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let allowed = tempfile::tempdir().expect("allowed tool workspace");
    let denied = tempfile::tempdir().expect("driver-only workspace");
    // Use the ordinary absolute Win32 spelling as owner input. Rust canonicalize()
    // produces a \\?\ extended path on this runner; the Host intentionally rejects
    // externally supplied extended/device spellings before opening the grant.
    let allowed_path = allowed.path().to_path_buf();

    let mut candidate = manifest(executable);
    candidate.protocol = 5;
    candidate.interfaces.host_tools = true;
    candidate.mounts = vec![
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
    ];
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&owner_tool),
        mounts: vec!["tool-workspace".into()],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: owner_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: allowed_path.clone(),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: denied.path().to_path_buf(),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v5 runtime-tool Driver Host");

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
            session: "windows-runtime-tool-cwd".into(),
            request_id: "windows-runtime-tool-cwd-allowed".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({"cwd_mount":"tool-workspace","cwd_relative":""}),
    )
    .await
    .expect("runtime tool should execute inside delegated cwd");
    let stdout = output["stdout"].as_str().expect("tool stdout");
    let reported = stdout
        .split("|cwd=")
        .nth(1)
        .map(PathBuf::from)
        .expect("tool cwd receipt");
    assert_eq!(
        std::fs::canonicalize(reported).expect("canonical tool cwd"),
        std::fs::canonicalize(&allowed_path).expect("canonical expected tool cwd")
    );

    let error = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-runtime-tool-cwd".into(),
            request_id: "windows-runtime-tool-cwd-denied".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({"cwd_mount":"other-workspace","cwd_relative":""}),
    )
    .await
    .expect_err("runtime tool must not inherit an undeclared workspace mount");
    assert_eq!(error.code, semwright_types::ErrorCode::PolicyDenied);

    Provider::shutdown(provider.as_ref())
        .await
        .expect("runtime-tool Driver Host shutdown");
}

#[tokio::test]
async fn secure_windows_v7_runtime_tool_paths_are_mount_and_dependency_scoped() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let probe_tool = binary_dir.path().join("probe-tool.exe");
    let helper_tool = binary_dir.path().join("helper-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &probe_tool).expect("copy probe fixture");
    std::fs::copy(&tool_source, &helper_tool).expect("copy helper fixture");
    harden_fixture(&executable);
    harden_fixture(&probe_tool);
    harden_fixture(&helper_tool);

    let allowed = tempfile::tempdir().expect("typed tool workspace");
    let denied = tempfile::tempdir().expect("undelegated tool workspace");
    std::fs::write(allowed.path().join("allowed.txt"), b"allowed").unwrap();
    std::fs::write(denied.path().join("denied.txt"), b"denied").unwrap();

    let mut candidate = manifest(executable);
    candidate.protocol = 7;
    candidate.interfaces.host_tools = true;
    candidate.mounts = vec![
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
    ];
    candidate.tools = vec![
        DriverToolMount {
            root: "fixture-tool-root".into(),
            name: "probe".into(),
            sha256: digest(&probe_tool),
            mounts: vec!["tool-workspace".into()],
            system_config: vec![],
            dependencies: vec!["helper".into()],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        },
        DriverToolMount {
            root: "helper-tool-root".into(),
            name: "helper".into(),
            sha256: digest(&helper_tool),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        },
    ];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: probe_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "helper-tool-root".into(),
            path: helper_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: allowed.path().to_path_buf(),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "other-workspace".into(),
            path: denied.path().to_path_buf(),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v7 runtime-tool Driver Host");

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
            session: "windows-v7-runtime-tools".into(),
            request_id: request_id.into(),
            cancellation: CancellationToken::new(),
        };
        async move { Provider::execute(provider.as_ref(), &context, &probe, &args).await }
    };

    let output = call(
        "windows-v7-typed-success",
        serde_json::json!({
            "path_mount":"tool-workspace",
            "path_relative":"",
            "dependency":"helper"
        }),
    )
    .await
    .expect("typed Windows runtime-tool path/dependency should execute");
    assert_eq!(output["exit_code"], 0);
    assert_eq!(output["read_ok"], false);
    assert_eq!(
        output["stdout"],
        "tool-ok|appcontainer=1|path=allowed|dependency=readable-pe"
    );

    let mount_error = call(
        "windows-v7-typed-mount-denied",
        serde_json::json!({
            "path_mount":"other-workspace",
            "path_relative":""
        }),
    )
    .await
    .expect_err("typed path must not exceed the Windows tool mount allowlist");
    assert_eq!(mount_error.code, semwright_types::ErrorCode::PolicyDenied);

    let dependency_error = call(
        "windows-v7-typed-dependency-denied",
        serde_json::json!({"dependency":"missing"}),
    )
    .await
    .expect_err("typed dependency must be explicitly declared for the Windows tool");
    assert_eq!(
        dependency_error.code,
        semwright_types::ErrorCode::PolicyDenied
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v7 Windows runtime-tool Driver Host shutdown");
}

#[tokio::test]
async fn secure_windows_v8_runtime_tool_receives_only_declared_system_config() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let probe_tool = binary_dir.path().join("probe-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &probe_tool).expect("copy probe fixture");
    harden_fixture(&executable);
    harden_fixture(&probe_tool);

    let configs = tempfile::tempdir().expect("system config directory");
    let allowed_config = configs.path().join("runtime-config");
    let other_config = configs.path().join("other-config");
    std::fs::write(&allowed_config, b"delegated-config").unwrap();
    std::fs::write(&other_config, b"driver-only-config").unwrap();
    harden_fixture(&allowed_config);
    harden_fixture(&other_config);

    let mut candidate = manifest(executable);
    candidate.protocol = 8;
    candidate.interfaces.host_tools = true;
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
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&probe_tool),
        mounts: vec![],
        system_config: vec!["tool-config-root".into()],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: probe_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-config-root".into(),
            path: allowed_config.clone(),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "other-config-root".into(),
            path: other_config,
            read: true,
            write: false,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v8 runtime-tool Driver Host");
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
            session: "windows-v8-system-config".into(),
            request_id: "windows-v8-system-config-table".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({"system_config":"table"}),
    )
    .await
    .expect("v8 tool should receive its materialized mount table");
    assert_eq!(output["exit_code"], 0);
    let stdout = output["stdout"].as_str().expect("tool stdout");
    let encoded = stdout
        .split("|mount-table=")
        .nth(1)
        .expect("materialized mount table receipt");
    let mounts: serde_json::Value =
        serde_json::from_str(encoded).expect("valid materialized mount JSON");
    let mounts = mounts.as_array().expect("materialized mount array");
    assert_eq!(
        mounts.len(),
        1,
        "tool child must receive only one config mount"
    );
    assert_eq!(mounts[0]["class"], "system_config");
    assert_eq!(mounts[0]["logical_name"], "runtime-config");
    assert_eq!(mounts[0]["read_only"], true);
    assert_eq!(
        PathBuf::from(
            mounts[0]["path"]
                .as_str()
                .expect("materialized config path")
        ),
        allowed_config
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v8 Windows runtime-tool Driver Host shutdown");
}

#[tokio::test]
async fn secure_windows_runtime_tool_jobs_are_detached_session_bound_and_cancellable() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let mut candidate = manifest(executable);
    let workspace = tempfile::tempdir().expect("runtime-tool workspace");
    candidate.protocol = 6;
    candidate.interfaces.host_tools = true;
    candidate.mounts = vec![DriverMount {
        root: "tool-workspace".into(),
        read_only: false,
        execute: false,
    }];
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&owner_tool),
        mounts: vec!["tool-workspace".into()],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: owner_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace.path().to_path_buf(),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v6 runtime-tool Driver Host");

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
        "windows-tool-job-start",
        serde_json::json!({"action":"start","sleep_ms":250}),
    )
    .await
    .expect("start detached Windows runtime-tool job");
    let job = started["job"].as_str().expect("job id").to_owned();
    assert_eq!(started["state"], "running");

    let cross_session = run(
        "session-b",
        "windows-tool-job-cross-session",
        serde_json::json!({"action":"status","job":job}),
    )
    .await
    .expect_err("another driver session must not observe the detached job");
    assert_eq!(cross_session.code, semwright_types::ErrorCode::PolicyDenied);

    let mut succeeded = None;
    for attempt in 0..60u32 {
        let status = run(
            "session-a",
            &format!("windows-tool-job-status-{attempt}"),
            serde_json::json!({"action":"status","job":job}),
        )
        .await
        .expect("poll detached Windows runtime-tool job");
        match status["state"].as_str() {
            Some("succeeded") => {
                succeeded = Some(status);
                break;
            }
            Some("running" | "cancelling") => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => panic!("unexpected detached Windows job state: {other:?}"),
        }
    }
    let succeeded = succeeded.expect("detached Windows job should reach success");
    assert_eq!(succeeded["exit_code"], 0);
    assert_eq!(succeeded["stdout"], "tool-ok|appcontainer=1");

    let started = run(
        "session-a",
        "windows-tool-job-cancel-start",
        serde_json::json!({"action":"start","sleep_ms":5000}),
    )
    .await
    .expect("start cancellable Windows runtime-tool job");
    let cancel_job = started["job"].as_str().expect("cancel job id").to_owned();
    let cancelled = run(
        "session-a",
        "windows-tool-job-cancel",
        serde_json::json!({"action":"cancel","job":cancel_job}),
    )
    .await
    .expect("request detached Windows job cancellation");
    assert!(matches!(
        cancelled["state"].as_str(),
        Some("cancelling" | "cancelled")
    ));

    let mut terminal_cancelled = false;
    for attempt in 0..60u32 {
        let status = run(
            "session-a",
            &format!("windows-tool-job-cancel-status-{attempt}"),
            serde_json::json!({"action":"status","job":cancel_job}),
        )
        .await
        .expect("poll cancelled Windows runtime-tool job");
        match status["state"].as_str() {
            Some("cancelled") => {
                terminal_cancelled = true;
                break;
            }
            Some("running" | "cancelling") => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            other => panic!("unexpected cancelled Windows job state: {other:?}"),
        }
    }
    assert!(
        terminal_cancelled,
        "detached Windows job should become cancelled"
    );

    let started_marker = workspace.path().join("started.marker");
    let finished_marker = workspace.path().join("finished.marker");
    let _shutdown_job = run(
        "session-a",
        "windows-tool-job-shutdown-start",
        serde_json::json!({
            "action":"start",
            "sleep_ms":1000,
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true
        }),
    )
    .await
    .expect("start Windows job that must be killed by provider shutdown");
    for _ in 0..60 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        started_marker.exists(),
        "Windows detached tool must start before provider shutdown"
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("runtime-tool job Driver Host shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert!(
        !finished_marker.exists(),
        "Windows provider shutdown must reap a detached runtime-tool child"
    );
}

/// What the person's stop does to applications that are open.
#[tokio::test]
async fn secure_windows_stop_keeps_applications_open_and_limits_the_running_command() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let workspace = tempfile::tempdir().expect("runtime-tool session workspace");
    let mut candidate = manifest(executable);
    candidate.protocol = 8;
    candidate.interfaces.host_tools = true;
    candidate.mounts = vec![DriverMount {
        root: "tool-workspace".into(),
        read_only: false,
        execute: false,
    }];
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&owner_tool),
        mounts: vec!["tool-workspace".into()],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: owner_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace.path().to_path_buf(),
            read: true,
            write: true,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v8 runtime-tool Driver Host");

    stop::keeps_applications_open(provider, workspace.path()).await;
}

#[tokio::test]
async fn secure_windows_v8_runtime_tool_sessions_are_provider_scoped_and_reaped() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let workspace = tempfile::tempdir().expect("runtime-tool session workspace");
    let configs = tempfile::tempdir().expect("session system config directory");
    let allowed_config = configs.path().join("runtime-config");
    let other_config = configs.path().join("other-config");
    std::fs::write(&allowed_config, b"delegated-config").unwrap();
    std::fs::write(&other_config, b"driver-only-config").unwrap();
    harden_fixture(&allowed_config);
    harden_fixture(&other_config);
    let mut candidate = manifest(executable);
    candidate.protocol = 8;
    candidate.interfaces.host_tools = true;
    candidate.mounts = vec![DriverMount {
        root: "tool-workspace".into(),
        read_only: false,
        execute: false,
    }];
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
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: digest(&owner_tool),
        mounts: vec!["tool-workspace".into()],
        system_config: vec!["tool-config-root".into()],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![
        FilesystemGrant {
            name: "fixture-tool-root".into(),
            path: owner_tool,
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "tool-workspace".into(),
            path: workspace.path().to_path_buf(),
            read: true,
            write: true,
        },
        FilesystemGrant {
            name: "tool-config-root".into(),
            path: allowed_config.clone(),
            read: true,
            write: false,
        },
        FilesystemGrant {
            name: "other-config-root".into(),
            path: other_config,
            read: true,
            write: false,
        },
    ];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &roots, false)
        .await
        .expect("Windows v8 runtime-tool Driver Host");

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
        "windows-tool-session-start",
        serde_json::json!({
            "action":"start",
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true,
            "session_config":"table"
        }),
    )
    .await
    .expect("start provider-scoped Windows runtime-tool session");
    let session_id = started["session"].as_str().expect("session id").to_owned();
    assert_eq!(started["state"], "open");
    for _ in 0..60 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        started_marker.exists(),
        "persistent Windows tool must start"
    );

    let frame = run(
        "session-b",
        "windows-tool-session-frame",
        serde_json::json!({
            "action":"request",
            "session":session_id,
            "payload":"provider-scope"
        }),
    )
    .await
    .expect("another driver session may use provider-scoped Windows runtime session");
    assert_eq!(frame["state"], "frame");
    let payload = frame["payload"].as_str().expect("session frame payload");
    let encoded = payload
        .strip_suffix("|provider-scope")
        .and_then(|value| value.strip_prefix("mount-table="))
        .expect("session mount-table prefix and payload");
    let mounts: serde_json::Value =
        serde_json::from_str(encoded).expect("valid session mount table");
    let mounts = mounts.as_array().expect("session mount table array");
    assert_eq!(
        mounts.len(),
        2,
        "session receives workspace plus one config"
    );
    let config_mounts = mounts
        .iter()
        .filter(|mount| mount["class"] == "system_config")
        .collect::<Vec<_>>();
    assert_eq!(
        config_mounts.len(),
        1,
        "only one system config is delegated"
    );
    assert_eq!(config_mounts[0]["logical_name"], "runtime-config");
    assert_eq!(config_mounts[0]["read_only"], true);
    assert_eq!(
        PathBuf::from(
            config_mounts[0]["path"]
                .as_str()
                .expect("materialized session config path")
        ),
        allowed_config
    );
    assert!(
        mounts
            .iter()
            .all(|mount| mount["logical_name"] != "other-config"),
        "driver-only config must not enter persistent tool session"
    );

    let forged = run(
        "session-b",
        "windows-tool-session-forged",
        serde_json::json!({
            "action":"request",
            "session":"tool-session-forged",
            "payload":"denied"
        }),
    )
    .await
    .expect_err("forged Windows provider session handle must fail closed");
    assert_eq!(forged.code, semwright_types::ErrorCode::NotFound);

    let closed = run(
        "session-b",
        "windows-tool-session-close",
        serde_json::json!({"action":"close","session":session_id}),
    )
    .await
    .expect("another driver session may close provider-scoped Windows runtime session");
    assert_eq!(closed["state"], "closed");
    assert!(!finished_marker.exists());

    let _ = std::fs::remove_file(&started_marker);
    let second = run(
        "session-c",
        "windows-tool-session-shutdown-start",
        serde_json::json!({
            "action":"start",
            "cwd_mount":"tool-workspace",
            "lifecycle_marker":true
        }),
    )
    .await
    .expect("start Windows persistent tool for provider shutdown");
    assert_eq!(second["state"], "open");
    for _ in 0..60 {
        if started_marker.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        started_marker.exists(),
        "shutdown Windows fixture must start"
    );

    Provider::shutdown(provider.as_ref())
        .await
        .expect("v8 Windows runtime-tool Driver Host shutdown");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !finished_marker.exists(),
        "Windows provider shutdown must reap persistent runtime-tool session"
    );
}

#[tokio::test]
async fn secure_windows_driver_sealed_tool_rejects_digest_mismatch() {
    let driver_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let tool_source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-tool-fixture"));

    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    let owner_tool = binary_dir.path().join("owner-tool.exe");
    std::fs::copy(&driver_source, &executable).expect("copy driver fixture");
    std::fs::copy(&tool_source, &owner_tool).expect("copy tool fixture");
    harden_fixture(&executable);
    harden_fixture(&owner_tool);

    let mut candidate = manifest(executable);
    candidate.protocol = 4;
    candidate.interfaces.host_tools = true;
    candidate.tools = vec![DriverToolMount {
        root: "fixture-tool-root".into(),
        name: "probe".into(),
        sha256: "0".repeat(64),
        mounts: vec![],
        system_config: vec![],
        dependencies: vec![],
        nvidia_gpu: false,
        resources: None,
        windows_lpac: Vec::new(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-tool-root".into(),
        path: owner_tool,
        read: true,
        write: false,
    }];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let error = match DriverProvider::connect(candidate, state.path(), &helper, &roots, false).await
    {
        Ok(provider) => {
            let _ = Provider::shutdown(provider.as_ref()).await;
            panic!("sealed tool digest mismatch must fail before child launch");
        }
        Err(error) => error,
    };
    assert_eq!(error.code, semwright_types::ErrorCode::PermissionDenied);
}

fn free_loopback_port() -> u16 {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve loopback test port");
    let port = listener.local_addr().expect("loopback test address").port();
    drop(listener);
    port
}

#[tokio::test]
async fn secure_windows_driver_loopback_is_host_mediated_without_network_capability() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let port = free_loopback_port();
    let mut manifest = manifest(executable);
    manifest.loopback_port = Some(port);
    manifest.network = false;

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(manifest, state.path(), &helper, &[], false)
        .await
        .expect("Windows loopback Driver Host connection");

    let mut client = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to Host-owned loopback proxy");
    client
        .write_all(b"semwright-loopback")
        .await
        .expect("write Host loopback probe");
    let mut reply = [0u8; 18];
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.read_exact(&mut reply),
    )
    .await
    .expect("Host loopback round-trip timed out")
    .expect("read Host loopback reply");
    assert_eq!(&reply, b"semwright-loopback");

    Provider::shutdown(provider.as_ref())
        .await
        .expect("loopback Driver Host shutdown");
}

fn grant_all_application_packages_modify(path: &Path) {
    // S-1-15-2-1 is ALL APPLICATION PACKAGES. Granting Modify here creates the
    // adversarial broad-group allow that the per-AppContainer deny ACE must override.
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/grant")
        .arg("*S-1-15-2-1:(OI)(CI)(M)")
        .status()
        .expect("grant ALL APPLICATION PACKAGES modify");
    assert!(
        status.success(),
        "broad application-package workspace grant must succeed"
    );
}

fn grant_all_application_packages_file_modify(path: &Path) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/grant")
        .arg("*S-1-15-2-1:(M)")
        .status()
        .expect("grant ALL APPLICATION PACKAGES file modify");
    assert!(
        status.success(),
        "broad application-package secret mutation grant must succeed"
    );
}

fn grant_all_application_packages_file_read(path: &Path) {
    let status = std::process::Command::new("icacls")
        .arg(path)
        .arg("/grant")
        .arg("*S-1-15-2-1:(R)")
        .status()
        .expect("grant ALL APPLICATION PACKAGES file read");
    assert!(
        status.success(),
        "broad application-package secret read grant must succeed"
    );
}

async fn execute_mount_probe(
    read_only: bool,
    owner_write: bool,
    broad_app_write: bool,
) -> (serde_json::Value, tempfile::TempDir) {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let workspace = tempfile::tempdir().expect("workspace grant");
    std::fs::write(workspace.path().join("input.txt"), b"mounted-data")
        .expect("write workspace fixture");
    if broad_app_write {
        grant_all_application_packages_modify(workspace.path());
    }

    let mut manifest = manifest(executable);
    manifest.mounts = vec![DriverMount {
        root: "fixture-data".into(),
        read_only,
        execute: false,
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-data".into(),
        path: workspace.path().to_path_buf(),
        read: true,
        write: owner_write,
    }];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(manifest, state.path(), &helper, &roots, false)
        .await
        .expect("Windows Driver Host workspace mount");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.mount_probe")
        .expect("fixture mount capability")
        .descriptor
        .clone();
    let output = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-workspace-mount".into(),
            request_id: format!("windows-workspace-mount-{read_only}"),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({}),
    )
    .await
    .expect("workspace probe through AppContainer");

    Provider::shutdown(provider.as_ref())
        .await
        .expect("workspace Driver Host shutdown");
    drop(binary_dir);
    (output, workspace)
}

#[tokio::test]
async fn secure_windows_driver_workspace_read_only_is_enforced() {
    let (output, workspace) = execute_mount_probe(true, false, true).await;
    assert_eq!(output["read"], "mounted-data");
    assert_eq!(output["write_ok"], false);
    assert!(!workspace.path().join("child.txt").exists());
}

#[tokio::test]
async fn secure_windows_driver_workspace_read_write_is_enforced() {
    let (output, workspace) = execute_mount_probe(false, true, false).await;
    assert_eq!(output["read"], "mounted-data");
    assert_eq!(output["write_ok"], true);
    assert_eq!(
        std::fs::read(workspace.path().join("child.txt")).expect("read driver-created file"),
        b"written"
    );
}

async fn execute_system_config_probe() -> (serde_json::Value, tempfile::TempDir) {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let config = tempfile::tempdir().expect("system config grant");
    std::fs::write(config.path().join("config.txt"), b"system-config")
        .expect("write system config fixture");
    grant_all_application_packages_modify(config.path());

    let mut manifest = manifest(executable);
    manifest.system_config = vec![SystemConfigMount {
        root: "fixture-config-root".into(),
        destination: "/etc/fixture-config".into(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-config-root".into(),
        path: config.path().to_path_buf(),
        read: true,
        write: false,
    }];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(manifest, state.path(), &helper, &roots, false)
        .await
        .expect("Windows Driver Host system config mount");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.config_probe")
        .expect("fixture config capability")
        .descriptor
        .clone();
    let output = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-system-config".into(),
            request_id: "windows-system-config-read-only".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({}),
    )
    .await
    .expect("system config probe through LPAC");

    Provider::shutdown(provider.as_ref())
        .await
        .expect("system config Driver Host shutdown");
    drop(binary_dir);
    (output, config)
}

#[tokio::test]
async fn secure_windows_driver_system_config_is_read_only() {
    let (output, config) = execute_system_config_probe().await;
    assert_eq!(output["read"], "system-config");
    assert_eq!(output["write_ok"], false);
    assert!(!config.path().join("child.txt").exists());
}

async fn execute_secret_probe() -> (serde_json::Value, tempfile::TempDir) {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let secret_dir = tempfile::tempdir().expect("secret grant");
    let secret_path = secret_dir.path().join("secret.txt");
    std::fs::write(&secret_path, b"owner-secret").expect("write secret fixture");
    harden_fixture(&secret_path);

    let mut manifest = manifest(executable);
    manifest.secrets = vec![DriverSecretMount {
        root: "fixture-secret-root".into(),
        name: "fixture-secret".into(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-secret-root".into(),
        path: secret_path.clone(),
        read: true,
        write: false,
    }];

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let provider = DriverProvider::connect(manifest, state.path(), &helper, &roots, false)
        .await
        .expect("Windows Driver Host secret mount");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let probe = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.secret_probe")
        .expect("fixture secret capability")
        .descriptor
        .clone();
    let output = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-secret".into(),
            request_id: "windows-secret-read-only".into(),
            cancellation: CancellationToken::new(),
        },
        &probe,
        &serde_json::json!({}),
    )
    .await
    .expect("secret probe through LPAC");

    Provider::shutdown(provider.as_ref())
        .await
        .expect("secret Driver Host shutdown");
    drop(binary_dir);
    (output, secret_dir)
}

#[tokio::test]
async fn secure_windows_driver_secret_is_private_and_read_only() {
    let (output, secret_dir) = execute_secret_probe().await;
    assert_eq!(output["read"], "owner-secret");
    assert_eq!(output["write_ok"], false);
    assert_eq!(
        std::fs::read(secret_dir.path().join("secret.txt")).expect("read secret after shutdown"),
        b"owner-secret"
    );
}

#[tokio::test]
async fn secure_windows_driver_secret_rejects_source_with_broad_mutation_acl() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let secret_dir = tempfile::tempdir().expect("secret grant");
    let secret_path = secret_dir.path().join("secret.txt");
    std::fs::write(&secret_path, b"owner-secret").expect("write secret fixture");
    harden_fixture(&secret_path);
    grant_all_application_packages_file_modify(&secret_path);

    let mut candidate = manifest(executable);
    candidate.secrets = vec![DriverSecretMount {
        root: "fixture-secret-root".into(),
        name: "fixture-secret".into(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-secret-root".into(),
        path: secret_path,
        read: true,
        write: false,
    }];
    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");

    let error = match DriverProvider::connect(candidate, state.path(), &helper, &roots, false).await
    {
        Ok(provider) => {
            let _ = Provider::shutdown(provider.as_ref()).await;
            panic!("mutable secret source must be rejected before child launch");
        }
        Err(error) => error,
    };
    assert_eq!(error.code, semwright_types::ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn secure_windows_driver_rejects_nonprivate_secret_source_before_spawn() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let directory = tempfile::tempdir().expect("secret directory");
    let secret = directory.path().join("secret.txt");
    std::fs::write(&secret, b"sensitive-secret").expect("write secret");
    harden_fixture(&secret);
    grant_all_application_packages_file_read(&secret);

    let mut candidate = manifest(executable);
    candidate.secrets = vec![DriverSecretMount {
        root: "fixture-secret-root".into(),
        name: "fixture-secret".into(),
    }];
    let roots = vec![FilesystemGrant {
        name: "fixture-secret-root".into(),
        path: secret,
        read: true,
        write: false,
    }];
    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let error = match DriverProvider::connect(candidate, state.path(), &helper, &roots, false).await
    {
        Ok(_) => panic!("non-private secret source must be rejected before spawn"),
        Err(error) => error,
    };
    assert_eq!(error.code, semwright_types::ErrorCode::PermissionDenied);
}

#[tokio::test]
async fn secure_windows_driver_operation_cpu_budget_terminates_job() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let mut candidate = manifest(executable);
    candidate.resources.operation_cpu_seconds = 1;
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &[], false)
        .await
        .expect("Windows Driver Host with Job CPU accounting");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let ping = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.ping")
        .expect("fixture ping capability")
        .descriptor
        .clone();

    let error = Provider::execute(
        provider.as_ref(),
        &Context {
            session: "windows-operation-cpu".into(),
            request_id: "windows-operation-cpu-spin".into(),
            cancellation: CancellationToken::new(),
        },
        &ping,
        &serde_json::json!({"cpu_ms":3000}),
    )
    .await
    .expect_err("CPU-heavy operation must exceed the one-second Job budget");
    assert_eq!(error.code, semwright_types::ErrorCode::ResourceExhausted);

    let _ = Provider::shutdown(provider.as_ref()).await;
}

#[tokio::test]
async fn concurrent_windows_operations_do_not_charge_each_others_cpu() {
    let source = PathBuf::from(env!("CARGO_BIN_EXE_semwright-driver-fixture"));
    let binary_dir = tempfile::tempdir().expect("fixture directory");
    let executable = binary_dir.path().join("driver.exe");
    std::fs::copy(&source, &executable).expect("copy driver fixture");
    harden_fixture(&executable);

    let state = tempfile::tempdir().expect("driver state");
    let helper = std::env::current_exe().expect("current test executable");
    let mut candidate = manifest(executable);
    candidate.resources.operation_cpu_seconds = 1;
    let provider = DriverProvider::connect(candidate, state.path(), &helper, &[], false)
        .await
        .expect("Windows Driver Host with serialized Job CPU accounting");

    let capabilities = Provider::capabilities(provider.as_ref())
        .await
        .expect("driver capabilities");
    let ping = capabilities
        .iter()
        .find(|capability| capability.descriptor.name == "driver.fixture.ping")
        .expect("fixture ping capability")
        .descriptor
        .clone();
    let first_ping = ping.clone();
    let second_ping = ping.clone();
    let first_context = Context {
        session: "windows-operation-cpu-concurrent".into(),
        request_id: "windows-operation-cpu-first".into(),
        cancellation: CancellationToken::new(),
    };
    let second_context = Context {
        session: "windows-operation-cpu-concurrent".into(),
        request_id: "windows-operation-cpu-second".into(),
        cancellation: CancellationToken::new(),
    };

    let first_args = serde_json::json!({"cpu_ms":650});
    let second_args = serde_json::json!({"cpu_ms":650});
    let first = Provider::execute(provider.as_ref(), &first_context, &first_ping, &first_args);
    let second = Provider::execute(
        provider.as_ref(),
        &second_context,
        &second_ping,
        &second_args,
    );
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.expect("first CPU-bounded operation")["ok"], true);
    assert_eq!(second.expect("second CPU-bounded operation")["ok"], true);

    let _ = Provider::shutdown(provider.as_ref()).await;
}
