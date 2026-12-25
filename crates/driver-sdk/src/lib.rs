//! Versioned application-driver contract. Drivers are providers; this crate has no broker or MCP authority.

pub mod continuity;
mod operation_permit;
use async_trait::async_trait;
pub use operation_permit::{OperationPermit, OperationPermitGuard};
use operation_permit::{
    PermitChannel, PermitChannelCloseGuard, PermitInvocation, PermitInvocationCloseGuard,
};
use semwright_platform_api::launch::{
    HOST_TOOL_ARG_PREFIX, MountClass, SANDBOX_MOUNTS_ENV, SANDBOX_TOOLS_ENV,
    decode_materialized_mounts, decode_materialized_tools,
};
pub use semwright_platform_api::launch::{NVIDIA_BLENDER_EXECUTABLE, WindowsLpacCapability};
use semwright_protocol::{read_frame, write_frame};
use semwright_types::provider::canonical_slug;
use semwright_types::{
    CommandDescriptor, DeviceToken, Error, ErrorCode, JobArtifact, JobProgress, NativeTarget,
    PairingAnswer, PairingPrompt, ProviderIdentity, Result, SourceKind, unique_id,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::Arc,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

pub const DRIVER_MANIFEST_VERSION: u32 = 1;
pub const DRIVER_PROTOCOL_MIN_VERSION: u32 = 1;
pub const DRIVER_PROTOCOL_VERSION: u32 = 9;
pub const DRIVER_PROTOCOL_OPERATION_PERMITS: u32 = 9;

const MAX_TOOL_ARGS: usize = 32;
const MAX_TOOL_ARG_BYTES: usize = 4 * 1024;
const MAX_TOOL_STDIN_BYTES: usize = 64 * 1024;
const MAX_TOOL_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_TOOL_SESSION_FRAME_BYTES: usize = 256 * 1024;
/// How long the Host may take to start a session. Before the program runs, Windows gives the
/// sandbox access to every file of its folders, thousands for one application, and a slow disk
/// needs many seconds for that. The request that needs the session still ends at its own limit.
const TOOL_SESSION_START: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_TOOL_TIMEOUT_MS: u64 = 30_000;
pub const MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS: u64 = 300_000;
const MAX_TOOL_JOB_TIMEOUT_MS: u64 = 3_600_000;
/// Address space a Host-mediated tool may reserve under a declared workload.
pub const MAX_TOOL_RESERVED_ADDRESS_SPACE_BYTES: u64 = 256 * 1024 * 1024 * 1024;
/// Largest file a Host-mediated tool may write under a declared workload.
pub const MAX_TOOL_WORKLOAD_FILE_SIZE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Longest time a persistent runtime-tool session may stay without a request.
pub const MAX_TOOL_SESSION_IDLE: std::time::Duration =
    std::time::Duration::from_secs(7 * 24 * 3_600);

fn runtime_mount(class: MountClass, logical_name: &str) -> Result<PathBuf> {
    if logical_name.is_empty()
        || logical_name.len() > 255
        || logical_name.chars().any(char::is_control)
    {
        return Err(Error::invalid("Invalid sandbox mount name"));
    }

    match std::env::var(SANDBOX_MOUNTS_ENV) {
        Ok(encoded) => {
            let mounts = decode_materialized_mounts(&encoded)?;
            mounts
                .into_iter()
                .find(|mount| mount.class == class && mount.logical_name == logical_name)
                .map(|mount| PathBuf::from(mount.path))
                .ok_or_else(|| Error::unavailable("Requested sandbox mount was not materialized"))
        }
        Err(std::env::VarError::NotPresent) => {
            #[cfg(unix)]
            {
                let prefix = match class {
                    MountClass::Workspace => "/workspace",
                    MountClass::SystemConfig => "/etc",
                    MountClass::Secret => "/run/secrets",
                };
                Ok(Path::new(prefix).join(logical_name))
            }
            #[cfg(not(unix))]
            {
                let _ = class;
                Err(Error::unavailable(
                    "Sandbox mount table is required on this platform",
                ))
            }
        }
        Err(std::env::VarError::NotUnicode(_)) => Err(Error::invalid(
            "Sandbox mount table must be valid UTF-8 JSON",
        )),
    }
}

/// Resolve an owner-granted workspace root as materialized by the current platform sandbox.
pub fn workspace_mount(logical_name: &str) -> Result<PathBuf> {
    runtime_mount(MountClass::Workspace, logical_name)
}

/// Resolve a read-only system-configuration root as materialized by the current platform sandbox.
pub fn system_config_mount(logical_name: &str) -> Result<PathBuf> {
    runtime_mount(MountClass::SystemConfig, logical_name)
}

fn valid_tool_name(name: &str) -> bool {
    canonical_slug(name) && name.len() <= 64 && !name.starts_with("semwright-internal-")
}

/// Validate an executable path already supplied by a Host typed tool argument.
/// Closed tool entrypoints use the required materialized table, without runtime
/// discovery or the legacy filesystem fallback. This does not grant authority
/// to launch a tool outside the enclosing Host sandbox invocation.
pub fn validate_materialized_tool_argument(name: &str, path: &Path) -> Result<()> {
    let encoded = std::env::var(SANDBOX_TOOLS_ENV)
        .map_err(|_| Error::unavailable("Host materialized tool table is required"))?;
    validate_materialized_tool_argument_table(&encoded, name, path)
}

fn validate_materialized_tool_argument_table(encoded: &str, name: &str, path: &Path) -> Result<()> {
    if !valid_tool_name(name) {
        return Err(Error::invalid("Invalid sandbox tool name"));
    }
    if decode_materialized_tools(encoded)?
        .iter()
        .any(|tool| tool.name == name && Path::new(&tool.path) == path)
    {
        Ok(())
    } else {
        Err(Error::new(
            ErrorCode::PermissionDenied,
            "Tool argument differs from the Host-materialized dependency",
        ))
    }
}

/// Resolve one Host-verified executable tool as materialized by the current platform sandbox.
pub fn tool_path(name: &str) -> Result<PathBuf> {
    if !valid_tool_name(name) {
        return Err(Error::invalid("Invalid sandbox tool name"));
    }
    match std::env::var(SANDBOX_TOOLS_ENV) {
        Ok(encoded) => decode_materialized_tools(&encoded)?
            .into_iter()
            .find(|tool| tool.name == name)
            .map(|tool| PathBuf::from(tool.path))
            .ok_or_else(|| Error::unavailable("Requested sandbox tool was not materialized")),
        Err(std::env::VarError::NotPresent) => {
            #[cfg(unix)]
            {
                let path = Path::new("/plugin/tools").join(name);
                if path.is_file() {
                    Ok(path)
                } else {
                    Err(Error::unavailable(
                        "Requested sandbox tool was not materialized",
                    ))
                }
            }
            #[cfg(not(unix))]
            {
                Err(Error::unavailable(
                    "Sandbox tool table is required on this platform",
                ))
            }
        }
        Err(std::env::VarError::NotUnicode(_)) => Err(Error::invalid(
            "Sandbox tool table must be valid UTF-8 JSON",
        )),
    }
}

/// Platform-independent execution strategy for an owner-pinned secondary runtime tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeToolMode {
    /// The Host materialized the verified executable inside the driver sandbox.
    Materialized,
    /// The driver must ask Driver Host to execute the verified tool on its behalf.
    HostMediated,
}

/// Execute an already Host-materialized runtime during a lifecycle callback.
///
/// Linux protocol-v4 materialized profiles sometimes need a fresh native read
/// from `Driver::validate_native_ref`, which intentionally has no execution
/// context. This entrypoint reuses the same bounded I/O, cancellation and owned
/// process-group cleanup as `DriverExecutionContext::execute_runtime_tool`.
///
/// It requires the explicit Host-materialized tool table, with no filesystem
/// discovery fallback. It creates no permission, Broker invocation, or evidence
/// authority. Callers must not use it as a downgrade from Host-mediated profiles.
/// Other platforms remain unsupported, not silently unsandboxed.
/// Errors after process launch must be treated as uncertain by mutating callers.
pub async fn execute_materialized_runtime_tool(
    name: &str,
    args: Vec<String>,
    stdin: Vec<u8>,
    timeout: std::time::Duration,
    cwd: Option<&RuntimeToolCwd>,
    cancellation: CancellationToken,
) -> Result<ToolExecutionOutput> {
    let milliseconds = u64::try_from(timeout.as_millis())
        .map_err(|_| Error::invalid("Runtime timeout exceeds bounded contract"))?;
    validate_runtime_tool_execute_request(name, &args, &stdin, milliseconds, cwd)?;
    if cancellation.is_cancelled() {
        return Err(Error::new(
            ErrorCode::Cancelled,
            "Runtime cancelled before launch",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let path = tool_path(name)?;
        validate_materialized_tool_argument(name, &path)?;
        execute_materialized_tool(name, args, stdin, timeout, cwd, cancellation).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(Error::new(
            ErrorCode::Unsupported,
            "Materialized lifecycle runtimes require the Linux isolated profile",
        ))
    }
}

async fn execute_materialized_tool(
    name: &str,
    args: Vec<String>,
    stdin: Vec<u8>,
    timeout: std::time::Duration,
    cwd: Option<&RuntimeToolCwd>,
    cancellation: CancellationToken,
) -> Result<ToolExecutionOutput> {
    let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
        Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime tool timeout exceeds protocol bounds",
        )
    })?;
    validate_tool_execute_request(name, &args, &stdin, timeout_ms)?;
    let path = tool_path(name)?;
    let working_directory = if let Some(cwd) = cwd {
        cwd.validate()?;
        let mut directory = workspace_mount(&cwd.mount)?;
        if !cwd.relative.is_empty() {
            directory.push(&cwd.relative);
        }
        let metadata = std::fs::metadata(&directory)
            .map_err(|_| Error::unavailable("Runtime tool working directory is unavailable"))?;
        if !metadata.is_dir() {
            return Err(Error::invalid(
                "Runtime tool working directory is not a directory",
            ));
        }
        Some(directory)
    } else {
        None
    };

    let mut command = tokio::process::Command::new(path);
    command
        .args(args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(directory) = working_directory {
        command.current_dir(directory);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().process_group(0);
    }
    let mut child = command
        .spawn()
        .map_err(|_| Error::unavailable("Materialized runtime tool could not be launched"))?;
    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::unavailable("Runtime tool stdin is unavailable"))?;
    let owned_pid = child.id();
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::unavailable("Runtime tool stdout is unavailable"))?;
    let child_stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::unavailable("Runtime tool stderr is unavailable"))?;

    let execution = async {
        if !stdin.is_empty() {
            child_stdin.write_all(&stdin).await?;
        }
        child_stdin.shutdown().await?;
        drop(child_stdin);

        let read_stdout = async move {
            let mut bytes = Vec::new();
            child_stdout
                .take((MAX_TOOL_OUTPUT_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let read_stderr = async move {
            let mut bytes = Vec::new();
            child_stderr
                .take((MAX_TOOL_OUTPUT_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await?;
            Ok::<_, std::io::Error>(bytes)
        };
        let (stdout, stderr) = tokio::try_join!(read_stdout, read_stderr)?;
        if stdout.len() > MAX_TOOL_OUTPUT_BYTES || stderr.len() > MAX_TOOL_OUTPUT_BYTES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Materialized runtime tool output exceeds protocol bounds",
            ));
        }
        let status = child.wait().await?;
        let output = ToolExecutionOutput {
            exit_code: status.code().unwrap_or(-1),
            stdout,
            stderr,
        };
        output.validate()?;
        Ok(output)
    };

    let result = tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(Error::new(
            ErrorCode::Cancelled,
            "Runtime tool execution cancelled",
        )),
        result = tokio::time::timeout(timeout, execution) => match result {
            Ok(result) => result,
            Err(_) => Err(Error::new(ErrorCode::Timeout, "Runtime tool execution timed out")),
        },
    };
    match result {
        Ok(output) => Ok(output),
        Err(mut error) => {
            #[cfg(unix)]
            if let Some(pid) = owned_pid {
                // SAFETY: this group was created for our own still-unreaped tool leader.
                let _ = unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            }
            #[cfg(not(unix))]
            let _ = owned_pid;
            let _ = child.kill().await;
            if child.wait().await.is_err() {
                error.outcome_known = false;
            }
            Err(error)
        }
    }
}

/// Resolve an owner-granted secret file as materialized by the current platform sandbox.
pub fn secret_mount(logical_name: &str) -> Result<PathBuf> {
    runtime_mount(MountClass::Secret, logical_name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    StdioV1,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverInterfaces {
    #[serde(default)]
    pub dynamic_capabilities: bool,
    #[serde(default)]
    pub cooperative_cancellation: bool,
    #[serde(default)]
    pub events: bool,
    #[serde(default)]
    pub progress: bool,
    #[serde(default)]
    pub artifacts: bool,
    #[serde(default = "default_health")]
    pub health: bool,
    /// Protocol v3: driver can emit and validate provider-owned native references.
    #[serde(default)]
    pub native_refs: bool,
    /// Protocol v4: driver may request Host-mediated execution of owner-pinned sealed tools.
    #[serde(default)]
    pub host_tools: bool,
    /// Protocol v9: an in-application plugin may ask the person, through the broker, to connect.
    #[serde(default)]
    pub pairing: bool,
}
fn default_health() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationMatch {
    pub desktop_id: Option<String>,
    #[serde(default)]
    pub process_names: Vec<String>,
    #[serde(default)]
    pub supported_versions: Vec<String>,
}
impl ApplicationMatch {
    fn validate(&self) -> Result<()> {
        if self.desktop_id.is_none() && self.process_names.is_empty() {
            return Err(Error::invalid(
                "Driver must declare a desktop ID or process-name application match",
            ));
        }
        if self
            .desktop_id
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
            || self.process_names.len() > 16
            || self.supported_versions.len() > 32
            || self
                .process_names
                .iter()
                .chain(&self.supported_versions)
                .any(|v| v.is_empty() || v.len() > 128 || v.chars().any(char::is_control))
        {
            return Err(Error::invalid("Driver application match exceeds bounds"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverMount {
    pub root: String,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub execute: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}

/// Owner-granted configuration exposed read-only at its canonical system location.
///
/// Protocol v1 deliberately supports only one normal child directly below /etc.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemConfigMount {
    pub root: String,
    pub destination: PathBuf,
}
impl SystemConfigMount {
    fn validate(&self) -> Result<()> {
        if !canonical_slug(&self.root)
            || self.destination.as_os_str().len() > 256
            || self.destination.parent() != Some(Path::new("/etc"))
            || self.destination.file_name().is_none()
            || self
                .destination
                .components()
                .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
        {
            return Err(Error::invalid(
                "Driver system config mounts must map a canonical grant to one direct /etc child",
            ));
        }
        Ok(())
    }
}

/// Owner-granted executable verified and staged immutably by Driver Host.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverToolMount {
    pub root: String,
    pub name: String,
    pub sha256: String,
    /// Workspace mounts this tool may receive when Host-mediated.
    /// Empty preserves the v4 zero-mount tool-child contract.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    /// Read-only system-config mounts this tool may receive at their manifest destinations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system_config: Vec<String>,
    /// Other owner-pinned tools that may be exposed read-only+execute to this tool child.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    /// Linux-only compute authority for the Blender session runner. Owner policy must also grant it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub nvidia_gpu: bool,
    /// Override for this tool only; the driver keeps its own limits.
    /// The NVIDIA session runner may change nothing but its address space.
    /// Any other Host-mediated tool declares a workload: how much address space
    /// it may reserve, its CPU seconds and its largest file. The driver's own
    /// `address_space_bytes` still bounds its memory: on Linux only the private
    /// writable memory of each process, not shared memory or temporary files;
    /// on Windows the committed memory of its whole process tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<DriverResources>,
    /// Windows LPAC capabilities this tool needs. Each is granted only to this tool's child,
    /// and only when it is declared here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows_lpac: Vec<WindowsLpacCapability>,
}
impl DriverToolMount {
    fn validate(&self) -> Result<()> {
        let unique_lpac = self.windows_lpac.iter().collect::<BTreeSet<_>>();
        if unique_lpac.len() != self.windows_lpac.len() {
            return Err(Error::invalid(
                "Driver tool repeats a Windows LPAC capability",
            ));
        }
        if let Some(resources) = &self.resources {
            if self.nvidia_gpu && self.name != "blender-session-runner" {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "GPU resource overrides require the NVIDIA Blender session runner",
                ));
            }
            if self.nvidia_gpu {
                resources.validate_with_nvidia_compute(true)?;
            } else {
                resources.validate_workload()?;
            }
        }
        let unique_mounts = self.mounts.iter().collect::<BTreeSet<_>>();
        let unique_system_config = self.system_config.iter().collect::<BTreeSet<_>>();
        let unique_dependencies = self.dependencies.iter().collect::<BTreeSet<_>>();
        if !canonical_slug(&self.root)
            || self.root.starts_with("semwright-internal-")
            || !valid_tool_name(&self.name)
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || self.mounts.len() > 8
            || unique_mounts.len() != self.mounts.len()
            || self
                .mounts
                .iter()
                .any(|mount| !canonical_slug(mount) || mount.starts_with("semwright-internal-"))
            || self.system_config.len() > 8
            || unique_system_config.len() != self.system_config.len()
            || self
                .system_config
                .iter()
                .any(|root| !canonical_slug(root) || root.starts_with("semwright-internal-"))
            || self.dependencies.len() > 8
            || unique_dependencies.len() != self.dependencies.len()
            || self.dependencies.iter().any(|dependency| {
                !valid_tool_name(dependency)
                    || dependency == &self.name
                    || dependency.starts_with("semwright-internal-")
            })
        {
            return Err(Error::invalid(
                "Driver tools require canonical grant/name/mounts/system-config/dependencies and SHA-256 digest",
            ));
        }
        Ok(())
    }
}

/// Owner-granted secret file exposed read-only under `/run/secrets/<name>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverSecretMount {
    pub root: String,
    pub name: String,
}
impl DriverSecretMount {
    fn validate(&self) -> Result<()> {
        if !canonical_slug(&self.root)
            || self.root.starts_with("semwright-internal-")
            || !canonical_slug(&self.name)
            || self.name.len() > 64
            || self.name.starts_with("semwright-internal-")
        {
            return Err(Error::invalid(
                "Driver secret mounts require canonical owner grant and bounded secret name",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverResources {
    #[serde(default = "default_open_files")]
    pub open_files: u64,
    #[serde(default = "default_processes")]
    pub processes: u64,
    /// Hard cumulative CPU lifetime cap enforced by the sandbox, for the driver and each one-shot
    /// tool. A persistent runtime-tool session has its own, set by the Host.
    #[serde(default = "default_cpu_seconds")]
    pub cpu_seconds: u64,
    /// Optional per-operation CPU budget on hosts with bounded process-tree accounting.
    /// Zero preserves the lifetime-only contract.
    #[serde(default)]
    pub operation_cpu_seconds: u64,
    #[serde(default = "default_address_space_bytes")]
    pub address_space_bytes: u64,
    #[serde(default = "default_file_size_bytes")]
    pub file_size_bytes: u64,
}
fn default_open_files() -> u64 {
    128
}
fn default_processes() -> u64 {
    32
}
fn default_cpu_seconds() -> u64 {
    20
}
fn default_address_space_bytes() -> u64 {
    536_870_912
}
fn default_file_size_bytes() -> u64 {
    16_777_216
}
impl Default for DriverResources {
    fn default() -> Self {
        Self {
            open_files: default_open_files(),
            processes: default_processes(),
            cpu_seconds: default_cpu_seconds(),
            operation_cpu_seconds: 0,
            address_space_bytes: default_address_space_bytes(),
            file_size_bytes: default_file_size_bytes(),
        }
    }
}
impl DriverResources {
    fn validate(&self) -> Result<()> {
        self.validate_with_nvidia_compute(false)
    }
    fn validate_workload(&self) -> Result<()> {
        if !(32..=1024).contains(&self.open_files)
            || !(8..=256).contains(&self.processes)
            || !(5..=86_400).contains(&self.cpu_seconds)
            || self.operation_cpu_seconds != 0
            || !(134_217_728..=MAX_TOOL_RESERVED_ADDRESS_SPACE_BYTES)
                .contains(&self.address_space_bytes)
            || !(1_048_576..=MAX_TOOL_WORKLOAD_FILE_SIZE_BYTES).contains(&self.file_size_bytes)
        {
            return Err(Error::invalid("Tool workload exceeds sandbox bounds"));
        }
        Ok(())
    }
    /// Whether `self` only widens what a workload may widen over `driver`.
    fn is_workload_of(&self, driver: &Self) -> bool {
        self.open_files == driver.open_files
            && self.processes == driver.processes
            && driver.operation_cpu_seconds == 0
            && self.cpu_seconds >= driver.cpu_seconds
            && self.address_space_bytes >= driver.address_space_bytes
            && self.file_size_bytes >= driver.file_size_bytes
    }
    fn validate_with_nvidia_compute(&self, nvidia_compute: bool) -> Result<()> {
        let address_space_maximum = if nvidia_compute {
            8_589_934_592
        } else {
            4_294_967_296
        };
        if !(32..=1024).contains(&self.open_files)
            || !(8..=256).contains(&self.processes)
            || !(5..=86_400).contains(&self.cpu_seconds)
            || (self.operation_cpu_seconds != 0
                && (!(1..=300).contains(&self.operation_cpu_seconds)
                    || self.operation_cpu_seconds > self.cpu_seconds))
            || (self.cpu_seconds > 300 && self.operation_cpu_seconds == 0)
            || !(134_217_728..=address_space_maximum).contains(&self.address_space_bytes)
            || !(1_048_576..=1_073_741_824).contains(&self.file_size_bytes)
        {
            return Err(Error::invalid(
                "Driver resource request exceeds sandbox bounds",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u32,
    pub protocol: u32,
    pub id: String,
    pub version: String,
    pub publisher: String,
    pub executable: PathBuf,
    pub sha256: String,
    pub application: ApplicationMatch,
    pub transport: Transport,
    #[serde(default)]
    pub mounts: Vec<DriverMount>,
    #[serde(default)]
    pub system_config: Vec<SystemConfigMount>,
    #[serde(default)]
    pub secrets: Vec<DriverSecretMount>,
    #[serde(default)]
    pub tools: Vec<DriverToolMount>,
    #[serde(default)]
    pub network: bool,
    /// Opt-in NVIDIA compute authority, forwarded only to the designated Host-mediated tool.
    #[serde(default, skip_serializing_if = "is_false")]
    pub nvidia_gpu: bool,
    /// Optional owner-selected TCP port exposed through a Host-managed loopback proxy.
    /// This does not grant the driver a network namespace.
    #[serde(default)]
    pub loopback_port: Option<u16>,
    #[serde(default)]
    pub resources: DriverResources,
    #[serde(default = "default_timeout")]
    pub request_timeout_ms: u64,
    #[serde(default)]
    pub interfaces: DriverInterfaces,
}
fn default_timeout() -> u64 {
    30_000
}
impl Manifest {
    pub fn identity(&self) -> Result<ProviderIdentity> {
        let mut identity = ProviderIdentity::external(SourceKind::Driver, &self.id, &self.version)?;
        identity.application = self.application.desktop_id.clone();
        identity.origin = format!("driver-manifest:{}", self.publisher);
        identity.validate_external()?;
        Ok(identity)
    }
    pub fn validate(&self) -> Result<()> {
        if self.manifest_version != DRIVER_MANIFEST_VERSION
            || !(DRIVER_PROTOCOL_MIN_VERSION..=DRIVER_PROTOCOL_VERSION).contains(&self.protocol)
        {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Unsupported driver manifest or protocol version",
            ));
        }
        self.identity()?;
        self.application.validate()?;
        self.resources.validate()?;
        if self.nvidia_gpu
            && (self.id != "blender" || self.protocol < 8 || !self.interfaces.host_tools)
        {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "NVIDIA compute requires the Blender protocol v8 Host-mediated runner",
            ));
        }
        let gpu_tools = self
            .tools
            .iter()
            .filter(|tool| tool.nvidia_gpu)
            .collect::<Vec<_>>();
        if (!self.nvidia_gpu && !gpu_tools.is_empty())
            || (self.nvidia_gpu
                && (gpu_tools.len() != 1 || gpu_tools[0].name != "blender-session-runner"))
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "NVIDIA compute must be declared only by the Blender session runner and its manifest",
            ));
        }
        if self.network && self.loopback_port.is_some() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver cannot request ambient network and loopback-only authority together",
            ));
        }
        if self
            .loopback_port
            .is_some_and(|port| !(1024..=u16::MAX).contains(&port))
        {
            return Err(Error::invalid(
                "Driver loopback port must be an unprivileged TCP port",
            ));
        }
        if self.protocol == 1
            && (self.interfaces.dynamic_capabilities
                || self.interfaces.cooperative_cancellation
                || self.interfaces.events
                || self.interfaces.progress
                || self.interfaces.artifacts)
        {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver protocol v1 cannot negotiate dynamic/events/progress/artifacts/cancellation",
            ));
        }
        if self.protocol < 3 && self.interfaces.native_refs {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver native-reference validation requires protocol v3",
            ));
        }
        if self.protocol < 4 && self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Host-mediated sealed tools require driver protocol v4",
            ));
        }
        if self.interfaces.host_tools && self.tools.is_empty() {
            return Err(Error::invalid(
                "Host-mediated sealed tools require at least one owner-pinned tool",
            ));
        }
        if self.protocol < 9 && self.interfaces.pairing {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Plugin pairing approval requires driver protocol v9",
            ));
        }
        if self.publisher.is_empty()
            || self.publisher.len() > 128
            || self.publisher.chars().any(char::is_control)
            || !self.executable.is_absolute()
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || self.mounts.len() > 16
            || self.system_config.len() > 8
            || self.secrets.len() > 8
            || self.tools.len() > 8
            || self.request_timeout_ms == 0
            || self.request_timeout_ms > 300_000
        {
            return Err(Error::invalid("Driver manifest exceeds bounds"));
        }
        let mut roots = BTreeSet::new();
        for mount in &self.mounts {
            if mount.root.starts_with("semwright-internal-")
                || !canonical_slug(&mount.root)
                || !roots.insert(&mount.root)
            {
                return Err(Error::invalid(
                    "Driver mount roots must be unique canonical policy-grant names",
                ));
            }
            if mount.execute && !mount.read_only {
                return Err(Error::invalid("Executable driver mounts must be read-only"));
            }
        }
        let mut destinations = BTreeSet::new();
        for mount in &self.system_config {
            mount.validate()?;
            if mount.root.starts_with("semwright-internal-")
                || !roots.insert(&mount.root)
                || !destinations.insert(&mount.destination)
            {
                return Err(Error::invalid(
                    "Driver system config roots and destinations must be unique",
                ));
            }
        }
        let mut secret_names = BTreeSet::new();
        for secret in &self.secrets {
            secret.validate()?;
            if !roots.insert(&secret.root) || !secret_names.insert(&secret.name) {
                return Err(Error::invalid(
                    "Driver secret roots and names must be unique and non-overlapping",
                ));
            }
        }
        let workspace_roots = self
            .mounts
            .iter()
            .map(|mount| mount.root.as_str())
            .collect::<BTreeSet<_>>();
        let system_config_roots = self
            .system_config
            .iter()
            .map(|mount| mount.root.as_str())
            .collect::<BTreeSet<_>>();
        let mut tool_names = BTreeSet::new();
        for tool in &self.tools {
            tool.validate()?;
            if let Some(resources) = &tool.resources
                && !tool.nvidia_gpu
            {
                if self.protocol < 7 || !self.interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::Unsupported,
                        "Tool workloads require Driver Protocol v7 Host mediation",
                    ));
                }
                if !resources.is_workload_of(&self.resources) {
                    return Err(Error::new(
                        ErrorCode::PolicyDenied,
                        "Tool workload may change only address space, CPU seconds and file size",
                    ));
                }
            }
            if let Some(resources) = &tool.resources
                && tool.nvidia_gpu
                && (!self.nvidia_gpu
                    || resources.open_files != self.resources.open_files
                    || resources.processes != self.resources.processes
                    || resources.cpu_seconds != self.resources.cpu_seconds
                    || resources.operation_cpu_seconds != self.resources.operation_cpu_seconds
                    || resources.file_size_bytes != self.resources.file_size_bytes)
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "GPU tool override may change only native address space",
                ));
            }
            if !roots.insert(&tool.root) || !tool_names.insert(tool.name.as_str()) {
                return Err(Error::invalid(
                    "Driver tool roots and names must be unique and non-overlapping",
                ));
            }
            if tool
                .mounts
                .iter()
                .any(|mount| !workspace_roots.contains(mount.as_str()))
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Driver tool may only receive declared workspace mounts",
                ));
            }
            if !tool.mounts.is_empty() && (self.protocol < 5 || !self.interfaces.host_tools) {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Per-tool workspace mounts require Driver Protocol v5 Host mediation",
                ));
            }
            if tool
                .system_config
                .iter()
                .any(|root| !system_config_roots.contains(root.as_str()))
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Driver tool may only receive declared system-config mounts",
                ));
            }
            if !tool.system_config.is_empty() && (self.protocol < 8 || !self.interfaces.host_tools)
            {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Per-tool system-config mounts require Driver Protocol v8 Host mediation",
                ));
            }
            if !tool.dependencies.is_empty() && (self.protocol < 7 || !self.interfaces.host_tools) {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Per-tool sealed dependencies require Driver Protocol v7 Host mediation",
                ));
            }
        }
        if self
            .tools
            .iter()
            .flat_map(|tool| tool.dependencies.iter())
            .any(|dependency| !tool_names.contains(dependency.as_str()))
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver tool dependency must name another owner-pinned tool",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub descriptor: CommandDescriptor,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub object_types: Vec<String>,
}
fn valid_artifact_kind(kind: &str) -> bool {
    if kind.is_empty() || kind.len() > 96 {
        return false;
    }
    let mut parts = kind.split('/');
    let Some(category) = parts.next() else {
        return false;
    };
    let Some(subtype) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.len() <= 48
            && part
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && part.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'+' | b'-')
            })
    };
    valid_part(category) && valid_part(subtype)
}

fn artifact_port_tag(prefix: &str, kind: &str) -> Result<String> {
    if !valid_artifact_kind(kind) {
        return Err(Error::invalid(
            "Artifact semantic type must be a bounded lowercase category/subtype",
        ));
    }
    Ok(format!("{prefix}{kind}"))
}

pub fn artifact_input_tag(kind: &str) -> Result<String> {
    artifact_port_tag("artifact-in:", kind)
}

pub fn artifact_output_tag(kind: &str) -> Result<String> {
    artifact_port_tag("artifact-out:", kind)
}

fn validate_artifact_port_tag(tag: &str) -> Result<()> {
    if let Some(kind) = tag
        .strip_prefix("artifact-in:")
        .or_else(|| tag.strip_prefix("artifact-out:"))
        && !valid_artifact_kind(kind)
    {
        return Err(Error::invalid("Invalid artifact capability tag"));
    }
    Ok(())
}

impl Capability {
    pub fn validate_for(&self, identity: &ProviderIdentity) -> Result<()> {
        let command = &self.descriptor;
        if !command.name.starts_with(&identity.namespace)
            || command.backends != [identity.id.clone()]
            || !command.requires.contains(&identity.id)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver capability must remain inside its owner-assigned namespace and scope",
            ));
        }
        if [&self.aliases, &self.tags, &self.object_types]
            .iter()
            .any(|v| {
                v.len() > 32
                    || v.iter()
                        .any(|s| s.is_empty() || s.len() > 128 || s.chars().any(char::is_control))
            })
        {
            return Err(Error::invalid("Driver capability metadata exceeds bounds"));
        }
        for tag in &self.tags {
            validate_artifact_port_tag(tag)?;
        }
        Ok(())
    }
}

pub fn descriptor_digest(descriptor: &CommandDescriptor) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(descriptor)?)))
}

pub fn capabilities_digest(capabilities: &[Capability]) -> Result<String> {
    let bytes = serde_json::to_vec(capabilities)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriverRequestContext {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_target: Option<NativeTarget>,
}
impl DriverRequestContext {
    fn validate(&self) -> Result<()> {
        if self.session.is_empty()
            || self.session.len() > 256
            || self.session.chars().any(char::is_control)
        {
            return Err(Error::invalid("Driver request session exceeds bounds"));
        }
        if let Some(target) = &self.native_target {
            validate_native_target(target)?;
        }
        Ok(())
    }
}

fn validate_native_target(target: &NativeTarget) -> Result<()> {
    if target.kind != "native"
        || target.identity.is_empty()
        || target.identity.len() > 8192
        || target.fingerprint.len() > 256
        || target.app.len() > 256
        || target.identity.chars().any(char::is_control)
        || target.fingerprint.chars().any(char::is_control)
        || target.app.chars().any(char::is_control)
    {
        return Err(Error::invalid(
            "Driver native target exceeds bounded contract",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolExecutionOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ToolExecutionOutput {
    pub fn validate(&self) -> Result<()> {
        if self.stdout.len() > MAX_TOOL_OUTPUT_BYTES || self.stderr.len() > MAX_TOOL_OUTPUT_BYTES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Host-mediated tool output exceeds protocol bounds",
            ));
        }
        Ok(())
    }
}

/// Opaque Host-owned identifier for a detached runtime-tool job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeToolJob {
    pub id: String,
}
impl RuntimeToolJob {
    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(Error::invalid("Runtime tool job identifier is invalid"));
        }
        Ok(())
    }
}

/// Opaque Host-owned identifier for a persistent runtime-tool session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeToolSession {
    pub id: String,
}
impl RuntimeToolSession {
    pub fn validate(&self) -> Result<()> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(Error::invalid("Runtime tool session identifier is invalid"));
        }
        Ok(())
    }
}

fn validate_runtime_tool_session_frame(payload: &[u8], timeout_ms: u64) -> Result<()> {
    if payload.len() > MAX_TOOL_SESSION_FRAME_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime-tool session frame exceeds bounded contract",
        ));
    }
    if timeout_ms == 0 || timeout_ms > MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS {
        return Err(Error::invalid(
            "Runtime-tool session request timeout exceeds bounded contract",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeToolJobStatus {
    Running,
    Cancelling,
    Succeeded { output: ToolExecutionOutput },
    Failed { error: Error },
    Cancelled,
}
impl RuntimeToolJobStatus {
    pub fn validate(&self) -> Result<()> {
        if let Self::Succeeded { output } = self {
            output.validate()?;
        }
        Ok(())
    }

    pub fn terminal(&self) -> bool {
        !matches!(self, Self::Running | Self::Cancelling)
    }
}

/// Working directory for a runtime-tool invocation, expressed only as the root
/// of an already-authorized workspace mount. Nested paths are intentionally deferred
/// until platform hosts can resolve them without reparse/symlink races.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeToolCwd {
    pub mount: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub relative: String,
}
impl RuntimeToolCwd {
    pub fn validate(&self) -> Result<()> {
        if !canonical_slug(&self.mount)
            || self.mount.starts_with("semwright-internal-")
            || !self.relative.is_empty()
        {
            return Err(Error::invalid(
                "Runtime tool working directory must be the root of a declared workspace mount",
            ));
        }
        Ok(())
    }
}

fn validate_runtime_relative_path(relative: &str) -> Result<()> {
    if !relative.is_empty() {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Runtime tool mount paths are root-only until handle-relative resolution is portable",
        ));
    }
    Ok(())
}

/// Protocol-v7 argument whose path-bearing values are resolved by Driver Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuntimeToolArg {
    Literal {
        value: String,
    },
    MountPath {
        mount: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        relative: String,
    },
    ToolPath {
        tool: String,
    },
}
impl RuntimeToolArg {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Literal { value }
                if value.len() <= MAX_TOOL_ARG_BYTES
                    && !value.contains('\0')
                    && !value.starts_with(HOST_TOOL_ARG_PREFIX) =>
            {
                Ok(())
            }
            Self::MountPath { mount, relative }
                if canonical_slug(mount) && !mount.starts_with("semwright-internal-") =>
            {
                validate_runtime_relative_path(relative)
            }
            Self::ToolPath { tool } if valid_tool_name(tool) => Ok(()),
            _ => Err(Error::invalid("Runtime tool argument is invalid")),
        }
    }
}

pub fn validate_runtime_tool_args(args: &[RuntimeToolArg]) -> Result<()> {
    if args.len() > MAX_TOOL_ARGS {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime tool argument count exceeds bounded contract",
        ));
    }
    for arg in args {
        arg.validate()?;
    }
    Ok(())
}

fn validate_tool_request_shape(name: &str, args: &[String], stdin: &[u8]) -> Result<()> {
    if !valid_tool_name(name)
        || args.len() > MAX_TOOL_ARGS
        || args
            .iter()
            .any(|arg| arg.len() > MAX_TOOL_ARG_BYTES || arg.contains('\0'))
        || stdin.len() > MAX_TOOL_STDIN_BYTES
    {
        return Err(Error::invalid(
            "Host-mediated tool request exceeds bounded contract",
        ));
    }
    Ok(())
}

pub fn validate_tool_execute_request(
    name: &str,
    args: &[String],
    stdin: &[u8],
    timeout_ms: u64,
) -> Result<()> {
    validate_tool_request_shape(name, args, stdin)?;
    if timeout_ms == 0 || timeout_ms > MAX_TOOL_TIMEOUT_MS {
        return Err(Error::invalid(
            "Host-mediated tool timeout exceeds bounded contract",
        ));
    }
    Ok(())
}

pub fn validate_runtime_tool_execute_request(
    name: &str,
    args: &[String],
    stdin: &[u8],
    timeout_ms: u64,
    cwd: Option<&RuntimeToolCwd>,
) -> Result<()> {
    validate_tool_execute_request(name, args, stdin, timeout_ms)?;
    if let Some(cwd) = cwd {
        cwd.validate()?;
    }
    Ok(())
}

pub fn validate_runtime_tool_job_start(
    name: &str,
    args: &[String],
    stdin: &[u8],
    timeout_ms: u64,
    cwd: Option<&RuntimeToolCwd>,
) -> Result<()> {
    validate_tool_request_shape(name, args, stdin)?;
    if timeout_ms == 0 || timeout_ms > MAX_TOOL_JOB_TIMEOUT_MS {
        return Err(Error::invalid(
            "Detached runtime-tool timeout exceeds bounded contract",
        ));
    }
    if let Some(cwd) = cwd {
        cwd.validate()?;
    }
    Ok(())
}

type ToolCallWaiters = Arc<Mutex<BTreeMap<String, oneshot::Sender<Result<ToolExecutionOutput>>>>>;
#[derive(Debug)]
enum ToolJobReply {
    Started(RuntimeToolJob),
    Status {
        job: RuntimeToolJob,
        status: RuntimeToolJobStatus,
    },
}
type ToolJobWaiters = Arc<Mutex<BTreeMap<String, oneshot::Sender<Result<ToolJobReply>>>>>;

#[derive(Debug)]
enum ToolSessionReply {
    Started(RuntimeToolSession),
    Frame {
        session: RuntimeToolSession,
        payload: Vec<u8>,
    },
    Closed(RuntimeToolSession),
}
type ToolSessionWaiters = Arc<Mutex<BTreeMap<String, oneshot::Sender<Result<ToolSessionReply>>>>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Hello {
        protocol: u32,
        provider: ProviderIdentity,
        executable_sha256: String,
    },
    Interfaces {
        id: String,
    },
    Capabilities {
        id: String,
    },
    Execute {
        id: String,
        command: String,
        descriptor_sha256: String,
        args: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<DriverRequestContext>,
    },
    OperationPermitGranted {
        id: String,
        parent: String,
        permit: String,
        logical_mount: String,
    },
    OperationPermitFailure {
        id: String,
        parent: String,
        error: Error,
    },
    OperationPermitClose {
        parent: String,
        permit: String,
    },
    ToolResult {
        id: String,
        output: ToolExecutionOutput,
    },
    ToolFailure {
        id: String,
        error: Error,
    },
    ToolJobStarted {
        id: String,
        job: RuntimeToolJob,
    },
    ToolJobState {
        id: String,
        job: RuntimeToolJob,
        status: RuntimeToolJobStatus,
    },
    ToolJobFailure {
        id: String,
        error: Error,
    },
    ToolSessionStarted {
        id: String,
        session: RuntimeToolSession,
    },
    ToolSessionFrame {
        id: String,
        session: RuntimeToolSession,
        payload: Vec<u8>,
    },
    ToolSessionClosed {
        id: String,
        session: RuntimeToolSession,
    },
    ToolSessionFailure {
        id: String,
        error: Error,
    },
    Validate {
        id: String,
        target: NativeTarget,
    },
    Cancel {
        id: String,
        target: String,
    },
    Health {
        id: String,
    },
    Shutdown {
        id: String,
    },
    /// Protocol v9: the person's answer to a `PairingRequest`. Only the broker sends it.
    PairingDecision {
        id: String,
        answer: PairingAnswer,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    Ready {
        protocol: u32,
        id: String,
        version: String,
    },
    Interfaces {
        id: String,
        interfaces: DriverInterfaces,
    },
    Capabilities {
        id: String,
        capabilities: Vec<Capability>,
        digest: String,
    },
    Result {
        id: String,
        value: Value,
    },
    OperationPermitAcquire {
        id: String,
        parent: String,
    },
    OperationPermitRelease {
        id: String,
        parent: String,
        permit: String,
    },
    ToolExecute {
        id: String,
        parent: String,
        name: String,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<RuntimeToolCwd>,
    },
    ToolExecuteV7 {
        id: String,
        parent: String,
        name: String,
        args: Vec<RuntimeToolArg>,
        stdin: Vec<u8>,
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<RuntimeToolCwd>,
    },
    ToolJobStart {
        id: String,
        parent: String,
        name: String,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<RuntimeToolCwd>,
    },
    ToolJobStartV7 {
        id: String,
        parent: String,
        name: String,
        args: Vec<RuntimeToolArg>,
        stdin: Vec<u8>,
        timeout_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<RuntimeToolCwd>,
    },
    ToolJobStatus {
        id: String,
        parent: String,
        job: RuntimeToolJob,
    },
    ToolJobCancel {
        id: String,
        parent: String,
        job: RuntimeToolJob,
    },
    ToolSessionStartV8 {
        id: String,
        parent: String,
        name: String,
        args: Vec<RuntimeToolArg>,
        lifetime_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<RuntimeToolCwd>,
    },
    ToolSessionRequest {
        id: String,
        parent: String,
        session: RuntimeToolSession,
        payload: Vec<u8>,
        timeout_ms: u64,
    },
    ToolSessionClose {
        id: String,
        parent: String,
        session: RuntimeToolSession,
    },
    Failure {
        id: String,
        error: Error,
    },
    Cancelled {
        id: String,
        target: String,
        accepted: bool,
    },
    Validated {
        id: String,
    },
    Healthy {
        id: String,
        details: Value,
    },
    Shutdown {
        id: String,
    },
    Event {
        kind: String,
        payload: Value,
    },
    /// Protocol v9: a plugin asks to connect. The broker asks the person, never an agent.
    PairingRequest {
        prompt: PairingPrompt,
    },
    /// Protocol v9: the plugin holding this token disconnected on purpose; forget it.
    PairingForget {
        token: DeviceToken,
    },
    CapabilitiesChanged,
    Progress {
        id: String,
        progress: JobProgress,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifacts: Vec<JobArtifact>,
    },
}

#[derive(Debug, Clone)]
pub enum DriverChildEvent {
    CapabilitiesChanged,
    Event {
        kind: String,
        payload: Value,
    },
    /// Ask the person to let a plugin connect. The answer arrives on `decision`; it is dropped,
    /// which reads as a refusal, when the host did not negotiate pairing or the request is invalid.
    PairingRequested {
        prompt: PairingPrompt,
        decision: PairingDecision,
    },
    /// The person disconnected a remembered plugin: it must be approved again next time.
    PairingForgotten {
        token: DeviceToken,
    },
}

/// The sending half of one pairing answer. Cloning shares it: the first answer wins.
#[derive(Clone)]
pub struct PairingDecision(Arc<std::sync::Mutex<Option<oneshot::Sender<PairingAnswer>>>>);

impl PairingDecision {
    pub fn channel() -> (Self, oneshot::Receiver<PairingAnswer>) {
        let (sender, receiver) = oneshot::channel();
        (
            Self(Arc::new(std::sync::Mutex::new(Some(sender)))),
            receiver,
        )
    }

    /// The sender, if no one has answered yet. The driver host takes it to deliver the
    /// person's answer; a driver has no reason to answer its own question.
    pub fn take(&self) -> Option<oneshot::Sender<PairingAnswer>> {
        self.0.lock().ok().and_then(|mut slot| slot.take())
    }
}

impl std::fmt::Debug for PairingDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PairingDecision")
    }
}

/// At most this many pairing questions wait for an answer at once per driver.
const MAX_PENDING_PAIRINGS: usize = 4;

#[derive(Clone)]
pub struct DriverExecutionContext {
    request_id: String,
    session: String,
    native_target: Option<NativeTarget>,
    cancellation: CancellationToken,
    output: mpsc::UnboundedSender<Response>,
    interfaces: DriverInterfaces,
    protocol: u32,
    tool_calls: ToolCallWaiters,
    tool_jobs: ToolJobWaiters,
    tool_sessions: ToolSessionWaiters,
    operation_permit: Arc<PermitInvocation>,
}
impl DriverExecutionContext {
    /// Acquire a reservation from this admitted invocation before locking app storage.
    /// Older Host protocols fail locally, without sending an unknown frame.
    pub async fn acquire_operation_permit(&self) -> Result<OperationPermit> {
        self.operation_permit
            .acquire(self.protocol, &self.output)
            .await
    }

    /// Enter only a permit issued to this exact opaque invocation instance.
    pub fn enter_operation_permit<'a>(
        &self,
        permit: &'a OperationPermit,
    ) -> Result<OperationPermitGuard<'a>> {
        self.operation_permit.enter(permit)
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }
    pub fn session(&self) -> &str {
        &self.session
    }
    pub fn native_target(&self) -> Option<&NativeTarget> {
        self.native_target.as_ref()
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }
    pub fn check_cancelled(&self) -> Result<()> {
        if self.cancellation.is_cancelled() {
            Err(Error::new(
                ErrorCode::Cancelled,
                "Driver execution cancelled",
            ))
        } else {
            Ok(())
        }
    }

    /// Select the platform-safe execution route for a declared secondary runtime tool.
    ///
    /// Callers do not branch on filesystem conventions. Linux drivers consume the
    /// Host-materialized sealed executable on Linux v4; protocol v5 switches Linux to
    /// Host mediation so per-tool mount authority matches Windows. macOS remains fail-closed
    /// at the platform sandbox boundary until arbitrary driver isolation is implemented.
    pub fn runtime_tool_mode(&self, name: &str) -> Result<RuntimeToolMode> {
        if !valid_tool_name(name) {
            return Err(Error::invalid("Invalid runtime tool name"));
        }
        #[cfg(target_os = "windows")]
        {
            if self.protocol >= 4 && self.interfaces.host_tools {
                Ok(RuntimeToolMode::HostMediated)
            } else {
                Err(Error::new(
                    ErrorCode::Unsupported,
                    "Windows runtime tools require Driver Protocol v4 Host mediation",
                ))
            }
        }
        #[cfg(target_os = "linux")]
        {
            if self.protocol >= 5 && self.interfaces.host_tools {
                Ok(RuntimeToolMode::HostMediated)
            } else {
                Ok(RuntimeToolMode::Materialized)
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            Err(Error::new(
                ErrorCode::Unsupported,
                "Secondary runtime tools are not implemented by this platform Host",
            ))
        }
    }

    /// Execute an owner-pinned secondary runtime tool without exposing platform-specific
    /// executable discovery to the driver.
    pub async fn execute_runtime_tool(
        &self,
        name: &str,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
    ) -> Result<ToolExecutionOutput> {
        match self.runtime_tool_mode(name)? {
            RuntimeToolMode::HostMediated => {
                self.execute_host_tool(name, args, stdin, timeout, None)
                    .await
            }
            RuntimeToolMode::Materialized => {
                execute_materialized_tool(
                    name,
                    args,
                    stdin,
                    timeout,
                    None,
                    self.cancellation.clone(),
                )
                .await
            }
        }
    }

    /// Execute a runtime tool from a logical workspace-relative working directory.
    /// Protocol v5 is required only when Host mediation is necessary.
    pub async fn execute_runtime_tool_with_cwd(
        &self,
        name: &str,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: RuntimeToolCwd,
    ) -> Result<ToolExecutionOutput> {
        cwd.validate()?;
        match self.runtime_tool_mode(name)? {
            RuntimeToolMode::HostMediated => {
                self.execute_host_tool(name, args, stdin, timeout, Some(cwd))
                    .await
            }
            RuntimeToolMode::Materialized => {
                execute_materialized_tool(
                    name,
                    args,
                    stdin,
                    timeout,
                    Some(&cwd),
                    self.cancellation.clone(),
                )
                .await
            }
        }
    }

    /// Typed arguments for the Linux v4 compatibility boundary. Expansion uses
    /// only SDK materialized owner grants; this does not add Host authority or
    /// change the parent's aggregate CPU accounting. Other protocols/platforms
    /// must use the Host-mediated typed-argument API.
    pub async fn execute_legacy_runtime_tool_args(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<ToolExecutionOutput> {
        if !cfg!(target_os = "linux")
            || self.protocol != 4
            || self.runtime_tool_mode(name)? != RuntimeToolMode::Materialized
        {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Legacy typed tools require Linux protocol v4 materialized owner grants",
            ));
        }
        validate_runtime_tool_args(&args)?;
        let mut expanded = Vec::with_capacity(args.len());
        for arg in args {
            expanded.push(match arg {
                RuntimeToolArg::Literal { value } => value,
                RuntimeToolArg::ToolPath { tool } => {
                    tool_path(&tool)?.to_string_lossy().into_owned()
                }
                RuntimeToolArg::MountPath { mount, relative } => {
                    if !relative.is_empty() {
                        return Err(Error::new(
                            ErrorCode::Unsupported,
                            "Legacy typed mounts expose only the owner-granted root",
                        ));
                    }
                    workspace_mount(&mount)?.to_string_lossy().into_owned()
                }
            });
        }
        execute_materialized_tool(
            name,
            expanded,
            stdin,
            timeout,
            cwd.as_ref(),
            self.cancellation.clone(),
        )
        .await
    }

    /// Execute a protocol-v7 Host-mediated tool with logical path arguments.
    /// Only Driver Host resolves the delegated mounts and sealed dependencies.
    pub async fn execute_runtime_tool_args(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<ToolExecutionOutput> {
        if self.protocol < 7 || !self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Typed runtime-tool arguments require Driver Protocol v7 Host mediation",
            ));
        }
        validate_runtime_tool_args(&args)?;
        if let Some(cwd) = &cwd {
            cwd.validate()?;
        }
        let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Host-mediated tool timeout exceeds protocol bounds",
            )
        })?;
        if timeout_ms == 0 || timeout_ms > MAX_TOOL_TIMEOUT_MS {
            return Err(Error::invalid(
                "Host-mediated tool timeout exceeds bounded contract",
            ));
        }
        if stdin.len() > MAX_TOOL_STDIN_BYTES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Host-mediated tool stdin exceeds bounded contract",
            ));
        }
        self.check_cancelled()?;
        let id = unique_id();
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.tool_calls.lock().await;
            if pending.len() >= 64 || pending.insert(id.clone(), sender).is_some() {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Driver has too many pending Host-mediated tool calls",
                ));
            }
        }
        if self
            .output
            .send(Response::ToolExecuteV7 {
                id: id.clone(),
                parent: self.request_id.clone(),
                name: name.to_owned(),
                args,
                stdin,
                timeout_ms,
                cwd,
            })
            .is_err()
        {
            self.tool_calls.lock().await.remove(&id);
            return Err(Error::unavailable("Driver protocol writer is closed"));
        }
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => {
                self.tool_calls.lock().await.remove(&id);
                Err(Error::new(ErrorCode::Cancelled, "Host-mediated tool execution cancelled"))
            }
            result = tokio::time::timeout(timeout + std::time::Duration::from_secs(2), receiver) => {
                match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err(Error::unavailable("Host-mediated tool response channel closed")),
                    Err(_) => {
                        self.tool_calls.lock().await.remove(&id);
                        Err(Error::new(ErrorCode::Timeout, "Host-mediated tool execution timed out"))
                    }
                }
            }
        }
    }

    pub async fn execute_tool(
        &self,
        name: &str,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
    ) -> Result<ToolExecutionOutput> {
        self.execute_host_tool(name, args, stdin, timeout, None)
            .await
    }

    async fn execute_host_tool(
        &self,
        name: &str,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<ToolExecutionOutput> {
        let required_protocol = if cwd.is_some() { 5 } else { 4 };
        if self.protocol < required_protocol || !self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate Host-mediated sealed tools",
            ));
        }
        let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Host-mediated tool timeout exceeds protocol bounds",
            )
        })?;
        validate_runtime_tool_execute_request(name, &args, &stdin, timeout_ms, cwd.as_ref())?;
        self.check_cancelled()?;

        let id = unique_id();
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.tool_calls.lock().await;
            if pending.len() >= 64 || pending.insert(id.clone(), sender).is_some() {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Driver has too many pending Host-mediated tool calls",
                ));
            }
        }
        if self
            .output
            .send(Response::ToolExecute {
                id: id.clone(),
                parent: self.request_id.clone(),
                name: name.to_owned(),
                args,
                stdin,
                timeout_ms,
                cwd,
            })
            .is_err()
        {
            self.tool_calls.lock().await.remove(&id);
            return Err(Error::unavailable("Driver protocol writer is closed"));
        }

        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => {
                self.tool_calls.lock().await.remove(&id);
                Err(Error::new(
                    ErrorCode::Cancelled,
                    "Host-mediated tool execution cancelled",
                ))
            }
            result = tokio::time::timeout(timeout + std::time::Duration::from_secs(2), receiver) => {
                match result {
                    Ok(Ok(result)) => result,
                    Ok(Err(_)) => Err(Error::unavailable("Host-mediated tool response channel closed")),
                    Err(_) => {
                        self.tool_calls.lock().await.remove(&id);
                        Err(Error::new(
                            ErrorCode::Timeout,
                            "Host-mediated tool execution timed out",
                        ))
                    }
                }
            }
        }
    }

    async fn await_tool_job_reply(
        &self,
        id: String,
        response: Response,
        allow_cancelled_cleanup: bool,
    ) -> Result<ToolJobReply> {
        if self.protocol < 6 || !self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Detached runtime-tool jobs require Driver Protocol v6 Host mediation",
            ));
        }
        if !allow_cancelled_cleanup {
            self.check_cancelled()?;
        }
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.tool_jobs.lock().await;
            if pending.len() >= 64 || pending.insert(id.clone(), sender).is_some() {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Driver has too many pending runtime-tool job controls",
                ));
            }
        }
        if self.output.send(response).is_err() {
            self.tool_jobs.lock().await.remove(&id);
            return Err(Error::unavailable("Driver protocol writer is closed"));
        }
        let wait_for_host = async {
            match tokio::time::timeout(std::time::Duration::from_secs(5), receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::unavailable(
                    "Runtime-tool job response channel closed",
                )),
                Err(_) => {
                    self.tool_jobs.lock().await.remove(&id);
                    Err(Error::new(
                        ErrorCode::Timeout,
                        "Runtime-tool job control timed out",
                    ))
                }
            }
        };
        if allow_cancelled_cleanup {
            wait_for_host.await
        } else {
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => {
                    self.tool_jobs.lock().await.remove(&id);
                    Err(Error::new(
                        ErrorCode::Cancelled,
                        "Runtime-tool job control cancelled",
                    ))
                }
                result = wait_for_host => result,
            }
        }
    }

    pub async fn start_runtime_tool_job(
        &self,
        name: &str,
        args: Vec<String>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<RuntimeToolJob> {
        let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Detached runtime-tool timeout exceeds protocol bounds",
            )
        })?;
        validate_runtime_tool_job_start(name, &args, &stdin, timeout_ms, cwd.as_ref())?;
        let id = unique_id();
        let reply = self
            .await_tool_job_reply(
                id.clone(),
                Response::ToolJobStart {
                    id,
                    parent: self.request_id.clone(),
                    name: name.to_owned(),
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                },
                false,
            )
            .await?;
        match reply {
            ToolJobReply::Started(job) => {
                job.validate()?;
                Ok(job)
            }
            ToolJobReply::Status { .. } => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned runtime-tool job status instead of start receipt",
            )),
        }
    }

    /// Start a detached protocol-v7 runtime-tool job with Host-resolved path arguments.
    pub async fn start_runtime_tool_job_args(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        stdin: Vec<u8>,
        timeout: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<RuntimeToolJob> {
        if self.protocol < 7 || !self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Typed detached runtime-tool jobs require Driver Protocol v7 Host mediation",
            ));
        }
        validate_runtime_tool_args(&args)?;
        if let Some(cwd) = &cwd {
            cwd.validate()?;
        }
        if stdin.len() > MAX_TOOL_STDIN_BYTES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Detached runtime-tool stdin exceeds bounded contract",
            ));
        }
        let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Detached runtime-tool timeout exceeds protocol bounds",
            )
        })?;
        if timeout_ms == 0 || timeout_ms > MAX_TOOL_JOB_TIMEOUT_MS {
            return Err(Error::invalid(
                "Detached runtime-tool timeout exceeds bounded contract",
            ));
        }
        let id = unique_id();
        let reply = self
            .await_tool_job_reply(
                id.clone(),
                Response::ToolJobStartV7 {
                    id,
                    parent: self.request_id.clone(),
                    name: name.to_owned(),
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                },
                false,
            )
            .await?;
        match reply {
            ToolJobReply::Started(job) => {
                job.validate()?;
                Ok(job)
            }
            ToolJobReply::Status { .. } => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned runtime-tool job status instead of start receipt",
            )),
        }
    }

    /// Await a Host-owned job within the initiating request. Cancellation first
    /// cancels and reaps that job; uncertain cleanup never reports a known outcome.
    pub async fn wait_runtime_tool_job(&self, job: &RuntimeToolJob) -> Result<ToolExecutionOutput> {
        loop {
            match self.runtime_tool_job_status(job).await {
                Ok(RuntimeToolJobStatus::Succeeded { output }) => return Ok(output),
                Ok(RuntimeToolJobStatus::Failed { error }) => return Err(error),
                Ok(RuntimeToolJobStatus::Cancelled) => {
                    return Err(Error::new(
                        ErrorCode::Cancelled,
                        "Host runtime-tool job was cancelled",
                    ));
                }
                Ok(RuntimeToolJobStatus::Running | RuntimeToolJobStatus::Cancelling) => {}
                Err(mut error) => {
                    if self.cancel_and_reap_runtime_tool_job(job).await.is_err() {
                        error.outcome_known = false;
                    }
                    return Err(error);
                }
            }
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => {
                    let cleanup = self.cancel_and_reap_runtime_tool_job(job).await;
                    let mut error = Error::new(ErrorCode::Cancelled,
                        "Runtime-tool job wait cancelled by request");
                    error.outcome_known = cleanup.is_ok();
                    return Err(error);
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
            }
        }
    }

    async fn cancel_and_reap_runtime_tool_job(&self, job: &RuntimeToolJob) -> Result<()> {
        let started = std::time::Instant::now();
        loop {
            if self.cancel_runtime_tool_job(job).await?.terminal() {
                return Ok(());
            }
            if started.elapsed() >= std::time::Duration::from_secs(15) {
                let mut error = Error::new(
                    ErrorCode::Timeout,
                    "Runtime-tool job cleanup was not confirmed",
                );
                error.outcome_known = false;
                return Err(error);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    pub async fn runtime_tool_job_status(
        &self,
        job: &RuntimeToolJob,
    ) -> Result<RuntimeToolJobStatus> {
        job.validate()?;
        let id = unique_id();
        let reply = self
            .await_tool_job_reply(
                id.clone(),
                Response::ToolJobStatus {
                    id,
                    parent: self.request_id.clone(),
                    job: job.clone(),
                },
                false,
            )
            .await?;
        match reply {
            ToolJobReply::Status {
                job: returned_job,
                status,
            } if returned_job == *job => {
                status.validate()?;
                Ok(status)
            }
            ToolJobReply::Status { .. } => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned status for a different runtime-tool job",
            )),
            ToolJobReply::Started(_) => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned runtime-tool start receipt instead of status",
            )),
        }
    }

    pub async fn cancel_runtime_tool_job(
        &self,
        job: &RuntimeToolJob,
    ) -> Result<RuntimeToolJobStatus> {
        job.validate()?;
        let id = unique_id();
        let reply = self
            .await_tool_job_reply(
                id.clone(),
                Response::ToolJobCancel {
                    id,
                    parent: self.request_id.clone(),
                    job: job.clone(),
                },
                true,
            )
            .await?;
        match reply {
            ToolJobReply::Status {
                job: returned_job,
                status,
            } if returned_job == *job => {
                status.validate()?;
                Ok(status)
            }
            ToolJobReply::Status { .. } => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned cancel state for a different runtime-tool job",
            )),
            ToolJobReply::Started(_) => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned runtime-tool start receipt instead of cancel status",
            )),
        }
    }

    async fn await_tool_session_reply(
        &self,
        id: String,
        response: Response,
        allow_cancelled_cleanup: bool,
        wait: std::time::Duration,
    ) -> Result<ToolSessionReply> {
        if self.protocol < 8 || !self.interfaces.host_tools {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Persistent runtime-tool sessions require Driver Protocol v8 Host mediation",
            ));
        }
        if !allow_cancelled_cleanup {
            self.check_cancelled()?;
        }
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.tool_sessions.lock().await;
            if pending.len() >= 32 || pending.insert(id.clone(), sender).is_some() {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Driver has too many pending runtime-tool session controls",
                ));
            }
        }
        if self.output.send(response).is_err() {
            self.tool_sessions.lock().await.remove(&id);
            return Err(Error::unavailable("Driver protocol writer is closed"));
        }
        let wait_for_host = async {
            match tokio::time::timeout(wait, receiver).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(Error::unavailable(
                    "Runtime-tool session response channel closed",
                )),
                Err(_) => {
                    self.tool_sessions.lock().await.remove(&id);
                    Err(Error::new(
                        ErrorCode::Timeout,
                        "Runtime-tool session control timed out",
                    ))
                }
            }
        };
        if allow_cancelled_cleanup {
            wait_for_host.await
        } else {
            tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => {
                    self.tool_sessions.lock().await.remove(&id);
                    Err(Error::new(
                        ErrorCode::Cancelled,
                        "Runtime-tool session control cancelled",
                    ))
                }
                result = wait_for_host => result,
            }
        }
    }

    /// Start a persistent protocol-v8 runtime-tool session.
    ///
    /// The Host owns the process and resolves all path-bearing arguments before launch. It ends the
    /// session when the user sessions that used it are over (see [`Driver::tool_session_ended`]), or
    /// after `lifetime` without a request.
    pub async fn start_runtime_tool_session_args(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        lifetime: std::time::Duration,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<RuntimeToolSession> {
        if self.protocol < 8 || !self.interfaces.host_tools || !valid_tool_name(name) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Persistent runtime-tool sessions require Driver Protocol v8 Host mediation",
            ));
        }
        validate_runtime_tool_args(&args)?;
        if let Some(cwd) = &cwd {
            cwd.validate()?;
        }
        let lifetime_ms = u64::try_from(lifetime.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Runtime-tool session lifetime exceeds protocol bounds",
            )
        })?;
        if lifetime.is_zero() || lifetime > MAX_TOOL_SESSION_IDLE {
            return Err(Error::invalid(
                "Runtime-tool session lifetime exceeds bounded contract",
            ));
        }
        let id = unique_id();
        let reply = self
            .await_tool_session_reply(
                id.clone(),
                Response::ToolSessionStartV8 {
                    id,
                    parent: self.request_id.clone(),
                    name: name.to_owned(),
                    args,
                    lifetime_ms,
                    cwd,
                },
                false,
                TOOL_SESSION_START,
            )
            .await?;
        match reply {
            ToolSessionReply::Started(session) => {
                session.validate()?;
                Ok(session)
            }
            _ => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned the wrong runtime-tool session start response",
            )),
        }
    }

    /// Exchange one bounded frame with a persistent Host-owned runtime-tool session.
    pub async fn runtime_tool_session_request(
        &self,
        session: &RuntimeToolSession,
        payload: Vec<u8>,
        timeout: std::time::Duration,
    ) -> Result<Vec<u8>> {
        session.validate()?;
        let timeout_ms = u64::try_from(timeout.as_millis()).map_err(|_| {
            Error::new(
                ErrorCode::ResourceExhausted,
                "Runtime-tool session request timeout exceeds protocol bounds",
            )
        })?;
        validate_runtime_tool_session_frame(&payload, timeout_ms)?;
        self.check_cancelled()?;
        let id = unique_id();
        let request = Response::ToolSessionRequest {
            id: id.clone(),
            parent: self.request_id.clone(),
            session: session.clone(),
            payload,
            timeout_ms,
        };
        let reply = self
            .await_tool_session_reply(
                id,
                request,
                false,
                timeout + std::time::Duration::from_secs(2),
            )
            .await;
        match reply {
            Ok(ToolSessionReply::Frame {
                session: returned_session,
                payload,
            }) if returned_session == *session => {
                if payload.len() > MAX_TOOL_SESSION_FRAME_BYTES {
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        "Runtime-tool session response exceeds bounded contract",
                    ));
                }
                Ok(payload)
            }
            Ok(ToolSessionReply::Frame { .. }) => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned a frame for a different runtime-tool session",
            )),
            Ok(_) => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned the wrong runtime-tool session response",
            )),
            Err(error) => Err(error),
        }
    }

    /// Close and reap a persistent Host-owned runtime-tool session.
    ///
    /// Cleanup remains available after parent-request cancellation.
    pub async fn close_runtime_tool_session(&self, session: &RuntimeToolSession) -> Result<()> {
        session.validate()?;
        let id = unique_id();
        let reply = self
            .await_tool_session_reply(
                id.clone(),
                Response::ToolSessionClose {
                    id,
                    parent: self.request_id.clone(),
                    session: session.clone(),
                },
                true,
                std::time::Duration::from_secs(5),
            )
            .await?;
        match reply {
            ToolSessionReply::Closed(returned_session) if returned_session == *session => Ok(()),
            ToolSessionReply::Closed(_) => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host closed a different runtime-tool session",
            )),
            _ => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Host returned the wrong runtime-tool session close response",
            )),
        }
    }

    pub fn report_progress(
        &self,
        progress: JobProgress,
        artifacts: Vec<JobArtifact>,
    ) -> Result<()> {
        if !self.interfaces.progress {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate progress reporting",
            ));
        }
        if !artifacts.is_empty() && !self.interfaces.artifacts {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate artifact reporting",
            ));
        }
        progress.validate()?;
        if artifacts.len() > 32 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Driver progress artifact count exceeds limit",
            ));
        }
        for artifact in &artifacts {
            artifact.validate()?;
        }
        self.output
            .send(Response::Progress {
                id: self.request_id.clone(),
                progress,
                artifacts,
            })
            .map_err(|_| Error::unavailable("Driver protocol writer is closed"))
    }
    pub fn capabilities_changed(&self) -> Result<()> {
        if !self.interfaces.dynamic_capabilities {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate dynamic capabilities",
            ));
        }
        self.output
            .send(Response::CapabilitiesChanged)
            .map_err(|_| Error::unavailable("Driver protocol writer is closed"))
    }

    pub fn emit_event(&self, kind: impl Into<String>, payload: Value) -> Result<()> {
        if !self.interfaces.events {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate child events",
            ));
        }
        let kind = kind.into();
        if kind.is_empty()
            || kind.len() > 128
            || kind.starts_with("provider.")
            || !kind.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
            || serde_json::to_vec(&payload)?.len() > 16_384
        {
            return Err(Error::invalid("Driver event exceeds its bounded contract"));
        }
        self.output
            .send(Response::Event { kind, payload })
            .map_err(|_| Error::unavailable("Driver protocol writer is closed"))
    }
}

#[async_trait]
pub trait Driver: Send + 'static {
    fn id(&self) -> &str;
    fn version(&self) -> &str;
    fn interfaces(&self) -> DriverInterfaces {
        DriverInterfaces {
            health: true,
            ..Default::default()
        }
    }
    fn take_events(&mut self) -> Option<mpsc::UnboundedReceiver<DriverChildEvent>> {
        None
    }
    async fn capabilities(&mut self) -> Result<Vec<Capability>>;
    async fn execute(
        &mut self,
        command: &str,
        descriptor_sha256: &str,
        args: Value,
    ) -> Result<Value>;
    async fn execute_with_context(
        &mut self,
        command: &str,
        descriptor_sha256: &str,
        args: Value,
        context: DriverExecutionContext,
    ) -> Result<Value> {
        context.check_cancelled()?;
        self.execute(command, descriptor_sha256, args).await
    }
    async fn validate_native_ref(&mut self, _target: &NativeTarget) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unsupported,
            "Driver does not validate native references",
        ))
    }
    async fn health(&mut self) -> Result<Value> {
        Ok(serde_json::json!({"healthy":true}))
    }
    /// The Host ended a persistent runtime-tool session because its user sessions are over.
    async fn tool_session_ended(&mut self, _session: &RuntimeToolSession) {}
}

fn valid_hello_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn serve_v1<D: Driver>(
    mut driver: D,
    owner_identity: ProviderIdentity,
    mut input: tokio::io::Stdin,
    mut output: tokio::io::Stdout,
) -> Result<()> {
    loop {
        match read_frame::<_, Request>(&mut input).await? {
            Request::Capabilities { id } => {
                let capabilities = driver.capabilities().await?;
                if capabilities.len() > 2048 {
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        "Driver capability catalog exceeds limit",
                    ));
                }
                for capability in &capabilities {
                    capability.validate_for(&owner_identity)?;
                }
                let digest = capabilities_digest(&capabilities)?;
                write_frame(
                    &mut output,
                    &Response::Capabilities {
                        id,
                        capabilities,
                        digest,
                    },
                )
                .await?;
            }
            Request::Execute {
                id,
                command,
                descriptor_sha256,
                args,
                context: _,
            } => {
                let response = match driver.execute(&command, &descriptor_sha256, args).await {
                    Ok(value) => Response::Result { id, value },
                    Err(error) => Response::Failure { id, error },
                };
                write_frame(&mut output, &response).await?;
            }
            Request::Health { id } => {
                let response = match driver.health().await {
                    Ok(details) => Response::Healthy { id, details },
                    Err(error) => Response::Failure { id, error },
                };
                write_frame(&mut output, &response).await?;
            }
            Request::Shutdown { id } => {
                write_frame(&mut output, &Response::Shutdown { id }).await?;
                return Ok(());
            }
            Request::Hello { .. }
            | Request::Interfaces { .. }
            | Request::Cancel { .. }
            | Request::Validate { .. }
            | Request::OperationPermitGranted { .. }
            | Request::OperationPermitFailure { .. }
            | Request::OperationPermitClose { .. }
            | Request::ToolResult { .. }
            | Request::ToolFailure { .. }
            | Request::ToolJobStarted { .. }
            | Request::ToolJobState { .. }
            | Request::ToolJobFailure { .. }
            | Request::ToolSessionStarted { .. }
            | Request::ToolSessionFrame { .. }
            | Request::ToolSessionClosed { .. }
            | Request::ToolSessionFailure { .. }
            | Request::PairingDecision { .. } => {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Driver protocol v1 received a newer-protocol or duplicate request",
                ));
            }
        }
    }
}

async fn serve_v2<D: Driver>(
    mut driver: D,
    owner_identity: ProviderIdentity,
    protocol: u32,
    mut input: tokio::io::Stdin,
    mut output: tokio::io::Stdout,
) -> Result<()> {
    let interfaces = driver.interfaces();
    let mut child_events = driver.take_events();
    let driver = Arc::new(Mutex::new(driver));
    let active = Arc::new(Mutex::new(BTreeMap::<String, CancellationToken>::new()));
    let tool_calls: ToolCallWaiters = Arc::new(Mutex::new(BTreeMap::new()));
    let tool_jobs: ToolJobWaiters = Arc::new(Mutex::new(BTreeMap::new()));
    let tool_sessions: ToolSessionWaiters = Arc::new(Mutex::new(BTreeMap::new()));
    let operation_permits = Arc::new(PermitChannel::default());
    let _permit_channel_close = PermitChannelCloseGuard(operation_permits.clone());
    let pairings: Arc<Mutex<BTreeMap<String, oneshot::Sender<PairingAnswer>>>> =
        Arc::new(Mutex::new(BTreeMap::new()));
    let pairing_negotiated = protocol >= 9 && interfaces.pairing;
    let (responses, mut response_rx) = mpsc::unbounded_channel::<Response>();

    let writer = tokio::spawn(async move {
        while let Some(response) = response_rx.recv().await {
            write_frame(&mut output, &response).await?;
        }
        Ok::<(), Error>(())
    });

    let event_task = child_events.take().map(|mut events| {
        let responses = responses.clone();
        let pairings = pairings.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let response = match event {
                    DriverChildEvent::CapabilitiesChanged => {
                        if !interfaces.dynamic_capabilities {
                            continue;
                        }
                        Response::CapabilitiesChanged
                    }
                    DriverChildEvent::Event { kind, payload } => {
                        if !interfaces.events
                            || kind.is_empty()
                            || kind.len() > 128
                            || kind.starts_with("provider.")
                            || !kind.bytes().all(|b| {
                                b.is_ascii_lowercase()
                                    || b.is_ascii_digit()
                                    || matches!(b, b'.' | b'_' | b'-')
                            })
                            || serde_json::to_vec(&payload).is_ok_and(|bytes| bytes.len() > 16_384)
                        {
                            continue;
                        }
                        Response::Event { kind, payload }
                    }
                    DriverChildEvent::PairingRequested { prompt, decision } => {
                        // Dropping the sender refuses: an unnegotiated host or malformed request
                        // must never leave the plugin waiting for an answer that cannot come.
                        let Some(sender) = decision.take() else {
                            continue;
                        };
                        if !pairing_negotiated || prompt.validate().is_err() {
                            continue;
                        }
                        let mut waiting = pairings.lock().await;
                        waiting.retain(|_, pending| !pending.is_closed());
                        if waiting.len() >= MAX_PENDING_PAIRINGS || waiting.contains_key(&prompt.id)
                        {
                            continue;
                        }
                        waiting.insert(prompt.id.clone(), sender);
                        Response::PairingRequest { prompt }
                    }
                    DriverChildEvent::PairingForgotten { token } => {
                        if !pairing_negotiated || token.validate().is_err() {
                            continue;
                        }
                        Response::PairingForget { token }
                    }
                };
                if responses.send(response).is_err() {
                    break;
                }
            }
        })
    });

    let mut tasks = tokio::task::JoinSet::new();
    loop {
        match read_frame::<_, Request>(&mut input).await? {
            Request::Interfaces { id } => {
                responses
                    .send(Response::Interfaces { id, interfaces })
                    .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
            }
            Request::Capabilities { id } => {
                let driver = driver.clone();
                let responses = responses.clone();
                let owner_identity = owner_identity.clone();
                tasks.spawn(async move {
                    let response = {
                        let mut driver = driver.lock().await;
                        match driver.capabilities().await {
                            Ok(capabilities) if capabilities.len() <= 2048 => {
                                let valid = capabilities.iter().all(|capability| {
                                    capability.validate_for(&owner_identity).is_ok()
                                });
                                if !valid {
                                    Response::Failure {
                                        id,
                                        error: Error::new(
                                            ErrorCode::PolicyDenied,
                                            "Driver capability escaped its owner namespace",
                                        ),
                                    }
                                } else {
                                    match capabilities_digest(&capabilities) {
                                        Ok(digest) => Response::Capabilities {
                                            id,
                                            capabilities,
                                            digest,
                                        },
                                        Err(error) => Response::Failure { id, error },
                                    }
                                }
                            }
                            Ok(_) => Response::Failure {
                                id,
                                error: Error::new(
                                    ErrorCode::ResourceExhausted,
                                    "Driver capability catalog exceeds limit",
                                ),
                            },
                            Err(error) => Response::Failure { id, error },
                        }
                    };
                    let _ = responses.send(response);
                });
            }
            Request::Execute {
                id,
                command,
                descriptor_sha256,
                args,
                context,
            } => {
                let request_context = if protocol >= 3 {
                    let context = context.ok_or_else(|| {
                        Error::new(
                            ErrorCode::ProtocolMismatch,
                            "Driver protocol v3 execution requires request context",
                        )
                    })?;
                    context.validate()?;
                    context
                } else {
                    if context.is_some() {
                        return Err(Error::new(
                            ErrorCode::ProtocolMismatch,
                            "Driver protocol v2 cannot receive v3 request context",
                        ));
                    }
                    DriverRequestContext {
                        session: "driver-v2".into(),
                        native_target: None,
                    }
                };
                let token = CancellationToken::new();
                {
                    let mut active = active.lock().await;
                    if active.contains_key(&id) {
                        responses
                            .send(Response::Failure {
                                id,
                                error: Error::new(
                                    ErrorCode::Conflict,
                                    "Driver execution request ID is already active",
                                ),
                            })
                            .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
                        continue;
                    }
                    if active.len() >= 64 {
                        responses
                            .send(Response::Failure {
                                id,
                                error: Error::new(
                                    ErrorCode::ResourceExhausted,
                                    "Driver has too many active executions",
                                ),
                            })
                            .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
                        continue;
                    }
                    active.insert(id.clone(), token.clone());
                }
                let driver = driver.clone();
                let active = active.clone();
                let responses = responses.clone();
                let tool_calls = tool_calls.clone();
                let tool_jobs = tool_jobs.clone();
                let tool_sessions = tool_sessions.clone();
                let operation_permits = operation_permits.clone();
                tasks.spawn(async move {
                    let permit_invocation =
                        PermitInvocation::new(id.clone(), &token, operation_permits);
                    let permit_close = PermitInvocationCloseGuard(permit_invocation.clone());
                    let context = DriverExecutionContext {
                        request_id: id.clone(),
                        session: request_context.session,
                        native_target: request_context.native_target,
                        cancellation: token,
                        operation_permit: permit_invocation,
                        output: responses.clone(),
                        interfaces,
                        protocol,
                        tool_calls: tool_calls.clone(),
                        tool_jobs: tool_jobs.clone(),
                        tool_sessions: tool_sessions.clone(),
                    };
                    let cancelled = context.cancellation.clone();
                    let result = tokio::select! {
                        biased;
                        // Another request can hold the driver for minutes. One that is cancelled
                        // while it waits ends now; otherwise the Host would stop the whole driver.
                        _ = cancelled.cancelled() => Err(Error::new(
                            ErrorCode::Cancelled,
                            "Cancelled before the driver could start it",
                        )),
                        mut driver = driver.lock() => {
                            driver
                                .execute_with_context(&command, &descriptor_sha256, args, context)
                                .await
                        }
                    };
                    drop(permit_close);
                    active.lock().await.remove(&id);
                    let response = match result {
                        Ok(value) => Response::Result { id, value },
                        Err(error) => Response::Failure { id, error },
                    };
                    let _ = responses.send(response);
                });
            }
            Request::OperationPermitGranted {
                id,
                parent,
                permit,
                logical_mount,
            } => {
                if protocol < DRIVER_PROTOCOL_OPERATION_PERMITS {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Unnegotiated operation-permit grant",
                    ));
                }
                operation_permits.granted(&id, &parent, &permit, &logical_mount, &responses)?;
            }
            Request::OperationPermitFailure { id, parent, error } => {
                if protocol < DRIVER_PROTOCOL_OPERATION_PERMITS {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Unnegotiated operation-permit failure",
                    ));
                }
                operation_permits.failed(&id, &parent, error)?;
            }
            Request::OperationPermitClose { parent, permit } => {
                if protocol < DRIVER_PROTOCOL_OPERATION_PERMITS {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Unnegotiated operation-permit close",
                    ));
                }
                operation_permits.close(&parent, &permit)?;
            }
            Request::ToolResult { id, output } => {
                if protocol < 4 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated Host-mediated tool result",
                    ));
                }
                output.validate()?;
                if let Some(sender) = tool_calls.lock().await.remove(&id) {
                    let _ = sender.send(Ok(output));
                }
            }
            Request::ToolFailure { id, error } => {
                if protocol < 4 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated Host-mediated tool failure",
                    ));
                }
                if let Some(sender) = tool_calls.lock().await.remove(&id) {
                    let _ = sender.send(Err(Error::new(
                        error.code,
                        "Host-mediated sealed tool failed",
                    )));
                }
            }
            Request::ToolJobStarted { id, job } => {
                if protocol < 6 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool job start receipt",
                    ));
                }
                job.validate()?;
                if let Some(sender) = tool_jobs.lock().await.remove(&id) {
                    let _ = sender.send(Ok(ToolJobReply::Started(job)));
                }
            }
            Request::ToolJobState { id, job, status } => {
                if protocol < 6 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool job state",
                    ));
                }
                job.validate()?;
                status.validate()?;
                if let Some(sender) = tool_jobs.lock().await.remove(&id) {
                    let _ = sender.send(Ok(ToolJobReply::Status { job, status }));
                }
            }
            Request::ToolJobFailure { id, error } => {
                if protocol < 6 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool job failure",
                    ));
                }
                if let Some(sender) = tool_jobs.lock().await.remove(&id) {
                    let _ = sender.send(Err(Error::new(
                        error.code,
                        "Host-mediated runtime-tool job control failed",
                    )));
                }
            }
            Request::ToolSessionStarted { id, session } => {
                if protocol < 8 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool session start receipt",
                    ));
                }
                session.validate()?;
                if let Some(sender) = tool_sessions.lock().await.remove(&id) {
                    let _ = sender.send(Ok(ToolSessionReply::Started(session)));
                }
            }
            Request::ToolSessionFrame {
                id,
                session,
                payload,
            } => {
                if protocol < 8 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool session frame",
                    ));
                }
                session.validate()?;
                if payload.len() > MAX_TOOL_SESSION_FRAME_BYTES {
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        "Runtime-tool session response exceeds bounded contract",
                    ));
                }
                if let Some(sender) = tool_sessions.lock().await.remove(&id) {
                    let _ = sender.send(Ok(ToolSessionReply::Frame { session, payload }));
                }
            }
            Request::ToolSessionClosed { id, session } => {
                if protocol < 8 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool session close receipt",
                    ));
                }
                session.validate()?;
                let waiter = tool_sessions.lock().await.remove(&id);
                match waiter {
                    Some(sender) => {
                        let _ = sender.send(Ok(ToolSessionReply::Closed(session)));
                    }
                    // Nobody asked: the Host ended it.
                    None => {
                        let driver = driver.clone();
                        tasks.spawn(async move {
                            driver.lock().await.tool_session_ended(&session).await;
                        });
                    }
                }
            }
            Request::ToolSessionFailure { id, error } => {
                if protocol < 8 || !interfaces.host_tools {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated runtime-tool session failure",
                    ));
                }
                if let Some(sender) = tool_sessions.lock().await.remove(&id) {
                    let _ = sender.send(Err(Error::new(
                        error.code,
                        "Host-mediated runtime-tool session control failed",
                    )));
                }
            }
            Request::Validate { id, target } => {
                if protocol < 3 || !interfaces.native_refs {
                    responses
                        .send(Response::Failure {
                            id,
                            error: Error::new(
                                ErrorCode::Unsupported,
                                "Driver did not negotiate native-reference validation",
                            ),
                        })
                        .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
                    continue;
                }
                let target_validation = validate_native_target(&target);
                let driver = driver.clone();
                let responses = responses.clone();
                tasks.spawn(async move {
                    let response = match target_validation {
                        Ok(()) => match driver.lock().await.validate_native_ref(&target).await {
                            Ok(()) => Response::Validated { id },
                            Err(error) => Response::Failure { id, error },
                        },
                        Err(error) => Response::Failure { id, error },
                    };
                    let _ = responses.send(response);
                });
            }
            Request::Cancel { id, target } => {
                let token = active.lock().await.get(&target).cloned();
                let accepted = token.is_some();
                if let Some(token) = token {
                    token.cancel();
                }
                operation_permits.close_parent(&target);
                responses
                    .send(Response::Cancelled {
                        id,
                        target,
                        accepted,
                    })
                    .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
            }
            Request::Health { id } => {
                let driver = driver.clone();
                let responses = responses.clone();
                tasks.spawn(async move {
                    let response = match driver.lock().await.health().await {
                        Ok(details) => Response::Healthy { id, details },
                        Err(error) => Response::Failure { id, error },
                    };
                    let _ = responses.send(response);
                });
            }
            Request::Shutdown { id } => {
                operation_permits.close_all();
                for token in active.lock().await.values() {
                    token.cancel();
                }
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                responses
                    .send(Response::Shutdown { id })
                    .map_err(|_| Error::unavailable("Driver protocol writer is closed"))?;
                break;
            }
            Request::PairingDecision { id, answer } => {
                if !pairing_negotiated || answer.validate().is_err() {
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver received an unnegotiated pairing decision",
                    ));
                }
                // An answer for a request that already ended (the plugin left) is ignored.
                if let Some(sender) = pairings.lock().await.remove(&id) {
                    let _ = sender.send(answer);
                }
            }
            Request::Hello { .. } => {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Driver hello may only occur once",
                ));
            }
        }
    }
    if let Some(task) = event_task {
        task.abort();
    }
    drop(responses);
    writer
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "Driver protocol writer task failed"))??;
    Ok(())
}

pub async fn serve<D: Driver>(driver: D) -> Result<()> {
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    let (protocol, owner_identity) = match read_frame::<_, Request>(&mut input).await? {
        Request::Hello {
            protocol,
            provider,
            executable_sha256,
        } if (DRIVER_PROTOCOL_MIN_VERSION..=DRIVER_PROTOCOL_VERSION).contains(&protocol)
            && provider.kind == SourceKind::Driver
            && provider.id == format!("driver:{}", driver.id())
            && provider.version == driver.version()
            && valid_hello_digest(&executable_sha256) =>
        {
            (protocol, provider)
        }
        _ => {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Driver hello does not match its pinned owner identity",
            ));
        }
    };
    owner_identity.validate_external()?;
    write_frame(
        &mut output,
        &Response::Ready {
            protocol,
            id: driver.id().into(),
            version: driver.version().into(),
        },
    )
    .await?;
    if protocol == 1 {
        serve_v1(driver, owner_identity, input, output).await
    } else {
        serve_v2(driver, owner_identity, protocol, input, output).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_tool_argument_requires_exact_host_table_name_and_path() {
        let table = r#"[{"name":"godot","path":"/sealed/godot"}]"#;
        let sealed = Path::new("/sealed/godot");
        validate_materialized_tool_argument_table(table, "godot", sealed).unwrap();
        for (name, path) in [
            ("godot", "/foreign/godot"),
            ("godot", "godot"),
            ("other", "/sealed/godot"),
            ("../godot", "/sealed/godot"),
        ] {
            let result = validate_materialized_tool_argument_table(table, name, Path::new(path));
            assert!(result.is_err());
        }
        for invalid in [
            "",
            "[]",
            r#"[{"name":"godot","path":"relative"}]"#,
            r#"[{"name":"godot","path":"/sealed/godot"},{"name":"godot","path":"/foreign/godot"}]"#,
        ] {
            assert!(validate_materialized_tool_argument_table(invalid, "godot", sealed).is_err());
        }
    }
    use semwright_types::{Idempotency, Risk};

    fn manifest() -> Manifest {
        #[cfg(windows)]
        let executable = PathBuf::from(r"C:\semwright\driver.exe");
        #[cfg(not(windows))]
        let executable = PathBuf::from("/tmp/driver");
        Manifest {
            manifest_version: 1,
            protocol: 1,
            id: "fixture".into(),
            version: "1.0".into(),
            publisher: "semwright-tests".into(),
            executable,
            sha256: "a".repeat(64),
            application: ApplicationMatch {
                desktop_id: Some("org.example.Fixture".into()),
                ..Default::default()
            },
            transport: Transport::StdioV1,
            mounts: vec![],
            system_config: vec![],
            secrets: vec![],
            tools: vec![],
            network: false,
            nvidia_gpu: false,
            loopback_port: None,
            resources: DriverResources::default(),
            request_timeout_ms: 1000,
            interfaces: DriverInterfaces::default(),
        }
    }
    #[test]
    fn manifest_identity_is_owner_assigned_and_strict() {
        let manifest = manifest();
        manifest.validate().unwrap();
        let identity = manifest.identity().unwrap();
        assert_eq!(identity.id, "driver:fixture");
        assert_eq!(identity.namespace, "driver.fixture.");
        let mut value = serde_json::to_value(manifest).unwrap();
        value["allow_shell"] = serde_json::json!(true);
        assert!(serde_json::from_value::<Manifest>(value).is_err());
    }

    #[test]
    fn nvidia_compute_manifest_contract_is_explicit_and_blender_runner_only() {
        let baseline = manifest();
        let serialized = serde_json::to_value(&baseline).unwrap();
        assert!(serialized.get("nvidia_gpu").is_none());
        let decoded: Manifest = serde_json::from_value(serialized).unwrap();
        assert!(!decoded.nvidia_gpu);
        let mut candidate = baseline;
        candidate.id = "blender".into();
        candidate.protocol = 8;
        candidate.interfaces.host_tools = true;
        candidate.nvidia_gpu = true;
        candidate.tools = vec![DriverToolMount {
            root: "blender-session-runner".into(),
            name: "blender-session-runner".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: true,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();
        let mut denied = candidate.clone();
        denied.nvidia_gpu = false;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.tools[0].name = "audio-meter".into();
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.id = "audio-analysis".into();
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::Unsupported);
        denied = candidate.clone();
        denied.protocol = 7;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::Unsupported);
        denied = candidate.clone();
        denied.tools[0].nvidia_gpu = false;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
    }
    #[test]
    fn nvidia_native_tool_address_space_override_is_scoped_and_bounded() {
        let mut candidate = manifest();
        candidate.id = "blender".into();
        candidate.protocol = 8;
        candidate.interfaces.host_tools = true;
        candidate.nvidia_gpu = true;
        candidate.resources.address_space_bytes = 4_294_967_296;
        let mut native = candidate.resources.clone();
        native.address_space_bytes = 8_589_934_592;
        candidate.tools = vec![DriverToolMount {
            root: "blender-session-runner".into(),
            name: "blender-session-runner".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: true,
            resources: Some(native),
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();
        let encoded = serde_json::to_value(&candidate).unwrap();
        let decoded: Manifest = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.resources.address_space_bytes, 4_294_967_296);
        assert_eq!(
            decoded.tools[0]
                .resources
                .as_ref()
                .unwrap()
                .address_space_bytes,
            8_589_934_592
        );
        let mut denied = candidate.clone();
        denied.resources.address_space_bytes = 8_589_934_592;
        assert!(denied.validate().is_err());
        denied = candidate.clone();
        denied.tools[0]
            .resources
            .as_mut()
            .unwrap()
            .address_space_bytes = 8_589_934_593;
        assert!(denied.validate().is_err());
        denied = candidate.clone();
        denied.tools[0].resources.as_mut().unwrap().open_files += 1;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.tools[0].resources.as_mut().unwrap().processes += 1;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.tools[0].resources.as_mut().unwrap().cpu_seconds += 1;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.tools[0]
            .resources
            .as_mut()
            .unwrap()
            .operation_cpu_seconds = 1;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.tools[0].resources.as_mut().unwrap().file_size_bytes += 1;
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::PolicyDenied);
        denied = candidate.clone();
        denied.id = "mlt-video".into();
        assert_eq!(denied.validate().unwrap_err().code, ErrorCode::Unsupported);
    }

    #[test]
    fn host_tool_workload_is_scoped_and_bounded() {
        let mut candidate = manifest();
        candidate.protocol = 7;
        candidate.interfaces.host_tools = true;
        candidate.resources.address_space_bytes = 4_294_967_296;
        candidate.tools = vec![DriverToolMount {
            root: "browser-runner".into(),
            name: "browser-runner".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: Some(DriverResources {
                address_space_bytes: MAX_TOOL_RESERVED_ADDRESS_SPACE_BYTES,
                cpu_seconds: 86_400,
                file_size_bytes: MAX_TOOL_WORKLOAD_FILE_SIZE_BYTES,
                ..candidate.resources.clone()
            }),
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();

        let refused = |change: fn(&mut Manifest)| {
            let mut denied = candidate.clone();
            change(&mut denied);
            denied.validate().unwrap_err().code
        };
        let workload: [fn(&mut DriverResources); 4] = [
            |tool| tool.address_space_bytes += 1,
            |tool| tool.file_size_bytes += 1,
            |tool| tool.cpu_seconds += 1,
            |tool| tool.operation_cpu_seconds = 1,
        ];
        for change in workload {
            let mut denied = candidate.clone();
            change(denied.tools[0].resources.as_mut().unwrap());
            assert_eq!(
                denied.validate().unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        }
        assert_eq!(
            refused(|manifest| manifest.tools[0].resources.as_mut().unwrap().processes += 1),
            ErrorCode::PolicyDenied
        );
        assert_eq!(
            refused(
                |manifest| manifest.tools[0].resources.as_mut().unwrap().cpu_seconds =
                    manifest.resources.cpu_seconds - 1
            ),
            ErrorCode::PolicyDenied
        );
        assert_eq!(
            refused(|manifest| manifest.protocol = 6),
            ErrorCode::Unsupported
        );
        assert_eq!(
            refused(|manifest| manifest.resources = manifest.tools[0].resources.clone().unwrap()),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn protocol_messages_reject_unknown_fields_and_wrong_manifest_version() {
        let mut manifest = manifest();
        manifest.manifest_version = 2;
        assert!(manifest.validate().is_err());
        assert!(
            serde_json::from_value::<Request>(serde_json::json!({
                "type":"health","id":"1","shell":"unexpected"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<Response>(serde_json::json!({
                "type":"shutdown","id":"1","extra":true
            }))
            .is_err()
        );
    }
    #[test]
    fn resource_requests_are_bounded_and_default_to_existing_sandbox_limits() {
        let resources = DriverResources::default();
        assert_eq!(resources.address_space_bytes, 536_870_912);
        assert_eq!(resources.operation_cpu_seconds, 0);
        assert!(resources.validate().is_ok());

        let mut manifest = manifest();
        manifest.resources.address_space_bytes = 2_147_483_648;
        manifest.resources.cpu_seconds = 120;
        manifest.validate().unwrap();

        manifest.resources.cpu_seconds = 3_600;
        assert!(manifest.validate().is_err());
        manifest.resources.operation_cpu_seconds = 60;
        manifest.validate().unwrap();

        manifest.resources.operation_cpu_seconds = 301;
        assert!(manifest.validate().is_err());
        manifest.resources.operation_cpu_seconds = 60;
        manifest.resources.cpu_seconds = 30;
        assert!(manifest.validate().is_err());

        manifest.resources.cpu_seconds = 3_600;
        manifest.resources.operation_cpu_seconds = 60;
        manifest.resources.address_space_bytes = 4_294_967_297;
        assert!(manifest.validate().is_err());
        manifest.resources.address_space_bytes = 2_147_483_648;
        manifest.resources.processes = 257;
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn system_config_mounts_are_narrow_unique_and_owner_named() {
        let mut valid = manifest();
        valid.system_config = vec![SystemConfigMount {
            root: "libreoffice-config".into(),
            destination: "/etc/libreoffice".into(),
        }];
        valid.validate().unwrap();

        for bad in ["/etc", "/etc/libreoffice/share", "/home/user", "relative"] {
            let mut candidate = manifest();
            candidate.system_config = vec![SystemConfigMount {
                root: "config".into(),
                destination: bad.into(),
            }];
            assert!(candidate.validate().is_err(), "{bad}");
        }

        let mut duplicate_root = manifest();
        duplicate_root.mounts.push(DriverMount {
            root: "same".into(),
            read_only: true,
            execute: false,
        });
        duplicate_root.system_config.push(SystemConfigMount {
            root: "same".into(),
            destination: "/etc/example".into(),
        });
        assert!(duplicate_root.validate().is_err());
    }

    #[test]
    fn secret_mounts_are_unique_bounded_and_separate_from_other_grants() {
        let mut valid = manifest();
        valid.secrets = vec![DriverSecretMount {
            root: "pairing-secret".into(),
            name: "pairing".into(),
        }];
        valid.validate().unwrap();

        let mut duplicate_root = valid.clone();
        duplicate_root.mounts.push(DriverMount {
            root: "pairing-secret".into(),
            read_only: true,
            execute: false,
        });
        assert!(duplicate_root.validate().is_err());

        let mut duplicate_name = manifest();
        duplicate_name.secrets = vec![
            DriverSecretMount {
                root: "secret-a".into(),
                name: "pairing".into(),
            },
            DriverSecretMount {
                root: "secret-b".into(),
                name: "pairing".into(),
            },
        ];
        assert!(duplicate_name.validate().is_err());

        for bad in ["", "../pairing", "Pairing Secret", "semwright-internal-x"] {
            let mut candidate = manifest();
            candidate.secrets = vec![DriverSecretMount {
                root: "secret".into(),
                name: bad.into(),
            }];
            assert!(candidate.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn tool_mounts_are_digest_pinned_unique_and_separate_from_other_grants() {
        let mut valid = manifest();
        valid.tools = vec![DriverToolMount {
            root: "godot-runtime".into(),
            name: "godot".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        valid.validate().unwrap();

        let mut duplicate_root = valid.clone();
        duplicate_root.mounts.push(DriverMount {
            root: "godot-runtime".into(),
            read_only: true,
            execute: false,
        });
        assert!(duplicate_root.validate().is_err());

        let mut duplicate_name = manifest();
        duplicate_name.tools = vec![
            DriverToolMount {
                root: "tool-a".into(),
                name: "godot".into(),
                sha256: "a".repeat(64),
                mounts: vec![],
                system_config: vec![],
                dependencies: vec![],
                nvidia_gpu: false,
                resources: None,
                windows_lpac: Vec::new(),
            },
            DriverToolMount {
                root: "tool-b".into(),
                name: "godot".into(),
                sha256: "b".repeat(64),
                mounts: vec![],
                system_config: vec![],
                dependencies: vec![],
                nvidia_gpu: false,
                resources: None,
                windows_lpac: Vec::new(),
            },
        ];
        assert!(duplicate_name.validate().is_err());

        let mut bad_digest = manifest();
        bad_digest.tools = vec![DriverToolMount {
            root: "tool".into(),
            name: "godot".into(),
            sha256: "not-a-digest".into(),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        assert!(bad_digest.validate().is_err());
    }

    #[test]
    fn host_tool_protocol_requires_v4_tools_and_bounded_requests() {
        let mut candidate = manifest();
        candidate.protocol = 3;
        candidate.interfaces.host_tools = true;
        assert!(candidate.validate().is_err());

        candidate.protocol = 4;
        assert!(candidate.validate().is_err());

        candidate.tools = vec![DriverToolMount {
            root: "tool-root".into(),
            name: "probe".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();

        assert!(
            validate_tool_execute_request("probe", &[], &[], 1_000).is_ok(),
            "a bounded Host-tool request should validate"
        );
        assert!(validate_tool_execute_request("../probe", &[], &[], 1_000).is_err());
        assert!(
            validate_tool_execute_request(
                "probe",
                &vec!["x".into(); MAX_TOOL_ARGS + 1],
                &[],
                1_000
            )
            .is_err()
        );
        assert!(
            validate_tool_execute_request(
                "probe",
                &[],
                &vec![0u8; MAX_TOOL_STDIN_BYTES + 1],
                1_000
            )
            .is_err()
        );
        assert!(validate_tool_execute_request("probe", &[], &[], 0).is_err());
        assert!(validate_tool_execute_request("probe", &[], &[], MAX_TOOL_TIMEOUT_MS + 1).is_err());
    }

    #[test]
    fn v5_runtime_tool_mounts_and_cwd_are_bounded() {
        let mut candidate = manifest();
        candidate.protocol = 5;
        candidate.interfaces.host_tools = true;
        candidate.mounts.push(DriverMount {
            root: "project".into(),
            read_only: false,
            execute: false,
        });
        candidate.tools = vec![DriverToolMount {
            root: "godot-runtime".into(),
            name: "godot".into(),
            sha256: "a".repeat(64),
            mounts: vec!["project".into()],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();

        let mut v4 = candidate.clone();
        v4.protocol = 4;
        assert!(v4.validate().is_err());

        let mut undeclared = candidate.clone();
        undeclared.tools[0].mounts = vec!["other".into()];
        assert!(undeclared.validate().is_err());

        let cwd = RuntimeToolCwd {
            mount: "project".into(),
            relative: String::new(),
        };
        assert!(cwd.validate().is_ok());
        assert!(
            validate_runtime_tool_execute_request("godot", &[], &[], 1_000, Some(&cwd)).is_ok()
        );
        for relative in ["nested", "../escape", "./dot", r"windows\path"] {
            let invalid = RuntimeToolCwd {
                mount: "project".into(),
                relative: relative.into(),
            };
            assert!(invalid.validate().is_err(), "{relative}");
        }

        let v4_wire = serde_json::to_value(Response::ToolExecute {
            id: "tool-1".into(),
            parent: "request-1".into(),
            name: "godot".into(),
            args: vec![],
            stdin: vec![],
            timeout_ms: 1_000,
            cwd: None,
        })
        .unwrap();
        assert!(v4_wire.get("cwd").is_none());

        let v5_wire = serde_json::to_value(Response::ToolExecute {
            id: "tool-2".into(),
            parent: "request-1".into(),
            name: "godot".into(),
            args: vec![],
            stdin: vec![],
            timeout_ms: 1_000,
            cwd: Some(cwd),
        })
        .unwrap();
        assert_eq!(v5_wire["cwd"]["mount"], "project");
        assert!(v5_wire["cwd"].get("relative").is_none());
    }

    #[test]
    fn v6_detached_runtime_tool_jobs_are_bounded_and_versioned() {
        let job = RuntimeToolJob {
            id: "tool-job-abc123".into(),
        };
        assert!(job.validate().is_ok());
        for bad in ["", "../job", "job_with_underscore", "job id"] {
            assert!(
                RuntimeToolJob { id: bad.into() }.validate().is_err(),
                "{bad}"
            );
        }

        assert!(
            validate_runtime_tool_job_start(
                "probe",
                &[],
                &[],
                60_000,
                Some(&RuntimeToolCwd {
                    mount: "project".into(),
                    relative: String::new(),
                }),
            )
            .is_ok()
        );
        assert!(
            validate_runtime_tool_execute_request("probe", &[], &[], 60_000, None).is_err(),
            "one-shot calls keep the shorter timeout budget"
        );
        assert!(
            validate_runtime_tool_job_start("probe", &[], &[], MAX_TOOL_JOB_TIMEOUT_MS + 1, None,)
                .is_err()
        );

        let wire = serde_json::to_value(Response::ToolJobStart {
            id: "control-1".into(),
            parent: "request-1".into(),
            name: "probe".into(),
            args: vec!["--sleep-ms".into(), "500".into()],
            stdin: vec![],
            timeout_ms: 10_000,
            cwd: None,
        })
        .unwrap();
        assert_eq!(wire["type"], "tool_job_start");
        assert!(wire.get("cwd").is_none());

        let state = RuntimeToolJobStatus::Succeeded {
            output: ToolExecutionOutput {
                exit_code: 0,
                stdout: b"ok".to_vec(),
                stderr: vec![],
            },
        };
        state.validate().unwrap();
        assert!(state.terminal());
        assert!(!RuntimeToolJobStatus::Running.terminal());
        assert!(!RuntimeToolJobStatus::Cancelling.terminal());
    }

    #[test]
    fn v7_runtime_tool_path_refs_are_typed_bounded_and_dependency_scoped() {
        let mut candidate = manifest();
        candidate.protocol = 7;
        candidate.interfaces.host_tools = true;
        candidate.mounts.push(DriverMount {
            root: "project".into(),
            read_only: false,
            execute: false,
        });
        candidate.tools = vec![
            DriverToolMount {
                root: "probe-root".into(),
                name: "probe".into(),
                sha256: "a".repeat(64),
                mounts: vec!["project".into()],
                system_config: vec![],
                dependencies: vec!["helper".into()],
                nvidia_gpu: false,
                resources: None,
                windows_lpac: Vec::new(),
            },
            DriverToolMount {
                root: "helper-root".into(),
                name: "helper".into(),
                sha256: "b".repeat(64),
                mounts: vec![],
                system_config: vec![],
                dependencies: vec![],
                nvidia_gpu: false,
                resources: None,
                windows_lpac: Vec::new(),
            },
        ];
        candidate.validate().unwrap();

        let mut v6 = candidate.clone();
        v6.protocol = 6;
        assert!(matches!(
            v6.validate(),
            Err(error) if error.code == ErrorCode::Unsupported
        ));

        let mut missing_dependency = candidate.clone();
        missing_dependency.tools[0].dependencies = vec!["missing".into()];
        assert!(matches!(
            missing_dependency.validate(),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let good = vec![
            RuntimeToolArg::Literal {
                value: "--project".into(),
            },
            RuntimeToolArg::MountPath {
                mount: "project".into(),
                relative: String::new(),
            },
            RuntimeToolArg::ToolPath {
                tool: "helper".into(),
            },
        ];
        validate_runtime_tool_args(&good).unwrap();

        for bad in [
            RuntimeToolArg::MountPath {
                mount: "project".into(),
                relative: "scene/main.tscn".into(),
            },
            RuntimeToolArg::MountPath {
                mount: "project".into(),
                relative: "../escape".into(),
            },
            RuntimeToolArg::MountPath {
                mount: "project".into(),
                relative: r"windows\escape".into(),
            },
            RuntimeToolArg::Literal {
                value: format!("{HOST_TOOL_ARG_PREFIX}forged"),
            },
            RuntimeToolArg::ToolPath {
                tool: "../helper".into(),
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }

        let wire = serde_json::to_value(Response::ToolExecuteV7 {
            id: "typed-1".into(),
            parent: "request-1".into(),
            name: "probe".into(),
            args: good,
            stdin: vec![],
            timeout_ms: 1_000,
            cwd: None,
        })
        .unwrap();
        assert_eq!(wire["type"], "tool_execute_v7");
        assert_eq!(wire["args"][1]["kind"], "mount_path");
        assert_eq!(wire["args"][2]["kind"], "tool_path");
    }

    fn job_wait_context() -> (DriverExecutionContext, mpsc::UnboundedReceiver<Response>) {
        let cancellation = CancellationToken::new();
        let (output, receiver) = mpsc::unbounded_channel();
        (
            DriverExecutionContext {
                request_id: "job-wait-request".into(),
                session: "owner-session".into(),
                native_target: None,
                cancellation: cancellation.clone(),
                output,
                interfaces: DriverInterfaces {
                    host_tools: true,
                    ..Default::default()
                },
                protocol: 8,
                tool_calls: Arc::new(Mutex::new(BTreeMap::new())),
                tool_jobs: Arc::new(Mutex::new(BTreeMap::new())),
                tool_sessions: Arc::new(Mutex::new(BTreeMap::new())),
                operation_permit: PermitInvocation::new(
                    "job-wait-request",
                    &cancellation,
                    Arc::new(PermitChannel::default()),
                ),
            },
            receiver,
        )
    }

    #[tokio::test]
    async fn legacy_typed_tools_reject_host_protocol_and_non_root_mounts_before_execution() {
        let (mut context, mut receiver) = job_wait_context();
        let error = context
            .execute_legacy_runtime_tool_args(
                "probe",
                vec![],
                vec![],
                std::time::Duration::from_secs(1),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(receiver.try_recv().is_err());
        context.protocol = 4;
        let error = context
            .execute_legacy_runtime_tool_args(
                "probe",
                vec![RuntimeToolArg::MountPath {
                    mount: "project".into(),
                    relative: "child".into(),
                }],
                vec![],
                std::time::Duration::from_secs(1),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn job_wait_collects_only_the_exact_host_job_terminal_result() {
        let (context, mut receiver) = job_wait_context();
        let job = RuntimeToolJob {
            id: "job-wait-1".into(),
        };
        let worker = context.clone();
        let worker_job = job.clone();
        let waiting = tokio::spawn(async move { worker.wait_runtime_tool_job(&worker_job).await });
        for status in [
            RuntimeToolJobStatus::Running,
            RuntimeToolJobStatus::Succeeded {
                output: ToolExecutionOutput {
                    exit_code: 0,
                    stdout: b"native-proof".to_vec(),
                    stderr: vec![],
                },
            },
        ] {
            let Response::ToolJobStatus {
                id,
                parent,
                job: requested,
            } = receiver.recv().await.unwrap()
            else {
                panic!("expected job status control");
            };
            assert_eq!(parent, "job-wait-request");
            assert_eq!(requested, job);
            context
                .tool_jobs
                .lock()
                .await
                .remove(&id)
                .unwrap()
                .send(Ok(ToolJobReply::Status {
                    job: job.clone(),
                    status,
                }))
                .unwrap();
        }
        assert_eq!(waiting.await.unwrap().unwrap().stdout, b"native-proof");
        assert!(context.tool_jobs.lock().await.is_empty());
    }

    #[tokio::test]
    async fn job_wait_does_not_report_known_cancellation_until_host_reaps_the_job() {
        let (context, mut receiver) = job_wait_context();
        let job = RuntimeToolJob {
            id: "job-wait-2".into(),
        };
        context.cancellation.cancel();
        let worker = context.clone();
        let worker_job = job.clone();
        let waiting = tokio::spawn(async move { worker.wait_runtime_tool_job(&worker_job).await });
        for status in [
            RuntimeToolJobStatus::Cancelling,
            RuntimeToolJobStatus::Cancelled,
        ] {
            let Response::ToolJobCancel {
                id,
                parent,
                job: requested,
            } = receiver.recv().await.unwrap()
            else {
                panic!("expected cleanup control");
            };
            assert_eq!(parent, "job-wait-request");
            assert_eq!(requested, job);
            assert!(
                !waiting.is_finished(),
                "wait must retain the request until cleanup is terminal"
            );
            context
                .tool_jobs
                .lock()
                .await
                .remove(&id)
                .unwrap()
                .send(Ok(ToolJobReply::Status {
                    job: job.clone(),
                    status,
                }))
                .unwrap();
        }
        let error = waiting.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn job_wait_keeps_cleanup_failure_outcome_unknown() {
        let (context, mut receiver) = job_wait_context();
        let job = RuntimeToolJob {
            id: "job-wait-3".into(),
        };
        context.cancellation.cancel();
        let worker = context.clone();
        let worker_job = job.clone();
        let waiting = tokio::spawn(async move { worker.wait_runtime_tool_job(&worker_job).await });
        let Response::ToolJobCancel { id, .. } = receiver.recv().await.unwrap() else {
            panic!("expected cleanup control");
        };
        context
            .tool_jobs
            .lock()
            .await
            .remove(&id)
            .unwrap()
            .send(Err(Error::unavailable("cleanup transport closed")))
            .unwrap();
        let error = waiting.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(!error.outcome_known);
    }

    #[tokio::test]
    async fn runtime_tool_job_cancel_remains_available_for_cancelled_request_cleanup() {
        let cancellation = CancellationToken::new();
        let (output, mut receiver) = mpsc::unbounded_channel();
        let tool_jobs = Arc::new(Mutex::new(BTreeMap::new()));
        let context = DriverExecutionContext {
            request_id: "runtime-tool-cleanup".into(),
            session: "owner-session".into(),
            native_target: None,
            cancellation: cancellation.clone(),
            output,
            interfaces: DriverInterfaces {
                host_tools: true,
                ..Default::default()
            },
            protocol: 6,
            tool_calls: Arc::new(Mutex::new(BTreeMap::new())),
            tool_jobs: tool_jobs.clone(),
            tool_sessions: Arc::new(Mutex::new(BTreeMap::new())),
            operation_permit: PermitInvocation::new(
                "runtime-tool-cleanup",
                &cancellation,
                Arc::new(PermitChannel::default()),
            ),
        };
        let job = RuntimeToolJob {
            id: "job-cleanup-1".into(),
        };

        cancellation.cancel();
        let error = context.runtime_tool_job_status(&job).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);

        let cleanup_context = context.clone();
        let cleanup_job = job.clone();
        let cleanup =
            tokio::spawn(
                async move { cleanup_context.cancel_runtime_tool_job(&cleanup_job).await },
            );
        let response = receiver.recv().await.expect("cleanup cancel request");
        let control_id = match response {
            Response::ToolJobCancel {
                id,
                parent,
                job: requested,
            } => {
                assert_eq!(parent, "runtime-tool-cleanup");
                assert_eq!(requested, job);
                id
            }
            other => panic!("unexpected cleanup response: {other:?}"),
        };
        let sender = tool_jobs
            .lock()
            .await
            .remove(&control_id)
            .expect("pending cleanup waiter");
        sender
            .send(Ok(ToolJobReply::Status {
                job: job.clone(),
                status: RuntimeToolJobStatus::Cancelled,
            }))
            .expect("deliver cleanup result");
        assert!(matches!(
            cleanup.await.unwrap().unwrap(),
            RuntimeToolJobStatus::Cancelled
        ));
    }

    fn session_context(
        cancellation: &CancellationToken,
    ) -> (
        DriverExecutionContext,
        mpsc::UnboundedReceiver<Response>,
        ToolSessionWaiters,
    ) {
        let (output, receiver) = mpsc::unbounded_channel();
        let tool_sessions = Arc::new(Mutex::new(BTreeMap::new()));
        let context = DriverExecutionContext {
            request_id: "runtime-session-test".into(),
            session: "owner-session".into(),
            native_target: None,
            cancellation: cancellation.clone(),
            output,
            interfaces: DriverInterfaces {
                host_tools: true,
                ..Default::default()
            },
            protocol: 8,
            tool_calls: Arc::new(Mutex::new(BTreeMap::new())),
            tool_jobs: Arc::new(Mutex::new(BTreeMap::new())),
            tool_sessions: tool_sessions.clone(),
            operation_permit: PermitInvocation::new(
                "runtime-session-test",
                cancellation,
                Arc::new(PermitChannel::default()),
            ),
        };
        (context, receiver, tool_sessions)
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_session_start_is_waited_for_and_can_be_cancelled() {
        let cancellation = CancellationToken::new();
        let (context, mut receiver, tool_sessions) = session_context(&cancellation);
        let start = |context: DriverExecutionContext| {
            tokio::spawn(async move {
                context
                    .start_runtime_tool_session_args(
                        "probe",
                        Vec::new(),
                        std::time::Duration::from_secs(60),
                        None,
                    )
                    .await
            })
        };

        let slow = start(context.clone());
        let Some(Response::ToolSessionStartV8 { id, .. }) = receiver.recv().await else {
            panic!("the session was not asked for");
        };
        tokio::time::sleep(std::time::Duration::from_secs(50)).await;
        let session = RuntimeToolSession {
            id: "tool-session-1".into(),
        };
        let waiter = tool_sessions.lock().await.remove(&id);
        waiter
            .expect("still waiting for the Host")
            .send(Ok(ToolSessionReply::Started(session.clone())))
            .expect("deliver session start");
        assert_eq!(slow.await.unwrap().unwrap(), session);

        let abandoned = start(context);
        receiver.recv().await.expect("a second session start");
        cancellation.cancel();
        let error = abandoned.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(tool_sessions.lock().await.is_empty());
    }

    #[tokio::test]
    async fn runtime_tool_session_roundtrip_is_bounded_and_cleanup_survives_cancel() {
        let cancellation = CancellationToken::new();
        let (context, mut receiver, tool_sessions) = session_context(&cancellation);

        let start_context = context.clone();
        let start = tokio::spawn(async move {
            start_context
                .start_runtime_tool_session_args(
                    "probe",
                    vec![RuntimeToolArg::Literal {
                        value: "--session".into(),
                    }],
                    std::time::Duration::from_secs(60),
                    None,
                )
                .await
        });
        let start_response = receiver.recv().await.expect("session start request");
        let start_id = match start_response {
            Response::ToolSessionStartV8 {
                id,
                parent,
                name,
                lifetime_ms,
                ..
            } => {
                assert_eq!(parent, "runtime-session-test");
                assert_eq!(name, "probe");
                assert_eq!(lifetime_ms, 60_000);
                id
            }
            other => panic!("unexpected session start response: {other:?}"),
        };
        let session = RuntimeToolSession {
            id: "tool-session-1".into(),
        };
        tool_sessions
            .lock()
            .await
            .remove(&start_id)
            .expect("pending session start waiter")
            .send(Ok(ToolSessionReply::Started(session.clone())))
            .expect("deliver session start");
        assert_eq!(start.await.unwrap().unwrap(), session);

        let request_context = context.clone();
        let request_session = session.clone();
        let request = tokio::spawn(async move {
            request_context
                .runtime_tool_session_request(
                    &request_session,
                    b"ping".to_vec(),
                    std::time::Duration::from_secs(2),
                )
                .await
        });
        let frame_response = receiver.recv().await.expect("session frame request");
        let frame_id = match frame_response {
            Response::ToolSessionRequest {
                id,
                parent,
                session: requested_session,
                payload,
                timeout_ms,
            } => {
                assert_eq!(parent, "runtime-session-test");
                assert_eq!(requested_session, session);
                assert_eq!(payload, b"ping");
                assert_eq!(timeout_ms, 2_000);
                id
            }
            other => panic!("unexpected session frame response: {other:?}"),
        };
        tool_sessions
            .lock()
            .await
            .remove(&frame_id)
            .expect("pending session frame waiter")
            .send(Ok(ToolSessionReply::Frame {
                session: session.clone(),
                payload: b"pong".to_vec(),
            }))
            .expect("deliver session frame");
        assert_eq!(request.await.unwrap().unwrap(), b"pong");

        cancellation.cancel();
        let error = context
            .runtime_tool_session_request(
                &session,
                b"late".to_vec(),
                std::time::Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);

        let close_context = context.clone();
        let close_session = session.clone();
        let close = tokio::spawn(async move {
            close_context
                .close_runtime_tool_session(&close_session)
                .await
        });
        let close_response = receiver.recv().await.expect("session close request");
        let close_id = match close_response {
            Response::ToolSessionClose {
                id,
                parent,
                session: requested_session,
            } => {
                assert_eq!(parent, "runtime-session-test");
                assert_eq!(requested_session, session);
                id
            }
            other => panic!("unexpected session close response: {other:?}"),
        };
        tool_sessions
            .lock()
            .await
            .remove(&close_id)
            .expect("pending session close waiter")
            .send(Ok(ToolSessionReply::Closed(session)))
            .expect("deliver session close");
        close.await.unwrap().unwrap();

        assert!(
            validate_runtime_tool_session_frame(
                &vec![0u8; MAX_TOOL_SESSION_FRAME_BYTES + 1],
                1_000,
            )
            .is_err()
        );
        assert!(
            validate_runtime_tool_session_frame(
                b"bounded-long-operation",
                MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS,
            )
            .is_ok()
        );
        assert!(
            validate_runtime_tool_session_frame(
                b"too-long-operation",
                MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS + 1,
            )
            .is_err()
        );
    }

    #[test]
    fn v8_runtime_tool_system_config_is_declared_and_version_gated() {
        let mut candidate = manifest();
        candidate.protocol = 8;
        candidate.interfaces.host_tools = true;
        candidate.system_config = vec![SystemConfigMount {
            root: "font-config".into(),
            destination: "/etc/fonts".into(),
        }];
        candidate.tools = vec![DriverToolMount {
            root: "tool-root".into(),
            name: "probe".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec!["font-config".into()],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: None,
            windows_lpac: Vec::new(),
        }];
        candidate.validate().unwrap();

        let mut v7 = candidate.clone();
        v7.protocol = 7;
        assert!(matches!(
            v7.validate(),
            Err(error) if error.code == ErrorCode::Unsupported
        ));

        let mut undeclared = candidate.clone();
        undeclared.tools[0].system_config = vec!["missing-config".into()];
        assert!(matches!(
            undeclared.validate(),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let encoded = serde_json::to_value(&candidate).unwrap();
        assert_eq!(encoded["tools"][0]["system_config"][0], "font-config");
    }

    #[test]
    fn runtime_tool_mode_hides_platform_specific_execution() {
        let cancellation = CancellationToken::new();
        let (output, _receiver) = mpsc::unbounded_channel();
        let context = DriverExecutionContext {
            request_id: "runtime-tool-test".into(),
            session: "owner-session".into(),
            native_target: None,
            cancellation: cancellation.clone(),
            output,
            interfaces: DriverInterfaces {
                host_tools: true,
                ..Default::default()
            },
            protocol: 4,
            tool_calls: Arc::new(Mutex::new(BTreeMap::new())),
            tool_jobs: Arc::new(Mutex::new(BTreeMap::new())),
            tool_sessions: Arc::new(Mutex::new(BTreeMap::new())),
            operation_permit: PermitInvocation::new(
                "runtime-tool-test",
                &cancellation,
                Arc::new(PermitChannel::default()),
            ),
        };

        #[cfg(target_os = "windows")]
        assert_eq!(
            context.runtime_tool_mode("probe").unwrap(),
            RuntimeToolMode::HostMediated
        );
        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                context.runtime_tool_mode("probe").unwrap(),
                RuntimeToolMode::Materialized
            );
            let mut v5 = context.clone();
            v5.protocol = 5;
            assert_eq!(
                v5.runtime_tool_mode("probe").unwrap(),
                RuntimeToolMode::HostMediated
            );
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        assert!(matches!(
            context.runtime_tool_mode("probe"),
            Err(error) if error.code == ErrorCode::Unsupported
        ));

        assert!(context.runtime_tool_mode("../probe").is_err());
    }

    #[test]
    fn executable_mounts_must_be_read_only_and_wire_compatible() {
        let mut candidate = manifest();
        candidate.mounts.push(DriverMount {
            root: "runtime".into(),
            read_only: true,
            execute: true,
        });
        candidate.validate().unwrap();
        let encoded = serde_json::to_value(&candidate).unwrap();
        assert_eq!(encoded["mounts"][0]["execute"], true);

        candidate.mounts[0].read_only = false;
        assert!(candidate.validate().is_err());

        let mut data_only = manifest();
        data_only.mounts.push(DriverMount {
            root: "media".into(),
            read_only: true,
            execute: false,
        });
        let encoded = serde_json::to_value(&data_only).unwrap();
        assert!(encoded["mounts"][0].get("execute").is_none());
    }

    #[test]
    fn artifact_port_tags_are_machine_readable_and_bounded() {
        assert_eq!(
            artifact_input_tag("model/3d").unwrap(),
            "artifact-in:model/3d"
        );
        assert_eq!(
            artifact_output_tag("video/clip").unwrap(),
            "artifact-out:video/clip"
        );
        for bad in ["Model/3d", "model", "model/", "model/3d/raw", "model/_3d"] {
            assert!(artifact_input_tag(bad).is_err(), "{bad}");
        }

        let identity = manifest().identity().unwrap();
        let mut descriptor = CommandDescriptor {
            name: "driver.fixture.export".into(),
            version: "1".into(),
            description: "Export fixture".into(),
            input_schema: serde_json::json!({"type":"object"}),
            output_schema: serde_json::json!({"type":"object"}),
            requires: vec![identity.id.clone()],
            risk: Risk::ReadOnly,
            idempotency: Idempotency::ReadOnly,
            timeout_ms: 1000,
            dry_run: true,
            interactive_consent: false,
            backends: vec![identity.id.clone()],
        };
        let good = Capability {
            descriptor: descriptor.clone(),
            aliases: vec![],
            tags: vec!["artifact-out:model/3d".into()],
            object_types: vec![],
        };
        good.validate_for(&identity).unwrap();
        descriptor.name = "driver.fixture.bad-export".into();
        let bad = Capability {
            descriptor,
            aliases: vec![],
            tags: vec!["artifact-out:Model/3d".into()],
            object_types: vec![],
        };
        assert!(bad.validate_for(&identity).is_err());
    }

    #[test]
    fn capability_cannot_escape_driver_namespace_or_scope() {
        let identity = manifest().identity().unwrap();
        let descriptor = CommandDescriptor {
            name: "driver.fixture.inspect".into(),
            version: "1".into(),
            description: "Inspect fixture".into(),
            input_schema: serde_json::json!({"type":"object","additionalProperties":false}),
            output_schema: serde_json::json!({"type":"object"}),
            requires: vec![identity.id.clone()],
            risk: Risk::ReadOnly,
            idempotency: Idempotency::ReadOnly,
            timeout_ms: 1000,
            dry_run: true,
            interactive_consent: false,
            backends: vec![identity.id.clone()],
        };
        Capability {
            descriptor: descriptor.clone(),
            aliases: vec![],
            tags: vec![],
            object_types: vec![],
        }
        .validate_for(&identity)
        .unwrap();
        let mut bad = descriptor;
        bad.name = "doctor".into();
        assert!(
            Capability {
                descriptor: bad,
                aliases: vec![],
                tags: vec![],
                object_types: vec![],
            }
            .validate_for(&identity)
            .is_err()
        );
    }
}

#[cfg(test)]
mod materialized_lifecycle_tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_lifecycle_never_needs_a_runtime_or_spawns() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        let error = execute_materialized_runtime_tool(
            "node",
            vec![],
            vec![],
            std::time::Duration::from_secs(1),
            None,
            cancellation,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert!(error.outcome_known);
    }

    #[tokio::test]
    async fn lifecycle_reuses_existing_argument_budget_without_expanding_it() {
        let error = execute_materialized_runtime_tool(
            "node",
            vec!["x".repeat(MAX_TOOL_ARG_BYTES + 1)],
            vec![],
            std::time::Duration::from_secs(1),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[tokio::test]
    async fn lifecycle_rejects_noncanonical_tool_names_before_resolution() {
        let error = execute_materialized_runtime_tool(
            "../node",
            vec![],
            vec![],
            std::time::Duration::from_secs(1),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }
}
