#[cfg(feature = "private-driver-startup-stderr")]
mod driver_startup_stderr_custody;
#[cfg(feature = "private-host-stdin-custody")]
mod host_stdin_custody;
#[cfg(any(
    feature = "private-host-stdin-custody",
    feature = "private-driver-startup-stderr"
))]
mod private_custody;
mod recovery;
mod remote_mcp;
use clap::Parser;
use semwright_core::project_policy::ProjectSetup;
use semwright_core::{Approver, Broker, NoApprover, audit::Audit};
use semwright_daemon::approval_dialog::DesktopDialog;
use semwright_daemon::client_questions::{ClientQuestions, RoutedApprover};
use semwright_daemon::console::Console;
use semwright_daemon::safety::Safety;
use semwright_daemon::{config, server};
use semwright_driver_host::DriverProvider;
use semwright_federation::{
    ExternalMcpProvider, default_upstream_registry_path, load_upstream_registry,
};
use semwright_platform_common::{artifact::ArtifactHandoff, filesystem::Filesystem};
use semwright_plugin_host::Host;
use semwright_policy::Policy;
use semwright_protocol::{
    broker_control::{self, BrokerRecord, DriverOff},
    default_endpoint, runtime_directory,
};
#[cfg(unix)]
use semwright_protocol::{current_uid, private_directory};
use semwright_types::*;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;
#[derive(Parser)]
#[command(
    version,
    about = "Semwright local semantic capability broker. Observe-only unless owner configuration grants more."
)]
struct Args {
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Owner-managed MCP definitions. Definitions never grant policy authority.
    #[arg(long, env = "SEMWRIGHT_MCP_UPSTREAMS")]
    mcp_upstreams: Option<PathBuf>,
    /// Instantiate only deterministic fixtures. Never routes to the live desktop.
    #[arg(long)]
    fake: bool,
    /// Ask the human on this process's controlling terminal. No agent approval endpoint exists.
    #[arg(long, conflicts_with = "approval_dialog")]
    approval_console: bool,
    /// Ask the human in a broker-owned desktop window. No agent approval endpoint exists.
    /// When this host cannot show the window, approvals stay unavailable (fail closed).
    #[arg(long)]
    approval_dialog: bool,
    #[arg(long,default_value="pretty",value_parser=["pretty","json"])]
    log_format: String,
    #[cfg(feature = "private-host-stdin-custody")]
    #[command(flatten)]
    stdin_custody: host_stdin_custody::Options,
    #[cfg(feature = "private-driver-startup-stderr")]
    #[command(flatten)]
    startup_stderr: driver_startup_stderr_custody::Options,
}

fn protected_runtime_paths(runtime: &Path, state: &Path, data_root: Option<&Path>) -> Vec<PathBuf> {
    let mut protected = vec![runtime.to_path_buf(), state.to_path_buf()];
    if let Some(root) = data_root {
        protected.push(root.to_path_buf());
    }
    protected
}

/// The MCP upstream registry and the folder with bearer tokens of remote upstreams, where
/// they exist. Both stay out of reach of every filesystem grant.
fn protected_upstream_paths(registry: &Path) -> Result<Vec<PathBuf>> {
    let secrets = semwright_federation::remote::secret_directory(registry)?;
    Ok([registry.to_path_buf(), secrets]
        .into_iter()
        .filter(|path| path.exists())
        .collect())
}

fn main() {
    let args = Args::parse();
    #[cfg(unix)]
    if current_uid() == 0 && !args.fake {
        eprintln!("PermissionDenied: semwrightd must run as your login user, not root");
        std::process::exit(3);
    }
    #[cfg(unix)]
    {
        // SAFETY: umask is set once before the asynchronous runtime or worker threads are created.
        unsafe {
            libc::umask(0o077);
        }
    }
    if args.log_format == "json" {
        tracing_subscriber::fmt()
            .json()
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .init();
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("Internal: unable to initialize runtime");
            std::process::exit(1);
        }
    };
    if let Err(error) = semwright_platform_host::run(runtime, run(args)) {
        eprintln!("{error}");
        std::process::exit(error.exit_code());
    }
}
async fn run(args: Args) -> Result<()> {
    #[cfg(target_os = "windows")]
    if args.approval_console {
        Console::validate()?;
    }
    #[cfg(target_os = "windows")]
    let socket = args
        .socket
        .clone()
        .map(Ok)
        .unwrap_or_else(|| default_endpoint(if args.fake { "fake" } else { "broker" }))?;
    // Reserve the first pipe instance before creating private data or starting providers.
    #[cfg(target_os = "windows")]
    let endpoint = server::reserve_windows_endpoint(&socket)?;
    #[cfg(target_os = "windows")]
    let data_root = std::env::var_os("SEMWRIGHT_DATA_DIR").map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let data_root: Option<PathBuf> = None;
    #[cfg(target_os = "windows")]
    let _data_root_guard = data_root
        .as_deref()
        .map(semwright_platform_services::retain_private_setup_directory)
        .transpose()?;
    let runtime = runtime_directory()?;
    // Owner tools look for the broker on the default endpoint only.
    let on_default_endpoint = args.socket.is_none() && !args.fake;
    #[cfg(not(target_os = "windows"))]
    let socket = match args.socket {
        Some(path) => path,
        None => default_endpoint(if args.fake { "fake" } else { "broker" })?,
    };
    let started_ms = broker_control::now_ms();
    let mut config = config::load(args.config.as_deref())?;
    let missing_grants = config::set_aside_missing_driver_grants(&mut config);
    let config = config;
    let max_sessions = config.max_sessions;
    #[cfg(feature = "private-host-stdin-custody")]
    let mut stdin_custody =
        host_stdin_custody::Bootstrap::prepare(&args.stdin_custody, args.fake, &config.drivers)?;
    #[cfg(feature = "private-driver-startup-stderr")]
    let mut startup_stderr = driver_startup_stderr_custody::Bootstrap::prepare(
        &args.startup_stderr,
        args.fake,
        &config.drivers,
        |path| {
            #[cfg(feature = "private-host-stdin-custody")]
            if let Some(custody) = &stdin_custody {
                return custody.retained_manifest(path);
            }
            config::retained_driver_manifest(path)
        },
    )?;
    // One completion path for every startup/serve Result after custody setup.
    // This does not retry or rewrite any native error; it lets private capture
    // finish before main may exit the process on an error.
    let result = async {
        let upstream_registry_path = if args.fake && args.mcp_upstreams.is_none() {
            None
        } else {
            Some(
                args.mcp_upstreams
                    .clone()
                    .map(Ok)
                    .unwrap_or_else(default_upstream_registry_path)?,
            )
        };
        let registry = match &upstream_registry_path {
            Some(path) => load_upstream_registry(path)?,
            None => Default::default(),
        };
        let mut upstreams = config
            .trusted_mcp_stdio_upstreams
            .iter()
            .filter(|entry| entry.enabled)
            .cloned()
            .collect::<Vec<_>>();
        upstreams.extend(registry.upstreams.into_iter().filter(|entry| entry.enabled));
        let remote_upstreams = registry
            .remote
            .into_iter()
            .filter(|entry| entry.enabled)
            .collect::<Vec<_>>();
        let mut upstream_slugs = BTreeSet::new();
        if upstreams
            .iter()
            .map(|entry| &entry.slug)
            .chain(remote_upstreams.iter().map(|entry| &entry.slug))
            .any(|slug| !upstream_slugs.insert(slug.clone()))
        {
            return Err(Error::new(
                ErrorCode::Conflict,
                "MCP upstream slug is defined more than once across owner configuration",
            ));
        }
        #[cfg(unix)]
        if args.fake
            && current_uid() == 0
            && (!config.policy.filesystem.is_empty()
                || !config.plugins.is_empty()
                || !config.drivers.is_empty())
        {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Root fake mode cannot expose filesystem grants or plugins",
            ));
        }
        let state = config::state_directory(args.fake, &runtime)?;
        let mut protected = protected_runtime_paths(&runtime, &state, data_root.as_deref());
        if let Some(path) = &args.config {
            protected.push(path.clone());
        }
        if let Some(path) = &upstream_registry_path {
            protected.extend(protected_upstream_paths(path)?);
        }
        for path in config.plugins.iter().chain(&config.drivers) {
            if path.exists() {
                protected.push(path.clone());
            }
        }
        #[cfg(unix)]
        if let Some(parent) = socket.parent() {
            private_directory(parent)?;
            protected.push(parent.to_path_buf());
        }
        #[cfg(feature = "private-host-stdin-custody")]
        if let Some(custody) = &stdin_custody {
            protected.push(custody.directory().to_path_buf());
        }
        #[cfg(feature = "private-driver-startup-stderr")]
        if let Some(custody) = &startup_stderr {
            protected.push(custody.directory().to_path_buf());
        }
        #[cfg(target_os = "windows")]
        let grant_guards = config
            .policy
            .filesystem
            .iter()
            .map(|grant| {
                semwright_platform_services::retain_windows_filesystem_grant(
                    &grant.path,
                    grant.read,
                    grant.write,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        config::confine_grants(&config, &protected)?;
        config::confine_driver_folders(&config, args.config.as_deref())?;
        #[cfg(unix)]
        let home = std::env::var_os("HOME");
        #[cfg(not(unix))]
        let home = std::env::var_os("USERPROFILE");
        if let Some(home) = home.filter(|value| !value.is_empty()) {
            config::confine_sensitive_grants(&config, std::path::Path::new(&home))?;
        }
        // Driver secret/tool authorities may be individual files. Generic filesystem,
        // browser-upload, artifact and plugin roots are directory-scoped and must not
        // attempt to open those file-backed grants as directories.
        let directory_filesystem_grants = config::directory_filesystem_grants(&config)?;
        let audit_dir = state.join("audit");
        let audit = Audit::open(&audit_dir, config.audit_max_bytes, config.audit_retention)?;
        let policy = Policy::new(config.policy.clone())?;

        let platform = semwright_platform_host::bootstrap(
            args.fake,
            &runtime,
            &state,
            config.applications.clone(),
            config.browser.clone(),
            config.text_recognition.clone(),
            directory_filesystem_grants.clone(),
            config.blender_socket.clone(),
            config.blender_endpoint.clone(),
        )
        .await?;
        let mut backends = platform.backends;
        let environment = platform.environment;
        // Holds Linux D-Bus ownership (and any future native connection lifetimes)
        // until after the shared broker has shut down.
        let platform_keepalive = platform.keepalive;
        if !directory_filesystem_grants.is_empty() {
            backends.push(Arc::new(Filesystem::new(&directory_filesystem_grants)?));
            backends.push(Arc::new(ArtifactHandoff::new(
                &directory_filesystem_grants,
            )?));
        }
        let sandbox_helper = std::env::current_exe()?
            .parent()
            .ok_or_else(|| Error::unavailable("Cannot locate sandbox helper directory"))?
            .join("semwright-sandbox");
        let host = if args.fake {
            None
        } else {
            Some(Arc::new(Host::new(
                state.join("plugins"),
                sandbox_helper.clone(),
                directory_filesystem_grants.clone(),
                config.plugin_network,
            )?))
        };
        let mut questions = None;
        let mut safety = None;
        let mut project_setup = None;
        let mut permissions_window = None;
        let approver: Arc<dyn Approver> = if args.approval_console {
            Arc::new(Console)
        } else if args.approval_dialog {
            let window: Arc<dyn Approver> = match desktop_approver() {
                Ok(desktop) => {
                    safety = desktop.safety;
                    project_setup = desktop.project_setup;
                    permissions_window = desktop.permissions;
                    desktop.approver
                }
                Err(error) => {
                    tracing::warn!(%error, "approval window unavailable; only ordinary changes can be approved, from the client");
                    Arc::new(NoApprover)
                }
            };
            // Clients that support it answer ordinary questions; everything else uses the window.
            let routed = Arc::new(ClientQuestions::default());
            questions = Some(routed.clone());
            Arc::new(RoutedApprover::new(routed, window))
        } else {
            Arc::new(NoApprover)
        };
        let broker = Broker::new(
            policy,
            backends,
            audit,
            approver,
            host,
            environment,
            args.fake,
        )?;
        broker.configure_remembered_devices(
            &state.join("pairing").join("remembered-devices.json"),
        )?;
        let unattended_reports = state.join("unattended");
        semwright_platform_services::private_data_directory(&unattended_reports)?;
        broker.configure_unattended_reports(unattended_reports)?;
        broker.configure_desktop_probe(Arc::new(
            semwright_platform_services::input_desktop_locked,
        ))?;
        if let Some(safety) = &safety {
            broker.configure_desktop_hold(safety.clone())?;
        }
        broker.configure_project_graphs(
            &state.join("projects"),
            semwright_platform_services::current_user_principal()?,
        )?;
        broker.configure_project_policies(&state.join("permissions"))?;
        if let Some(setup) = project_setup {
            broker.configure_project_setup(setup);
        }
        if let Some(window) = &permissions_window {
            window.attach(semwright_daemon::permissions_view::broker_backend(&broker));
        }
        if let Some(governed) = &config.governed_blender {
            broker.configure_governed_blender(governed.clone())?;
        }
        for path in &config.plugins {
            broker.install_manifest(config::manifest(path)?)?;
        }
        if args.fake && !config.drivers.is_empty() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Fake mode cannot launch application drivers",
            ));
        }
        let stop = CancellationToken::new();
        let mut recovery_tasks = Vec::new();
        // Capturing a driver's startup needs its failure to reach the caller. Otherwise one
        // driver that cannot start must not take every other application down with it.
        let drivers_are_required = [
            #[cfg(feature = "private-host-stdin-custody")]
            stdin_custody.is_some(),
            #[cfg(feature = "private-driver-startup-stderr")]
            startup_stderr.is_some(),
        ]
        .contains(&true);
        let mut drivers_off = Vec::new();
        for path in &config.drivers {
            #[cfg(feature = "private-driver-startup-stderr")]
            let retained = startup_stderr
                .as_ref()
                .map(|custody| custody.retained_manifest(path))
                .transpose()?;
            #[cfg(not(feature = "private-driver-startup-stderr"))]
            let retained: Option<config::RetainedDriverManifest> = None;
            let retained = match retained {
                Some(retained) => retained,
                None => {
                    #[cfg(not(feature = "private-host-stdin-custody"))]
                    let retained = config::retained_driver_manifest(path)?;
                    #[cfg(feature = "private-host-stdin-custody")]
                    let retained = match &stdin_custody {
                        Some(custody) => custody.retained_manifest(path)?,
                        None => config::retained_driver_manifest(path)?,
                    };
                    retained
                }
            };
            let driver_id = retained.parsed().id.clone();
            if let Some(grant) =
                config::missing_driver_grant(retained.parsed(), &missing_grants)
            {
                let reason = format!("its folder or file `{grant}` no longer exists");
                tracing::warn!(driver = %driver_id, %reason, "driver left off");
                drivers_off.push(DriverOff {
                    id: driver_id,
                    reason,
                });
                continue;
            }
            // Folders this driver can write to, for placing its work inside a project.
            let writable_folders: Vec<std::path::PathBuf> = retained
                .parsed()
                .mounts
                .iter()
                .filter(|mount| !mount.read_only)
                .filter_map(|mount| {
                    config
                        .policy
                        .filesystem
                        .iter()
                        .find(|grant| grant.name == mount.root)
                        .map(|grant| grant.path.clone())
                })
                .collect();
            // Recovery relaunches exactly the manifest this connection was admitted with.
            let recovery_manifest = config.driver_recovery.then(|| retained.parsed().clone());
            #[cfg(feature = "private-host-stdin-custody")]
            let custody_sink = stdin_custody
                .as_ref()
                .and_then(|custody| custody.sink_for(retained.parsed()));
            #[cfg(not(feature = "private-host-stdin-custody"))]
            let custody_sink = None;
            #[cfg(feature = "private-driver-startup-stderr")]
            let startup_sink = startup_stderr
                .as_ref()
                .and_then(|custody| custody.sink_for(retained.parsed()));
            #[cfg(not(feature = "private-driver-startup-stderr"))]
            let startup_sink: Option<
                semwright_driver_host::DriverStartupStderrCustody,
            > = None;
            #[cfg(feature = "private-driver-startup-stderr")]
            let observes_startup = startup_sink.is_some();
            let connected = match startup_sink {
                Some(sink) => {
                    DriverProvider::connect_with_gpu_and_retained_manifest_observed(
                        retained.into_parts(),
                        &state.join("drivers"),
                        &sandbox_helper,
                        &config.policy.filesystem,
                        config.driver_network,
                        config.driver_nvidia_gpu,
                        (custody_sink, sink),
                    )
                    .await
                }
                None => {
                    DriverProvider::connect_with_gpu_and_retained_manifest(
                        retained.into_parts(),
                        &state.join("drivers"),
                        &sandbox_helper,
                        &config.policy.filesystem,
                        config.driver_network,
                        config.driver_nvidia_gpu,
                        custody_sink,
                    )
                    .await
                }
            };
            #[cfg(feature = "private-driver-startup-stderr")]
            if observes_startup && let Some(custody) = &startup_stderr {
                custody.connection_result(&connected);
            }
            let provider = match connected {
                Ok(provider) => provider,
                Err(error) if drivers_are_required => return Err(error),
                Err(error) => {
                    tracing::error!(driver = %driver_id, %error, "driver left off: it could not start");
                    drivers_off.push(DriverOff {
                        id: driver_id,
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            broker.mount_driver_provider(provider.clone()).await?;
            if let Some(projects) = broker.projects() {
                use semwright_backend_api::Provider;
                projects.set_provider_workspace(
                    &provider.identity().id,
                    provider.identity().application.clone(),
                    writable_folders,
                );
            }
            if let Some(manifest) = recovery_manifest {
                let options = recovery::DriverRecovery {
                    manifest,
                    state: state.join("drivers"),
                    helper: sandbox_helper.clone(),
                    roots: config.policy.filesystem.clone(),
                    allow_network: config.driver_network,
                    allow_nvidia_gpu: config.driver_nvidia_gpu,
                };
                recovery_tasks.push(tokio::spawn(recovery::supervise(
                    broker.clone(),
                    provider,
                    options,
                    stop.child_token(),
                )));
            }
        }

        if args.fake && !(upstreams.is_empty() && remote_upstreams.is_empty()) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Fake mode cannot launch trusted MCP upstream processes",
            ));
        }
        for upstream in upstreams {
            let provider = ExternalMcpProvider::connect_sandboxed_stdio(
                upstream,
                &state.join("mcp-upstreams"),
                &sandbox_helper,
                config.mcp_network,
            )
            .await?;
            broker.mount_provider(provider).await?;
        }
        // Remote upstreams connect in the background and reconnect after the server
        // restarts; an application that is not running never blocks the broker.
        if let Some(path) = &upstream_registry_path {
            for upstream in remote_upstreams {
                recovery_tasks.push(tokio::spawn(remote_mcp::supervise(
                    broker.clone(),
                    upstream,
                    path.clone(),
                    stop.child_token(),
                )));
            }
        }
        // Learned workflows may depend on configured plugins, drivers, or federated MCPs.
        // Restore them only after all owner-configured providers are present in the catalog.
        let workflow_restore = broker.configure_workflows(&state.join("workflows"))?;
        tracing::info!(
            workflow_restore = %workflow_restore,
            "workflow store loaded"
        );
        let signal = stop.clone();
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                let mut terminate =
                    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    {
                        Ok(signal) => signal,
                        Err(_) => {
                            signal.cancel();
                            return;
                        }
                    };
                tokio::select! {_ = tokio::signal::ctrl_c()=>(),_ = terminate.recv()=>()};
            }
            #[cfg(target_os = "windows")]
            {
                let _ = tokio::signal::ctrl_c().await;
            }
            signal.cancel();
        });
        let pid = std::process::id();
        if on_default_endpoint {
            let record = BrokerRecord {
                version: 1,
                pid,
                config: args.config.as_deref().map(std::path::absolute).transpose()?,
                respawnable: args.approval_dialog
                    && args.config.is_some()
                    && args.mcp_upstreams.is_none()
                    && args.log_format == "pretty",
                started_ms,
                drivers_off,
            };
            if let Err(error) = broker_control::publish(&runtime, &record) {
                tracing::warn!(%error, "owner tools cannot restart this broker");
            }
            let runtime = runtime.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                while !stop.is_cancelled() {
                    if broker_control::take_stop_request(&runtime, pid) {
                        tracing::info!("stopping: an owner tool changed the configuration");
                        stop.cancel();
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
            });
        }
        tracing::info!(
            fake = args.fake,
            "broker ready; authorization defaults deny side effects"
        );
        #[cfg(target_os = "windows")]
        let result = server::serve_reserved_windows_endpoint_with_safety(
            endpoint,
            broker,
            questions,
            safety,
            stop.clone(),
            max_sessions,
        )
        .await;
        #[cfg(not(target_os = "windows"))]
        let result = server::serve_with_safety(
            &socket,
            broker,
            questions,
            safety,
            stop.clone(),
            max_sessions,
        )
        .await;
        stop.cancel();
        if on_default_endpoint && let Err(error) = broker_control::retract(&runtime, pid) {
            tracing::warn!(%error, "broker record left behind");
        }
        for task in recovery_tasks {
            task.abort();
        }
        #[cfg(feature = "private-host-stdin-custody")]
        if let Some(custody) = &mut stdin_custody {
            custody.finish().await;
        }
        drop(platform_keepalive);
        #[cfg(target_os = "windows")]
        drop(grant_guards);
        result
    }
    .await;
    #[cfg(feature = "private-driver-startup-stderr")]
    if let Some(custody) = &mut startup_stderr {
        custody.finish().await;
    }
    result
}

#[cfg(all(test, windows))]
mod data_root_grant_tests {
    use super::*;

    #[test]
    fn selected_data_root_refuses_grants_to_private_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        let runtime = root.join("runtime");
        let state = root.join("state");
        let cache = root.join("cache");
        let config_dir = root.join("config");
        for path in [&runtime, &state, &cache, &config_dir] {
            std::fs::create_dir_all(path).unwrap();
        }
        let nested = cache.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let alias = PathBuf::from(cache.to_string_lossy().to_ascii_uppercase());
        let ancestor = temp.path().to_path_buf();
        let protected = protected_runtime_paths(&runtime, &state, Some(&root));
        for path in [&cache, &nested, &alias, &config_dir, &root, &ancestor] {
            for write in [false, true] {
                let mut config = config::Config::default();
                config
                    .policy
                    .filesystem
                    .push(semwright_policy::FilesystemGrant {
                        name: "test-scope".into(),
                        path: path.to_path_buf(),
                        read: true,
                        write,
                    });
                let error = config::confine_grants(&config, &protected).expect_err(
                    "a grant overlapping the selected private data root must be denied",
                );
                assert_eq!(error.code, ErrorCode::PolicyDenied, "{}", path.display());
            }
        }
    }

    #[test]
    fn selected_data_root_allows_separate_workspace_grant() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        let runtime = root.join("runtime");
        let state = root.join("state");
        let workspace = temp.path().join("workspace");
        for path in [&runtime, &state, &workspace] {
            std::fs::create_dir_all(path).unwrap();
        }
        let protected = protected_runtime_paths(&runtime, &state, Some(&root));
        let mut config = config::Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "workspace".into(),
                path: workspace,
                read: true,
                write: true,
            });
        config::confine_grants(&config, &protected).unwrap();
    }

    #[test]
    fn no_selected_data_root_keeps_existing_runtime_state_protection() {
        let runtime = PathBuf::from("runtime-fixture");
        let state = PathBuf::from("state-fixture");
        assert_eq!(
            protected_runtime_paths(&runtime, &state, None),
            vec![runtime, state]
        );
    }
}

/// The broker's own approval surface. On Windows and Linux, a card that never takes focus, with a
/// status icon, pause and a stop shortcut; it falls back to the modal window if the card cannot
/// start. Elsewhere, the modal approval window.
struct DesktopApprover {
    approver: Arc<dyn Approver>,
    safety: Option<Arc<Safety>>,
    /// The surface that asks how a new project starts. Only the Windows card has one; elsewhere
    /// a project without a policy keeps asking about each operation.
    project_setup: Option<Arc<dyn ProjectSetup>>,
    /// The window where the owner reviews and changes project permissions, opened from the
    /// tray. Windows only.
    permissions: Option<semwright_daemon::permissions_window::PermissionsWindow>,
}

fn desktop_approver() -> Result<DesktopApprover> {
    #[cfg(target_os = "windows")]
    {
        let safety = Arc::new(Safety::default());
        match semwright_daemon::approval_card::windows::start(safety.clone()) {
            Ok(started) => {
                let card = started.card;
                return Ok(DesktopApprover {
                    approver: card.clone(),
                    safety: Some(safety),
                    project_setup: Some(card),
                    permissions: Some(started.permissions),
                });
            }
            Err(error) => {
                tracing::warn!(%error, "approval card unavailable; using the approval window");
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let safety = Arc::new(Safety::default());
        match semwright_daemon::approval_card::linux::start(safety.clone()) {
            Ok(approver) => {
                return Ok(DesktopApprover {
                    approver,
                    safety: Some(safety),
                    project_setup: None,
                    permissions: None,
                });
            }
            Err(error) => {
                tracing::warn!(%error, "approval card unavailable; using the approval window");
            }
        }
    }
    DesktopDialog::validate()?;
    Ok(DesktopApprover {
        approver: Arc::new(DesktopDialog),
        safety: None,
        project_setup: None,
        permissions: None,
    })
}

#[cfg(test)]
mod upstream_token_grant_tests {
    use super::*;

    fn confine(path: &Path, protected: &[PathBuf]) -> Result<()> {
        let mut config = config::Config::default();
        config
            .policy
            .filesystem
            .push(semwright_policy::FilesystemGrant {
                name: "test-scope".into(),
                path: path.to_path_buf(),
                read: true,
                write: false,
            });
        config::confine_grants(&config, protected)
    }

    #[test]
    fn grants_that_reach_stored_tokens_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let base = temp.path().to_path_buf();
        #[cfg(not(windows))]
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let config_dir = base.join("config");
        let workspace = base.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        semwright_platform_services::private_directory(&config_dir).unwrap();
        let registry = config_dir.join("mcp-upstreams.toml");
        assert!(protected_upstream_paths(&registry).unwrap().is_empty());

        // Only the token folder exists, so only it can cause the refusals below.
        semwright_federation::remote::save_token(&registry, "figma", "s3cret").unwrap();
        let secrets = semwright_federation::remote::secret_directory(&registry).unwrap();
        let protected = protected_upstream_paths(&registry).unwrap();
        assert_eq!(protected, vec![secrets.clone()]);

        for path in [&secrets, &config_dir, &base] {
            let error = confine(path, &protected).expect_err("the grant reaches the tokens");
            assert_eq!(error.code, ErrorCode::PolicyDenied, "{}", path.display());
        }
        confine(&workspace, &protected).unwrap();
    }
}

#[cfg(test)]
mod stdin_custody_cli_tests {
    use super::*;

    #[test]
    fn ordinary_cli_does_not_enable_custody() {
        let args = Args::try_parse_from(["semwrightd"]).unwrap();
        assert!(!args.fake);
        #[cfg(feature = "private-host-stdin-custody")]
        assert!(args.stdin_custody.disabled());
        #[cfg(feature = "private-driver-startup-stderr")]
        assert!(args.startup_stderr.disabled());
    }

    #[cfg(not(feature = "private-driver-startup-stderr"))]
    #[test]
    fn startup_stderr_flags_are_absent_from_default_binary() {
        for flag in [
            "--driver-startup-stderr-dir",
            "--driver-startup-stderr-provider",
        ] {
            let error = Args::try_parse_from(["semwrightd", flag, "unused"])
                .err()
                .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
    }

    #[cfg(feature = "private-driver-startup-stderr")]
    #[test]
    fn startup_stderr_cli_requires_explicit_selection_and_rejects_fake() {
        let args = Args::try_parse_from([
            "semwrightd",
            "--driver-startup-stderr-dir",
            "unused",
            "--driver-startup-stderr-provider",
            "driver:fixture",
        ])
        .unwrap();
        assert!(!args.startup_stderr.disabled());
        assert!(
            driver_startup_stderr_custody::Bootstrap::prepare(
                &args.startup_stderr,
                true,
                &[],
                |_| panic!("fake custody cannot load manifests")
            )
            .is_err()
        );
    }

    #[cfg(not(feature = "private-host-stdin-custody"))]
    #[test]
    fn diagnostic_flags_are_absent_from_the_default_binary() {
        for flag in [
            "--host-stdin-custody-dir",
            "--host-stdin-custody-provider",
            "--host-stdin-custody-tool",
        ] {
            let error = Args::try_parse_from(["semwrightd", flag, "unused"])
                .err()
                .unwrap();
            assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
        }
    }

    #[cfg(feature = "private-host-stdin-custody")]
    #[test]
    fn diagnostic_binary_requires_explicit_cli_selection() {
        let args = Args::try_parse_from([
            "semwrightd",
            "--host-stdin-custody-dir",
            "unused",
            "--host-stdin-custody-provider",
            "driver:fixture",
            "--host-stdin-custody-tool",
            "node",
        ])
        .unwrap();
        assert!(!args.stdin_custody.disabled());
        assert!(host_stdin_custody::Bootstrap::prepare(&args.stdin_custody, true, &[]).is_err());
    }
}
