//! MCP federation as a Semwright Provider. Upstream metadata is untrusted data.
pub mod remote;
pub mod review;
pub mod upstreams;
use async_trait::async_trait;
pub use remote::{RemoteAuth, RemoteUpstreamConfig, validate_remote_url};
pub use review::{ReviewStatus, ReviewedRisk, ToolReport, ToolReview};
use rmcp::{
    ClientCacheConfig, ClientHandler, RoleClient, ServiceExt,
    model::{
        CallToolRequest, CallToolRequestParams, ClientRequest, PaginatedRequestParams, ServerResult,
    },
    service::{NotificationContext, Peer, PeerRequestOptions, RunningServiceCancellationToken},
};
use semwright_backend_api::{
    Context, ProvidedCapability, Provider, ProviderInterfaces, ProviderSignal,
};
use semwright_registry::catalog::descriptor_digest;
use semwright_types::{
    CapabilityStatus, CommandDescriptor, Error, ErrorCode, Feature, Idempotency, ProviderIdentity,
    Result, Risk, SourceKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{RwLock, broadcast};
use tokio_util::sync::CancellationToken;
pub use upstreams::{
    UpstreamRegistry, default_upstream_registry_path, load_upstream_registry, new_upstream,
    save_upstream_registry,
};

fn default_timeout() -> u64 {
    30_000
}
fn default_enabled() -> bool {
    true
}
fn default_read_only() -> bool {
    true
}

const MAX_IMPORTED_MCP_TOOLS: usize = 512;
const MAX_MCP_TOOL_LIST_PAGES: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioUpstreamMount {
    pub source: PathBuf,
    pub name: String,
    #[serde(default = "default_read_only")]
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioUpstreamResources {
    #[serde(default = "default_open_files")]
    pub open_files: u64,
    #[serde(default = "default_processes")]
    pub processes: u64,
    #[serde(default = "default_cpu_seconds")]
    pub cpu_seconds: u64,
    #[serde(default = "default_address_space")]
    pub address_space_bytes: u64,
    #[serde(default = "default_file_size")]
    pub file_size_bytes: u64,
}
fn default_open_files() -> u64 {
    128
}
fn default_processes() -> u64 {
    64
}
fn default_cpu_seconds() -> u64 {
    300
}
fn default_address_space() -> u64 {
    2_147_483_648
}
fn default_file_size() -> u64 {
    67_108_864
}
impl Default for StdioUpstreamResources {
    fn default() -> Self {
        Self {
            open_files: default_open_files(),
            processes: default_processes(),
            cpu_seconds: default_cpu_seconds(),
            address_space_bytes: default_address_space(),
            file_size_bytes: default_file_size(),
        }
    }
}
impl StdioUpstreamResources {
    fn validate(&self) -> Result<()> {
        if !(32..=1024).contains(&self.open_files)
            || !(8..=256).contains(&self.processes)
            || !(5..=300).contains(&self.cpu_seconds)
            || !(134_217_728..=4_294_967_296).contains(&self.address_space_bytes)
            || !(1_048_576..=1_073_741_824).contains(&self.file_size_bytes)
        {
            return Err(Error::invalid(
                "Federated MCP resource limit outside sandbox bounds",
            ));
        }
        Ok(())
    }
}
impl StdioUpstreamMount {
    fn validate_definition(&self) -> Result<()> {
        if !self.source.is_absolute()
            || self.name.is_empty()
            || self.name.len() > 64
            || matches!(self.name.as_str(), "." | "..")
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(Error::invalid("Federated MCP mount definition is invalid"));
        }
        Ok(())
    }
    fn validate_source(&self) -> Result<()> {
        self.validate_definition()?;
        let canonical = std::fs::canonicalize(&self.source)?;
        if canonical != self.source
            || self.source == Path::new("/")
            || ["/proc", "/sys", "/dev", "/run"]
                .iter()
                .any(|root| self.source.starts_with(root))
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Federated MCP mount must be canonical and outside runtime/device trees",
            ));
        }
        let metadata = std::fs::metadata(&self.source)?;
        if !(metadata.is_dir() || (self.read_only && metadata.is_file())) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Writable MCP mounts must be directories; read-only mounts may be files",
            ));
        }
        Ok(())
    }
}

/// Owner-controlled configuration for a trusted local stdio MCP executable.
///
/// The executable never inherits the daemon environment. A valid definition is still staged and
/// launched through the platform sandbox; digest pinning alone is not treated as confinement.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioUpstreamConfig {
    pub slug: String,
    pub program: PathBuf,
    /// Lowercase SHA-256 of the executable selected by the owner.
    pub sha256: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Explicit filesystem views for this upstream. They materialize as `/workspace/<name>`.
    #[serde(default)]
    pub mounts: Vec<StdioUpstreamMount>,
    /// Network remains isolated unless both this flag and the daemon-wide gate are enabled.
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub resources: StdioUpstreamResources,
    pub expected_name: Option<String>,
    pub expected_version: Option<String>,
    #[serde(default = "default_timeout")]
    pub request_timeout_ms: u64,
    /// Definition state only. Enabling never grants the corresponding policy scope.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Owner-reviewed risk per tool. Tools without a matching review ask every time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolReview>,
}

impl StdioUpstreamConfig {
    pub fn validate_definition(&self) -> Result<()> {
        ProviderIdentity::external(SourceKind::ExternalMcp, &self.slug, "validation")?;
        self.resources.validate()?;
        review::validate_reviews(&self.tools)?;
        if self.mounts.len() > 16 {
            return Err(Error::invalid("Federated MCP mount count exceeds budget"));
        }
        let mut mount_names = BTreeSet::new();
        for mount in &self.mounts {
            mount.validate_definition()?;
            if !mount_names.insert(mount.name.clone()) {
                return Err(Error::invalid("Federated MCP mount name is duplicated"));
            }
        }
        if !self.program.is_absolute()
            || self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || self.args.len() > 64
            || self
                .args
                .iter()
                .any(|arg| arg.len() > 4096 || arg.contains('\0'))
            || self
                .expected_name
                .as_ref()
                .is_some_and(|v| v.is_empty() || v.len() > 128 || v.chars().any(char::is_control))
            || self
                .expected_version
                .as_ref()
                .is_some_and(|v| v.is_empty() || v.len() > 80 || v.chars().any(char::is_control))
            || !(100..=120_000).contains(&self.request_timeout_ms)
        {
            return Err(Error::invalid(
                "Federated stdio configuration exceeds its bounds",
            ));
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_definition()?;
        #[cfg(unix)]
        if std::fs::canonicalize(&self.program).ok().as_ref() != Some(&self.program) {
            return Err(Error::invalid(
                "Federated stdio executable must be an absolute canonical path",
            ));
        }
        // Windows trust is established by the HANDLE-based platform verifier. Do not
        // canonicalize here: std::fs::canonicalize rewrites DOS paths as \\?\ paths,
        // which are intentionally rejected by the verifier to avoid device-path semantics.
        for mount in &self.mounts {
            mount.validate_source()?;
        }
        let digest = executable_sha256(&self.program)?;
        if digest != self.sha256 {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Federated executable digest does not match owner configuration",
            ));
        }
        Ok(())
    }
}

#[cfg(unix)]
pub fn executable_sha256(program: &std::path::Path) -> Result<String> {
    if !program.is_absolute() || std::fs::canonicalize(program).ok().as_deref() != Some(program) {
        return Err(Error::invalid(
            "Federated stdio executable must be an absolute canonical path",
        ));
    }
    let before = std::fs::symlink_metadata(program)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(program)?;
    let meta = file.metadata()?;
    let uid = meta.uid();
    if !meta.is_file()
        || meta.permissions().mode() & 0o022 != 0
        || meta.len() > 536_870_912
        || (uid != 0 && uid != semwright_protocol::current_uid())
        || meta.dev() != before.dev()
        || meta.ino() != before.ino()
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Federated stdio executable must be stable, root/owner-owned, bounded and not writable by group or others",
        ));
    }
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}
#[cfg(target_os = "windows")]
pub fn executable_sha256(program: &std::path::Path) -> Result<String> {
    if !program.is_absolute() {
        return Err(Error::invalid(
            "Federated Windows stdio executable must use an absolute DOS path",
        ));
    }
    let metadata = std::fs::metadata(program)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 64 * 1024 * 1024 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Federated Windows executable must be a bounded regular file",
        ));
    }
    let bytes = std::fs::read(program)?;
    let digest = hex::encode(Sha256::digest(&bytes));
    let _ = semwright_platform_services::verify_executable(program, &digest)?;
    Ok(digest)
}

#[derive(Clone)]
struct UpstreamClient {
    signals: broadcast::Sender<ProviderSignal>,
}

impl ClientHandler for UpstreamClient {
    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        let _ = self.signals.send(ProviderSignal::CapabilitiesChanged);
    }
}

#[derive(Clone)]
struct ImportedTool {
    upstream_name: String,
    descriptor_sha256: String,
    structured_output: bool,
}

struct StagedFile(PathBuf);
impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn sandbox_helper_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .ok_or_else(|| Error::unavailable("Cannot locate sandbox helper directory"))?
        .join("semwright-sandbox"))
}

fn default_upstream_state() -> Result<PathBuf> {
    Ok(semwright_platform_services::paths()?
        .state
        .join("mcp-upstreams"))
}

fn sandbox_spec(
    config: &StdioUpstreamConfig,
    staged: &Path,
    helper: &Path,
    allow_network: bool,
) -> Result<semwright_platform_api::launch::SandboxSpec> {
    use semwright_platform_api::launch::{
        Mount, MountClass, ResourceLimits, SandboxKind, SandboxSpec,
    };
    if config.network && !allow_network {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "MCP upstream requests network but the daemon-wide MCP network gate is disabled",
        ));
    }
    #[cfg(target_os = "windows")]
    if !config.mounts.is_empty() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows external MCP currently requires the zero-mount AppContainer profile",
        ));
    }
    let mounts = config
        .mounts
        .iter()
        .map(|mount| Mount {
            source: mount.source.clone(),
            class: MountClass::Workspace,
            logical_name: mount.name.clone(),
            read_only: mount.read_only,
            // External MCP filesystem grants are data-only. Executable authority
            // stays explicit and is never inherited from a generic mount.
            execute: false,
        })
        .collect();
    Ok(SandboxSpec {
        kind: SandboxKind::ExternalMcp,
        staged_executable: staged.to_path_buf(),
        helper: helper.to_path_buf(),
        mounts,
        args: config.args.clone(),
        environment: vec![],
        sealed_tools: vec![],
        network: config.network,
        nvidia_gpu: false,
        windows_lpac: Vec::new(),
        limits: Some(ResourceLimits {
            open_files: config.resources.open_files,
            processes: config.resources.processes,
            cpu_seconds: config.resources.cpu_seconds,
            address_space_bytes: config.resources.address_space_bytes,
            file_size_bytes: config.resources.file_size_bytes,
            writable_memory_bytes: None,
        }),
    })
}

fn prepare_upstream_state(state: &Path) -> Result<()> {
    if !state.exists()
        && let Some(parent) = state.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    semwright_platform_services::private_directory(state)
}

fn stage_upstream(
    config: &StdioUpstreamConfig,
    state: &Path,
    helper: &Path,
) -> Result<Arc<StagedFile>> {
    config.validate_definition()?;
    if !semwright_platform_services::sandbox_available(helper) {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "External MCP execution requires the platform sandbox; no unsandboxed fallback",
        ));
    }
    config.validate()?;
    prepare_upstream_state(state)?;
    let bytes = semwright_platform_services::verify_executable(&config.program, &config.sha256)?;
    #[cfg(unix)]
    let staged_path = state.join(format!(
        "mcp-{}-{}",
        config.slug,
        semwright_types::unique_id()
    ));
    #[cfg(target_os = "windows")]
    let staged_path = state.join(format!(
        "mcp-{}-{}.exe",
        config.slug,
        semwright_types::unique_id()
    ));
    let staged = Arc::new(StagedFile(staged_path.clone()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&staged_path)?;
    #[cfg(target_os = "windows")]
    semwright_platform_services::protect_owner_only_file(&staged_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    #[cfg(unix)]
    file.set_permissions(std::fs::Permissions::from_mode(0o500))?;
    drop(file);
    #[cfg(target_os = "windows")]
    let _ = semwright_platform_services::verify_executable(&staged_path, &config.sha256)?;
    Ok(staged)
}

pub struct ExternalMcpProvider {
    identity: ProviderIdentity,
    peer: Peer<RoleClient>,
    imported: RwLock<BTreeMap<String, ImportedTool>>,
    signals: broadcast::Sender<ProviderSignal>,
    closed: CancellationToken,
    service_cancel: Mutex<Option<RunningServiceCancellationToken>>,
    request_timeout: Duration,
    reviews: Vec<ToolReview>,
    server_name: String,
    /// Set for remote upstreams. Cancelling it ends the connection, so the owner of the
    /// provider connects from the start: identity, tool list and reviews.
    lost: Option<CancellationToken>,
    _staged: Option<Arc<StagedFile>>,
}

/// Server identity pins checked right after MCP initialization.
fn check_server_identity(
    peer: &Peer<RoleClient>,
    expected_name: Option<&String>,
    expected_version: Option<&String>,
) -> Result<(String, String)> {
    let info = peer
        .peer_info()
        .ok_or_else(|| Error::new(ErrorCode::ProtocolMismatch, "MCP server info missing"))?;
    let server_info = info.server_info.as_ref().ok_or_else(|| {
        Error::new(
            ErrorCode::ProtocolMismatch,
            "MCP implementation identity missing",
        )
    })?;
    if expected_name.is_some_and(|name| name != &server_info.name)
        || expected_version.is_some_and(|version| version != &server_info.version)
    {
        return Err(Error::new(
            ErrorCode::ProtocolMismatch,
            "MCP server identity does not match owner configuration",
        ));
    }
    Ok((server_info.name.clone(), server_info.version.clone()))
}

/// Turn off the library's response cache, which is on by default. It would answer
/// `tools/list` from memory for as long as the server's `ttlMs` says, and with an expired
/// list when the server is down, so a changed tool could run under its old review.
async fn always_ask_the_server(peer: &Peer<RoleClient>) {
    peer.set_response_cache_config(ClientCacheConfig::disabled())
        .await;
}

/// Build the HTTP client used for remote upstreams: the operating system's certificate
/// store, no redirects at all (a moved endpoint is an owner decision, not a server's), and
/// bounded connection setup.
fn remote_http_client() -> Result<reqwest_mcp::Client> {
    // reqwest is built without a bundled crypto provider; use ring, as the rest of the
    // workspace does. Installing fails harmlessly when a provider is already set.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest_mcp::Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(reqwest_mcp::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .no_proxy()
        .build()
        .map_err(|_| Error::unavailable("Unable to build the remote MCP HTTP client"))
}

impl ExternalMcpProvider {
    /// Connect an owner-selected executable using the platform sandbox with network denied.
    pub async fn connect_trusted_stdio(config: StdioUpstreamConfig) -> Result<Arc<Self>> {
        let state = default_upstream_state()?;
        let helper = sandbox_helper_path()?;
        Self::connect_sandboxed_stdio(config, &state, &helper, false).await
    }

    /// Connect an owner-selected executable only after verified staging and sandbox setup.
    pub async fn connect_sandboxed_stdio(
        config: StdioUpstreamConfig,
        state: &Path,
        helper: &Path,
        allow_network: bool,
    ) -> Result<Arc<Self>> {
        let staged = stage_upstream(&config, state, helper)?;
        let (signals, _) = broadcast::channel(32);
        let handler = UpstreamClient {
            signals: signals.clone(),
        };
        let spec = sandbox_spec(&config, &staged.0, helper, allow_network)?;
        let mut child = semwright_platform_services::sandbox_spawn(&spec)?;
        let output = child.take_stdout()?;
        let input = child.take_stdin()?;
        let service = tokio::time::timeout(Duration::from_secs(10), handler.serve((output, input)))
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "MCP initialization timed out"))?
            .map_err(|_| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "MCP initialization or protocol negotiation failed",
                )
            })?;
        let peer = service.peer().clone();
        always_ask_the_server(&peer).await;
        let (server_name, server_version) = check_server_identity(
            &peer,
            config.expected_name.as_ref(),
            config.expected_version.as_ref(),
        )?;
        let mut identity =
            ProviderIdentity::external(SourceKind::ExternalMcp, &config.slug, &server_version)?;
        identity.origin = format!("sandboxed-stdio-sha256:{}", config.sha256);
        identity.validate_external()?;
        let closed = CancellationToken::new();
        let cancel = service.cancellation_token();
        let provider = Arc::new(Self {
            identity,
            peer,
            imported: RwLock::new(BTreeMap::new()),
            signals: signals.clone(),
            closed: closed.clone(),
            service_cancel: Mutex::new(Some(cancel)),
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            reviews: config.tools.clone(),
            server_name: server_name.chars().take(128).collect(),
            lost: None,
            _staged: Some(staged),
        });
        tokio::spawn(async move {
            tokio::select! {
                _ = service.waiting() => {}
                _ = child.wait() => {}
            }
            let _ = child.kill().await;
            closed.cancel();
            let _ = signals.send(ProviderSignal::Disconnected);
        });
        if let Err(error) = provider.refresh_tools().await {
            let _ = provider.shutdown().await;
            return Err(error);
        }
        Ok(provider)
    }

    /// Connect an owner-configured remote upstream over Streamable HTTP.
    ///
    /// `token` is required exactly when the definition uses bearer authentication.
    pub async fn connect_remote(
        config: RemoteUpstreamConfig,
        token: Option<zeroize::Zeroizing<String>>,
    ) -> Result<Arc<Self>> {
        use rmcp::transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        };
        config.validate()?;
        let url = validate_remote_url(&config.url)?;
        let mut transport_config = StreamableHttpClientTransportConfig::with_uri(url.as_str())
            .max_concurrent_requests(8)
            // The library would open a new session and send the call again by itself, on a
            // server whose name and tools nobody has checked. End the connection instead.
            .reinit_on_expired_session(false);
        match (config.auth, token) {
            (RemoteAuth::None, None) => {}
            (RemoteAuth::Bearer, Some(token)) => {
                transport_config = transport_config.auth_header(token.as_str());
            }
            (RemoteAuth::None, Some(_)) | (RemoteAuth::Bearer, None) => {
                return Err(Error::invalid(
                    "Remote MCP authentication does not match its definition",
                ));
            }
        }
        let transport =
            StreamableHttpClientTransport::with_client(remote_http_client()?, transport_config);
        let (signals, _) = broadcast::channel(32);
        let handler = UpstreamClient {
            signals: signals.clone(),
        };
        let service = tokio::time::timeout(Duration::from_secs(15), handler.serve(transport))
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "MCP initialization timed out"))?
            .map_err(|_| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Remote MCP server did not complete initialization; check the URL, that the server is running and its token",
                )
            })?;
        let peer = service.peer().clone();
        always_ask_the_server(&peer).await;
        let (server_name, server_version) = check_server_identity(
            &peer,
            config.expected_name.as_ref(),
            config.expected_version.as_ref(),
        )?;
        let mut identity =
            ProviderIdentity::external(SourceKind::ExternalMcp, &config.slug, &server_version)?;
        identity.origin = format!("remote-mcp:{}", remote::remote_origin(&url));
        identity.validate_external()?;
        let closed = CancellationToken::new();
        let lost = CancellationToken::new();
        let cancel = service.cancellation_token();
        let cancel_lost = service.cancellation_token();
        let provider = Arc::new(Self {
            identity,
            peer,
            imported: RwLock::new(BTreeMap::new()),
            signals: signals.clone(),
            closed: closed.clone(),
            service_cancel: Mutex::new(Some(cancel)),
            request_timeout: Duration::from_millis(config.request_timeout_ms),
            reviews: config.tools.clone(),
            server_name: server_name.chars().take(128).collect(),
            lost: Some(lost.clone()),
            _staged: None,
        });
        tokio::spawn(async move {
            let waiting = service.waiting();
            tokio::pin!(waiting);
            tokio::select! {
                _ = &mut waiting => {}
                _ = lost.cancelled() => {
                    cancel_lost.cancel();
                    let _ = waiting.await;
                }
            }
            closed.cancel();
            let _ = signals.send(ProviderSignal::Disconnected);
        });
        if let Err(error) = provider.refresh_tools().await {
            let _ = provider.shutdown().await;
            return Err(error);
        }
        Ok(provider)
    }

    /// Name the server reported at initialization. Untrusted.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// The upstream's current tools as the owner reviews them. Text is untrusted.
    pub async fn tool_reports(&self) -> Result<Vec<ToolReport>> {
        let tools = tokio::time::timeout(Duration::from_secs(10), self.list_tools_bounded())
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "MCP tools/list timed out"))??;
        Ok(tools
            .iter()
            .map(|tool| review::report(tool, &self.reviews))
            .collect())
    }

    fn safe_description(remote: Option<&str>, upstream: &str) -> String {
        let text: String = remote
            .unwrap_or("No upstream description supplied")
            .chars()
            .map(|c| if c.is_control() { '�' } else { c })
            .take(8_000)
            .collect();
        format!("Imported MCP tool {upstream:?}. Remote description (untrusted data): {text}")
    }

    fn capability_name(&self, upstream: &str) -> Result<String> {
        if upstream.is_empty() || upstream.len() > 128 || upstream.chars().any(char::is_control) {
            return Err(Error::invalid("MCP tool name exceeds its bounds"));
        }
        let digest = hex::encode(Sha256::digest(upstream.as_bytes()));
        let mut normalized = String::new();
        for ch in upstream.chars() {
            let ch = ch.to_ascii_lowercase();
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                normalized.push(ch);
            } else {
                normalized.push('-');
            }
        }
        while normalized.contains("--") {
            normalized = normalized.replace("--", "-");
        }
        let normalized = normalized.trim_matches('-');
        let normalized = if normalized.is_empty() {
            "tool"
        } else {
            normalized
        };
        let suffix_budget = 128usize
            .saturating_sub(self.identity.namespace.len())
            .saturating_sub(13);
        if suffix_budget < 1 {
            return Err(Error::invalid("MCP provider namespace is too long"));
        }
        let prefix: String = normalized.chars().take(suffix_budget).collect();
        Ok(format!(
            "{}{}-{}",
            self.identity.namespace,
            prefix,
            &digest[..12]
        ))
    }

    async fn list_tools_bounded(&self) -> Result<Vec<rmcp::model::Tool>> {
        let mut tools = Vec::new();
        let mut cursor = None;
        let mut seen_cursors = BTreeSet::new();
        for _ in 0..MAX_MCP_TOOL_LIST_PAGES {
            let result = self
                .peer
                .list_tools(Some(PaginatedRequestParams::default().with_cursor(cursor)))
                .await
                .map_err(|_| Error::new(ErrorCode::BackendFailed, "MCP tools/list failed"))?;
            if result.tools.len() > MAX_IMPORTED_MCP_TOOLS.saturating_sub(tools.len()) {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "MCP upstream exceeds the bounded tool catalog",
                ));
            }
            tools.extend(result.tools);
            let Some(next_cursor) = result.next_cursor else {
                return Ok(tools);
            };
            if !seen_cursors.insert(next_cursor.clone()) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "MCP upstream repeated a tools/list cursor",
                ));
            }
            cursor = Some(next_cursor);
        }
        Err(Error::new(
            ErrorCode::ResourceExhausted,
            "MCP upstream exceeds the tools/list page budget",
        ))
    }

    async fn refresh_tools(&self) -> Result<Vec<ProvidedCapability>> {
        let tools = tokio::time::timeout(Duration::from_secs(10), self.list_tools_bounded())
            .await
            .map_err(|_| Error::new(ErrorCode::Timeout, "MCP tools/list timed out"))??;
        let mut names = BTreeSet::new();
        let mut capabilities = Vec::with_capacity(tools.len());
        let mut imported = BTreeMap::new();
        for tool in tools {
            let upstream = tool.name.to_string();
            if !names.insert(upstream.clone()) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "MCP upstream returned duplicate tool names",
                ));
            }
            let name = self.capability_name(&upstream)?;
            let input_schema = Value::Object((*tool.input_schema).clone());
            let output_schema = tool
                .output_schema
                .as_ref()
                .map(|schema| Value::Object((**schema).clone()))
                .unwrap_or_else(|| json!({}));
            // Only an owner review pinned to this exact tool definition lowers risk.
            // Upstream annotations alone never do.
            let (reviewed, _) = review::effective_risk(&tool, &self.reviews);
            let risk = reviewed.map_or(Risk::PrivilegeSensitive, ReviewedRisk::risk);
            let idempotency =
                reviewed.map_or(Idempotency::NonIdempotent, ReviewedRisk::idempotency);
            let descriptor = CommandDescriptor {
                name: name.clone(),
                version: self.identity.version.clone(),
                description: Self::safe_description(tool.description.as_deref(), &upstream),
                input_schema,
                output_schema,
                requires: vec![self.identity.id.clone()],
                risk,
                idempotency,
                timeout_ms: self.request_timeout.as_millis() as u64,
                dry_run: false,
                interactive_consent: risk.sensitive(),
                backends: vec![self.identity.id.clone()],
            };
            let digest = descriptor_digest(&descriptor)?;
            imported.insert(
                name,
                ImportedTool {
                    upstream_name: upstream.clone(),
                    descriptor_sha256: digest,
                    structured_output: tool.output_schema.is_some(),
                },
            );
            let mut tags = vec!["mcp".into(), "external".into()];
            if reviewed.is_some() {
                tags.push("owner-reviewed".into());
            }
            capabilities.push(ProvidedCapability {
                descriptor,
                aliases: vec![upstream],
                tags,
                object_types: vec![],
            });
        }
        *self.imported.write().await = imported;
        Ok(capabilities)
    }

    /// End a remote connection that cannot be trusted or used any more. Leaving it open would
    /// keep a provider that fails until the broker restarts.
    fn disconnect_remote(&self) {
        if let Some(lost) = &self.lost {
            lost.cancel();
        }
    }

    /// Check a remote upstream's tools right before a call. A server can be replaced behind
    /// the same address at any time, and one without sessions gives no sign of it.
    async fn confirm_current(&self, descriptor: &CommandDescriptor) -> Result<()> {
        if self.lost.is_none() {
            return Ok(());
        }
        if let Err(error) = self.refresh_tools().await {
            // A slow server may be busy with another call; closing would cut that call off.
            if error.code == ErrorCode::Timeout {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "The MCP server did not list its tools in time, so nothing was sent; it may be busy",
                ));
            }
            self.disconnect_remote();
            return Err(Error::unavailable(
                "The MCP server stopped answering or was restarted, so nothing was sent. Semwright connects again and checks its tools; try again shortly",
            ));
        }
        let digest = descriptor_digest(descriptor)?;
        let current = self
            .imported
            .read()
            .await
            .get(&descriptor.name)
            .is_some_and(|tool| tool.descriptor_sha256 == digest);
        if !current {
            let _ = self.signals.send(ProviderSignal::CapabilitiesChanged);
            return Err(Error::new(
                ErrorCode::Conflict,
                "The MCP server changed this tool since it was listed, so nothing was sent; rediscover it before executing",
            ));
        }
        Ok(())
    }

    fn transport_error(message: &'static str) -> Error {
        Error::new(ErrorCode::BackendFailed, message).uncertain()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpstreamDoctor {
    pub provider: String,
    pub namespace: String,
    pub server_version: String,
    pub capabilities: usize,
}

async fn doctor_provider(provider: Arc<ExternalMcpProvider>) -> Result<UpstreamDoctor> {
    let result = async {
        let capabilities = Provider::capabilities(provider.as_ref()).await?;
        Ok(UpstreamDoctor {
            provider: provider.identity.id.clone(),
            namespace: provider.identity.namespace.clone(),
            server_version: provider.identity.version.clone(),
            capabilities: capabilities.len(),
        })
    }
    .await;
    finish(provider, result).await
}

async fn finish<T>(provider: Arc<ExternalMcpProvider>, result: Result<T>) -> Result<T> {
    let shutdown = Provider::shutdown(provider.as_ref()).await;
    match (result, shutdown) {
        (Ok(result), Ok(())) => Ok(result),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

/// Connect a remote upstream, list its tools, and disconnect.
pub async fn doctor_remote(
    config: RemoteUpstreamConfig,
    token: Option<zeroize::Zeroizing<String>>,
) -> Result<UpstreamDoctor> {
    doctor_provider(ExternalMcpProvider::connect_remote(config, token).await?).await
}

/// What an upstream offers, for the owner to review. Text is untrusted.
#[derive(Debug, Clone, Serialize)]
pub struct UpstreamReview {
    pub server_name: String,
    pub server_version: String,
    pub tools: Vec<ToolReport>,
}

async fn review_provider(provider: Arc<ExternalMcpProvider>) -> Result<UpstreamReview> {
    let result = provider.tool_reports().await.map(|tools| UpstreamReview {
        server_name: provider.server_name.clone(),
        server_version: provider.identity.version.clone(),
        tools,
    });
    finish(provider, result).await
}

/// Connect a remote upstream and report its tools for owner review.
pub async fn review_remote(
    config: RemoteUpstreamConfig,
    token: Option<zeroize::Zeroizing<String>>,
) -> Result<UpstreamReview> {
    review_provider(ExternalMcpProvider::connect_remote(config, token).await?).await
}

/// Launch a stdio upstream in its sandbox and report its tools for owner review.
pub async fn review_stdio(config: StdioUpstreamConfig) -> Result<UpstreamReview> {
    let state = default_upstream_state()?;
    let helper = sandbox_helper_path()?;
    review_provider(
        ExternalMcpProvider::connect_sandboxed_stdio(config, &state, &helper, false).await?,
    )
    .await
}

pub async fn doctor_stdio(config: StdioUpstreamConfig) -> Result<UpstreamDoctor> {
    let state = default_upstream_state()?;
    let helper = sandbox_helper_path()?;
    doctor_stdio_with_sandbox(config, &state, &helper, false).await
}

pub async fn doctor_stdio_with_sandbox(
    config: StdioUpstreamConfig,
    state: &Path,
    helper: &Path,
    allow_network: bool,
) -> Result<UpstreamDoctor> {
    doctor_provider(
        ExternalMcpProvider::connect_sandboxed_stdio(config, state, helper, allow_network).await?,
    )
    .await
}

#[async_trait]
impl Provider for ExternalMcpProvider {
    fn identity(&self) -> &ProviderIdentity {
        &self.identity
    }

    fn supports(&self, command: &str) -> bool {
        if self.closed.is_cancelled() || self.peer.is_transport_closed() {
            return false;
        }
        self.imported
            .try_read()
            .is_ok_and(|tools| tools.contains_key(command))
    }

    async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        self.refresh_tools().await
    }

    fn invalidated(&self) {
        self.disconnect_remote();
    }

    async fn probe(&self) -> Vec<Feature> {
        let usable = !self.closed.is_cancelled() && !self.peer.is_transport_closed();
        self.imported
            .read()
            .await
            .keys()
            .take(512)
            .map(|name| Feature {
                backend: self.identity.id.clone(),
                capability: name.clone(),
                status: if usable {
                    CapabilityStatus::Supported
                } else {
                    CapabilityStatus::Unavailable
                },
                reason: "Owner-configured external MCP provider operation".into(),
                remediation:
                    "Inspect the MCP provider connection; availability is not authorization".into(),
            })
            .collect()
    }

    fn interfaces(&self) -> ProviderInterfaces {
        ProviderInterfaces {
            dynamic_capabilities: true,
            cooperative_cancellation: true,
            events: true,
            progress: false,
            artifacts: false,
            health: true,
            native_refs: false,
        }
    }

    fn events(&self) -> Option<broadcast::Receiver<ProviderSignal>> {
        Some(self.signals.subscribe())
    }

    fn closed(&self) -> Option<CancellationToken> {
        Some(self.closed.clone())
    }

    async fn execute(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
    ) -> Result<Value> {
        self.confirm_current(descriptor).await?;
        let imported = self
            .imported
            .read()
            .await
            .get(&descriptor.name)
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Conflict,
                    "Imported MCP tool is no longer current",
                )
            })?;
        if descriptor_digest(descriptor)? != imported.descriptor_sha256 {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Imported MCP tool descriptor changed; rediscover before executing",
            ));
        }
        let arguments = args
            .as_object()
            .cloned()
            .ok_or_else(|| Error::invalid("MCP tool arguments must be a JSON object"))?;
        let params = CallToolRequestParams::new(imported.upstream_name).with_arguments(arguments);
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let mut handle = self
            .peer
            .send_cancellable_request(request, PeerRequestOptions::no_options())
            .await
            .map_err(|_| Self::transport_error("MCP tools/call could not be dispatched"))?;
        let response = tokio::select! {
            response = &mut handle.rx => {
                response
                    .map_err(|_| Self::transport_error("MCP tools/call response channel closed"))?
                    .map_err(|_| Self::transport_error("MCP tools/call failed"))?
            }
            _ = context.cancellation.cancelled() => {
                let _ = handle.cancel(Some("Semwright command cancelled".into())).await;
                return Err(Error::new(
                    ErrorCode::Cancelled,
                    "MCP tool call cancelled; inspect upstream state before retrying",
                ).uncertain());
            }
        };
        let result = match response {
            ServerResult::CallToolResult(result) => result,
            ServerResult::InputRequiredResult(_) => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Federated MCP input-required rounds are not enabled",
                ));
            }
            ServerResult::CreateTaskResult(_) => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Federated MCP task results are not enabled yet",
                ));
            }
            _ => {
                return Err(Self::transport_error(
                    "MCP tools/call returned an unexpected response",
                ));
            }
        };
        if result.is_error == Some(true) {
            return Err(Error::new(
                ErrorCode::BackendFailed,
                "Upstream MCP tool reported an error",
            )
            .uncertain());
        }
        if imported.structured_output {
            return result.structured_content.ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Upstream MCP tool omitted required structuredContent",
                )
                .uncertain()
            });
        }
        Ok(result
            .structured_content
            .unwrap_or_else(|| serde_json::to_value(result.content).unwrap_or_else(|_| json!([]))))
    }

    async fn shutdown(&self) -> Result<()> {
        let cancel = self
            .service_cancel
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "MCP shutdown lock poisoned"))?
            .take();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if !self.closed.is_cancelled()
            && tokio::time::timeout(Duration::from_secs(4), self.closed.cancelled())
                .await
                .is_err()
        {
            return Err(Error::new(
                ErrorCode::Timeout,
                "MCP child transport did not close within the shutdown budget",
            ));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod staging_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn upstream_state_creates_private_missing_parent() {
        let root = tempfile::tempdir().unwrap();
        let state = root
            .path()
            .join("fresh-xdg-state")
            .join("semwright")
            .join("mcp-upstreams");
        prepare_upstream_state(&state).unwrap();
        assert_eq!(
            std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(state.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}
