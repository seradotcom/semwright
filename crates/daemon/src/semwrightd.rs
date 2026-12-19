mod recovery;

use clap::Parser;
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
#[cfg(unix)]
use semwright_protocol::{current_uid, private_directory};
use semwright_protocol::{default_endpoint, runtime_directory};
use semwright_types::*;
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};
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
    let runtime = runtime_directory()?;
    let socket = match args.socket {
        Some(path) => path,
        None => default_endpoint(if args.fake { "fake" } else { "broker" })?,
    };
    let config = config::load(args.config.as_deref())?;
    let max_sessions = config.max_sessions;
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
    let mut upstream_slugs = BTreeSet::new();
    if upstreams
        .iter()
        .any(|entry| !upstream_slugs.insert(entry.slug.clone()))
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
    let mut protected = vec![runtime.clone(), state.clone()];
    if let Some(path) = &args.config {
        protected.push(path.clone());
    }
    if let Some(path) = &upstream_registry_path
        && path.exists()
    {
        protected.push(path.clone());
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
    config::confine_grants(&config, &protected)?;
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
    let approver: Arc<dyn Approver> = if args.approval_console {
        Arc::new(Console)
    } else if args.approval_dialog {
        let window: Arc<dyn Approver> = match desktop_approver() {
            Ok((approver, controls)) => {
                safety = controls;
                approver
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
    broker.configure_project_graphs(
        &state.join("projects"),
        semwright_platform_services::current_user_principal()?,
    )?;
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
    for path in &config.drivers {
        let manifest = config::driver_manifest(path)?;
        let recovery_manifest = config.driver_recovery.then(|| manifest.clone());
        let provider = DriverProvider::connect_with_gpu(
            manifest,
            &state.join("drivers"),
            &sandbox_helper,
            &config.policy.filesystem,
            config.driver_network,
            config.driver_nvidia_gpu,
        )
        .await?;
        let provider: Arc<dyn semwright_backend_api::Provider> = provider;
        broker.mount_provider(provider.clone()).await?;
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
    if args.fake && !upstreams.is_empty() {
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
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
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
    tracing::info!(
        fake = args.fake,
        "broker ready; authorization defaults deny side effects"
    );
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
    for task in recovery_tasks {
        task.abort();
    }
    drop(platform_keepalive);
    result
}

/// The broker's own approval surface. On Windows, a card that never takes focus, with a tray
/// indicator, pause and a stop shortcut; it falls back to the modal window if the card cannot
/// start. Elsewhere, the modal approval window.
type DesktopApprover = (Arc<dyn Approver>, Option<Arc<Safety>>);

fn desktop_approver() -> Result<DesktopApprover> {
    #[cfg(target_os = "windows")]
    {
        let safety = Arc::new(Safety::default());
        match semwright_daemon::approval_card::windows::start(safety.clone()) {
            Ok(card) => return Ok((Arc::new(card), Some(safety))),
            Err(error) => {
                tracing::warn!(%error, "approval card unavailable; using the approval window");
            }
        }
    }
    DesktopDialog::validate()?;
    Ok((Arc::new(DesktopDialog), None))
}
