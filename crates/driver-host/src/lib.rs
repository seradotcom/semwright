//! Sandboxed persistent application-driver host. Drivers are mounted into the broker as Providers.
#[cfg(any(unix, windows))]
mod loopback;
mod native_mux;
mod operation_permits;
mod profile_observation;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod runtime_stderr;
mod startup_stderr;
mod stdin_custody;
mod tool_sessions;
mod voice_alignment;
#[cfg(any(target_os = "linux", test))]
mod voice_profile_scripts;
pub use profile_observation::HostProfileObservation;
pub use startup_stderr::{DriverStartupStderrCustody, DriverStartupStderrSnapshot};

pub use stdin_custody::{
    HostChildCompletion, HostStdinCapture, HostStdinCustody, HostStdinCustodyLosses,
    HostStdinCustodyReceiver, HostStdinTerminalUnavailable, HostStdinWriteTerminal,
};
#[cfg(any(unix, windows))]
mod owner_workspace_mounts;

use async_trait::async_trait;
use semwright_backend_api::provider::OwnerOperationAuthority;
use semwright_backend_api::{
    Context, ProvidedCapability, Provider, ProviderInterfaces, ProviderSignal,
};
use semwright_driver_sdk::{
    DriverInterfaces, DriverRequestContext, MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS, Manifest, Request,
    Response, RuntimeToolArg, RuntimeToolCwd, RuntimeToolJob, RuntimeToolJobStatus,
    RuntimeToolSession, ToolExecutionOutput, capabilities_digest, descriptor_digest,
    validate_runtime_tool_args, validate_runtime_tool_execute_request,
    validate_runtime_tool_job_start,
};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use semwright_driver_sdk::{DriverToolMount, SystemConfigMount};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use semwright_platform_api::launch::{
    HostToolArgRef, Mount, MountClass, ResourceLimits, SANDBOX_HOST_TOOL_CWD_ENV,
    SANDBOX_HOST_TOOL_TYPED_ARGS_ENV, SandboxSpec, SealedToolMount, SealedToolSource,
    encode_host_tool_arg_ref,
};
use semwright_platform_api::launch::{
    SandboxCpuAccounting, SandboxProcess, SandboxStdin, SandboxStdout,
};
use semwright_policy::FilesystemGrant;
use semwright_protocol::{read_frame, write_frame};
use semwright_types::{
    CapabilityStatus, CommandDescriptor, Error, ErrorCode, Feature, NativeTarget, ProviderIdentity,
    Result, unique_id,
};
use serde::Serialize;
use serde_json::{Value, json};
#[cfg(all(test, unix))]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::{
    fd::AsRawFd,
    unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, RwLock as StdRwLock},
    time::Duration,
};
#[cfg(target_os = "linux")]
use std::{ffi::CString, os::fd::FromRawFd};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(all(test, unix))]
use tokio::process::Command;
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio_util::sync::CancellationToken;

struct StagedFile(PathBuf);
impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
struct SealedTool {
    name: String,
    sha256: String,
    // Own the immutable sealed memfd for the full provider lifetime.
    _file: std::fs::File,
    // Read-only descriptor inherited only by Bubblewrap so --file can
    // materialize the verified bytes at a fixed executable path inside the
    // private mount namespace.
    data_file: std::fs::File,
}
#[cfg(unix)]
impl SealedTool {
    fn sandbox_mount(&self) -> semwright_platform_api::launch::SealedToolMount {
        let _sealed_owner_fd = self._file.as_raw_fd();
        semwright_platform_api::launch::SealedToolMount {
            source: semwright_platform_api::launch::SealedToolSource::UnixFd(
                self.data_file.as_raw_fd(),
            ),
            name: self.name.clone(),
        }
    }

    #[cfg(target_os = "linux")]
    fn duplicate_data_file_inheritable(&self) -> Result<std::fs::File> {
        // SAFETY: F_DUPFD duplicates the live read-only descriptor and intentionally omits
        // FD_CLOEXEC so Bubblewrap can consume it through --file in a nested tool child.
        let fd = unsafe { libc::fcntl(self.data_file.as_raw_fd(), libc::F_DUPFD, 3) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: fcntl returned a new owned descriptor on success.
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone)]
struct SealedTool {
    name: String,
    staged: Arc<StagedFile>,
    sha256: String,
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct LinuxBrokerTool {
    name: String,
    staged: Arc<StagedFile>,
    sha256: String,
    dependency_file: Arc<std::fs::File>,
}
#[cfg(target_os = "linux")]
fn fresh_linux_dependency_file(source: &std::fs::File) -> Result<std::fs::File> {
    let proc_path = CString::new(format!("/proc/self/fd/{}", source.as_raw_fd()))
        .map_err(|_| Error::invalid("Invalid Linux dependency descriptor path"))?;
    // Re-open the sealed inode for every invocation. F_DUPFD/dup would share
    // the same open-file offset, allowing Bubblewrap --file to consume the
    // descriptor once and leave a later invocation at EOF.
    // SAFETY: proc_path is a live NUL-terminated path to a Host-owned sealed file.
    let fd = unsafe { libc::open(proc_path.as_ptr(), libc::O_RDONLY) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: open returned a new owned descriptor on success.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    // Make the intended inheritance/offset contract explicit and fail closed.
    // SAFETY: fd is live; F_GETFD reads scalar descriptor flags and has no pointer arguments.
    let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    // SAFETY: fd is live; F_GETFL reads scalar status flags and has no pointer arguments.
    let status_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: fd is live; SEEK_SET with a scalar offset has no pointer arguments.
    let offset = unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
    if fd_flags < 0
        || status_flags < 0
        || fd_flags & libc::FD_CLOEXEC != 0
        || status_flags & libc::O_ACCMODE != libc::O_RDONLY
        || offset != 0
    {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Linux runtime-tool dependency descriptor is not fresh/read-only/inheritable",
        ));
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
impl LinuxBrokerTool {
    fn fresh_dependency_file(&self) -> Result<std::fs::File> {
        fresh_linux_dependency_file(&self.dependency_file)
    }
}

// Hashing large native binaries and waiting for Bubblewrap's child metadata
// are blocking preparation. Keep both off the protocol executor so bounded
// job/session controls remain responsive while the original checks run.
#[cfg(target_os = "linux")]
async fn verify_linux_broker_tool(tool: &LinuxBrokerTool) -> Result<()> {
    let tool = tool.clone();
    tokio::task::spawn_blocking(move || {
        semwright_platform_services::verify_sealed_tool_executable(&tool.staged.0, &tool.sha256)
            .map(|_| ())
    })
    .await
    .map_err(|_| {
        Error::new(
            ErrorCode::Internal,
            "Linux runtime-tool verifier task failed",
        )
    })?
}

#[cfg(target_os = "linux")]
async fn spawn_linux_broker_tool(
    spec: SandboxSpec,
    dependency_files: Vec<(String, std::fs::File)>,
    cancellation: Option<CancellationToken>,
    stderr: Option<Arc<dyn semwright_platform_api::launch::SandboxStderrObserver>>,
) -> Result<SandboxProcess> {
    // Linux PR_SET_PDEATHSIG is tied to the thread that created the child.
    // A Tokio blocking worker may retire after ten idle seconds, causing
    // Bubblewrap --die-with-parent to kill an otherwise live native session.
    // Retain a dedicated launcher thread for the exact SandboxProcess lifetime.
    // Parent-death protection, pidfd cleanup and sandbox limits remain active.
    let runtime = tokio::runtime::Handle::current();
    let (release, lifetime) = std::sync::mpsc::channel::<()>();
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("semwright-tool-launcher".into())
        .spawn(move || {
            let _entered = runtime.enter();
            let result = if cancellation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                Err(Error::new(
                    ErrorCode::Cancelled,
                    "Linux runtime-tool preparation cancelled",
                ))
            } else {
                semwright_platform_services::sandbox_spawn_with_stderr_observer(&spec, stderr)
            }
            .map(|process| process.with_launcher_guard(release));
            // The fresh descriptors live through Bubblewrap's bounded materialization handshake.
            drop(dependency_files);
            // If the receiver disappeared, dropping the process also releases the launcher.
            let _ = result_tx.send(result);
            let _ = lifetime.recv();
        })
        .map_err(|_| {
            Error::new(
                ErrorCode::Internal,
                "Linux runtime-tool launcher thread failed",
            )
        })?;
    result_rx.await.map_err(|_| {
        Error::new(
            ErrorCode::Internal,
            "Linux runtime-tool launcher response failed",
        )
    })?
}

// Only the Linux and Windows host-tool launchers read the arguments.
#[cfg_attr(not(any(target_os = "linux", target_os = "windows")), allow(dead_code))]
enum HostToolArgs {
    Raw(Vec<String>),
    Typed(Vec<RuntimeToolArg>),
}

fn redact_host_tool_error(error: Error, message: &'static str) -> Error {
    // Test builds of live driver suites can opt in to see the original Host class
    // and fixed message before redaction. Product builds never enable this feature.
    #[cfg(feature = "tool-failure-diagnostics")]
    eprintln!(
        "host tool failure before redaction: code={:?} outcome_known={} message={}",
        error.code, error.outcome_known, error.message
    );
    let mut redacted = Error::new(error.code, message);
    redacted.outcome_known = error.outcome_known;
    redacted
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn prepare_host_tool_args(
    contract: &DriverToolMount,
    args: HostToolArgs,
) -> Result<(Vec<String>, BTreeSet<String>, bool)> {
    match args {
        HostToolArgs::Raw(args) => Ok((args, BTreeSet::new(), false)),
        HostToolArgs::Typed(args) => {
            validate_runtime_tool_args(&args)?;
            let mut encoded = Vec::with_capacity(args.len());
            let mut dependencies = BTreeSet::new();
            for argument in args {
                match argument {
                    RuntimeToolArg::Literal { value } => encoded.push(value),
                    RuntimeToolArg::MountPath { mount, relative } => {
                        if !contract.mounts.contains(&mount) {
                            return Err(Error::new(
                                ErrorCode::PolicyDenied,
                                "Runtime-tool path argument exceeds the tool mount allowlist",
                            ));
                        }
                        encoded.push(encode_host_tool_arg_ref(&HostToolArgRef::MountPath {
                            mount,
                            relative,
                        })?);
                    }
                    RuntimeToolArg::ToolPath { tool } => {
                        if !voice_alignment::is_ordinary_tool(&tool)
                            || !contract.dependencies.contains(&tool)
                        {
                            return Err(Error::new(
                                ErrorCode::PolicyDenied,
                                "Runtime-tool dependency argument exceeds the tool dependency allowlist",
                            ));
                        }
                        dependencies.insert(tool.clone());
                        encoded.push(encode_host_tool_arg_ref(&HostToolArgRef::ToolPath {
                            tool,
                        })?);
                    }
                }
            }
            Ok((encoded, dependencies, true))
        }
    }
}

#[async_trait]
trait HostToolExecutor: Send + Sync {
    async fn execute(
        &self,
        name: &str,
        args: HostToolArgs,
        stdin: Vec<u8>,
        timeout_ms: u64,
        cwd: Option<RuntimeToolCwd>,
        detached: bool,
        cancellation: CancellationToken,
        charged_cpu_seconds: Arc<Mutex<u64>>,
        stdin_custody: Option<stdin_custody::StdinWriteTicket>,
    ) -> Result<ToolExecutionOutput>;

    async fn start_session(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<SandboxProcess>;
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
const MAX_HOST_TOOL_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_HOST_TOOL_CALLS: usize = 8;
const MAX_HOST_TOOL_JOBS: usize = 8;
const MAX_HOST_TOOL_SESSION_FRAME_BYTES: usize = 256 * 1024;
const MAX_DROPPED_SESSION_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone)]
struct HostToolJobEntry {
    owner_session: String,
    cancellation: CancellationToken,
    status: Arc<Mutex<RuntimeToolJobStatus>>,
    native_mux: Option<Arc<native_mux::Observation>>,
    voice_alignment: Option<Arc<voice_alignment::Observation>>,
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn host_tool_system_config_mounts(
    root_spec: &SandboxSpec,
    system_config: &[SystemConfigMount],
) -> Result<BTreeMap<String, Mount>> {
    let materialized = root_spec
        .mounts
        .iter()
        .filter(|mount| mount.class == MountClass::SystemConfig)
        .map(|mount| (mount.logical_name.as_str(), mount))
        .collect::<BTreeMap<_, _>>();
    let mut by_root = BTreeMap::new();
    for declared in system_config {
        let relative = declared.destination.strip_prefix("/etc").map_err(|_| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver system-config destination escaped /etc",
            )
        })?;
        let logical_name = relative
            .to_str()
            .ok_or_else(|| Error::invalid("Driver system-config destination must be UTF-8"))?
            .trim_start_matches('/');
        let mount = materialized.get(logical_name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver system-config mount disappeared before Host-tool delegation",
            )
        })?;
        if by_root
            .insert(declared.root.clone(), (*mount).clone())
            .is_some()
        {
            return Err(Error::invalid(
                "Driver system-config roots must remain unique",
            ));
        }
    }
    Ok(by_root)
}

async fn write_host_tool_session_frame(output: &mut SandboxStdin, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_HOST_TOOL_SESSION_FRAME_BYTES {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime-tool session frame exceeds Host bound",
        ));
    }
    let length = u32::try_from(payload.len()).map_err(|_| {
        Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime-tool session frame length overflowed",
        )
    })?;
    output.write_all(&length.to_be_bytes()).await?;
    output.write_all(payload).await?;
    output.flush().await?;
    Ok(())
}

/// An answer over the bound is read to its end and dropped, so `ResourceExhausted` leaves the
/// session in order for the next request. After any other error it cannot be used again.
async fn read_host_tool_session_frame(input: &mut SandboxStdout) -> Result<Vec<u8>> {
    let mut header = [0u8; 4];
    input.read_exact(&mut header).await?;
    let length = u32::from_be_bytes(header) as usize;
    if length > MAX_HOST_TOOL_SESSION_FRAME_BYTES {
        if length > MAX_DROPPED_SESSION_FRAME_BYTES {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Runtime-tool session response length is not credible",
            ));
        }
        let mut chunk = [0u8; 8192];
        let mut left = length;
        while left > 0 {
            let part = left.min(chunk.len());
            input.read_exact(&mut chunk[..part]).await?;
            left -= part;
        }
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Runtime-tool session response exceeds Host bound",
        ));
    }
    let mut payload = vec![0u8; length];
    input.read_exact(&mut payload).await?;
    Ok(payload)
}

#[cfg(target_os = "windows")]
struct HostToolBroker {
    tools: BTreeMap<String, SealedTool>,
    contracts: BTreeMap<String, DriverToolMount>,
    workspace_mounts: BTreeMap<String, Mount>,
    system_config_mounts: BTreeMap<String, Mount>,
    template: SandboxSpec,
    operation_cpu_seconds: u64,
}

#[cfg(target_os = "windows")]
impl HostToolBroker {
    fn new(
        root_spec: &SandboxSpec,
        tools: &[SealedTool],
        contracts: &[DriverToolMount],
        system_config: &[SystemConfigMount],
        operation_cpu_seconds: u64,
    ) -> Result<Self> {
        let mut by_name = BTreeMap::new();
        for tool in tools {
            if by_name.insert(tool.name.clone(), tool.clone()).is_some() {
                return Err(Error::invalid("Duplicate Host-mediated sealed tool"));
            }
        }
        let workspace_mounts = root_spec
            .mounts
            .iter()
            .filter(|mount| mount.class == MountClass::Workspace)
            .map(|mount| (mount.logical_name.clone(), mount.clone()))
            .collect::<BTreeMap<_, _>>();
        let system_config_mounts = host_tool_system_config_mounts(root_spec, system_config)?;
        let mut contract_by_name = BTreeMap::new();
        for contract in contracts {
            if !by_name.contains_key(&contract.name)
                || contract
                    .mounts
                    .iter()
                    .any(|mount| !workspace_mounts.contains_key(mount))
                || contract
                    .system_config
                    .iter()
                    .any(|root| !system_config_mounts.contains_key(root))
                || contract
                    .dependencies
                    .iter()
                    .any(|dependency| !by_name.contains_key(dependency))
                || contract_by_name
                    .insert(contract.name.clone(), contract.clone())
                    .is_some()
            {
                return Err(Error::invalid(
                    "Host-mediated tool contract does not match sealed tool/mount authority",
                ));
            }
        }
        if contract_by_name.len() != by_name.len() {
            return Err(Error::invalid(
                "Every sealed Host tool requires one matching manifest contract",
            ));
        }
        let mut template = root_spec.clone();
        template.mounts.clear();
        template.environment.clear();
        template.sealed_tools.clear();
        // Tool subprocesses never inherit the driver root spec wholesale. Workspace and
        // system-config authority are selected explicitly by the tool contract; secrets, network
        // and loopback authority remain absent.
        template.network = false;
        Ok(Self {
            tools: by_name,
            contracts: contract_by_name,
            workspace_mounts,
            system_config_mounts,
            template,
            operation_cpu_seconds,
        })
    }
}

#[cfg(target_os = "windows")]
#[async_trait]
impl HostToolExecutor for HostToolBroker {
    async fn execute(
        &self,
        name: &str,
        args: HostToolArgs,
        stdin_bytes: Vec<u8>,
        timeout_ms: u64,
        cwd: Option<RuntimeToolCwd>,
        detached: bool,
        cancellation: CancellationToken,
        charged_cpu_seconds: Arc<Mutex<u64>>,
        _stdin_custody: Option<stdin_custody::StdinWriteTicket>,
    ) -> Result<ToolExecutionOutput> {
        match &args {
            HostToolArgs::Raw(raw) => {
                if detached {
                    validate_runtime_tool_job_start(
                        name,
                        raw,
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                } else {
                    validate_runtime_tool_execute_request(
                        name,
                        raw,
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                }
            }
            HostToolArgs::Typed(typed) => {
                validate_runtime_tool_args(typed)?;
                if detached {
                    validate_runtime_tool_job_start(
                        name,
                        &[],
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                } else {
                    validate_runtime_tool_execute_request(
                        name,
                        &[],
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                }
            }
        }
        if detached && self.operation_cpu_seconds != 0 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Detached runtime-tool jobs do not yet provide aggregate per-operation CPU accounting",
            ));
        }
        let tool = self.tools.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested an ungranted sealed tool",
            )
        })?;
        // Bind each invocation to the exact Host-staged immutable bytes while
        // allowing Windows' supported x64 user-mode emulation for sealed tools on ARM64.
        let _ = semwright_platform_services::verify_sealed_tool_executable(
            &tool.staged.0,
            &tool.sha256,
        )?;

        let remaining_operation_cpu = if self.operation_cpu_seconds == 0 {
            None
        } else {
            let charged = *charged_cpu_seconds.lock().await;
            Some(
                self.operation_cpu_seconds
                    .checked_sub(charged)
                    .filter(|remaining| *remaining > 0)
                    .ok_or_else(|| {
                        Error::new(
                            ErrorCode::ResourceExhausted,
                            "Host-mediated sealed tool exhausted the parent operation CPU budget",
                        )
                    })?,
            )
        };

        let contract = self.contracts.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested a sealed tool without a manifest contract",
            )
        })?;
        let (prepared_args, dependencies, typed_args) = prepare_host_tool_args(contract, args)?;
        let mut spec = self.template.clone();
        spec.staged_executable = tool.staged.0.clone();
        spec.args = prepared_args;
        apply_tool_workload(spec.limits.as_mut(), contract)?;
        let mut selected_mounts = contract
            .mounts
            .iter()
            .map(|mount| {
                self.workspace_mounts.get(mount).cloned().ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Host-mediated tool mount authority disappeared",
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        selected_mounts.extend(
            contract
                .system_config
                .iter()
                .map(|root| {
                    self.system_config_mounts.get(root).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorCode::PolicyDenied,
                            "Host-mediated tool system-config authority disappeared",
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
        spec.mounts = selected_mounts;
        spec.windows_lpac = contract.windows_lpac.clone();
        spec.environment.clear();
        spec.environment.push((
            semwright_platform_api::launch::SANDBOX_HOST_TOOL_CHILD_ENV.into(),
            "1".into(),
        ));
        if typed_args {
            spec.environment
                .push((SANDBOX_HOST_TOOL_TYPED_ARGS_ENV.into(), "1".into()));
        }
        spec.sealed_tools = dependencies
            .iter()
            .map(|dependency| {
                let dependency_tool = self.tools.get(dependency).ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Runtime-tool dependency disappeared from Host staging",
                    )
                })?;
                Ok(SealedToolMount {
                    source: SealedToolSource::VerifiedFile {
                        path: dependency_tool.staged.0.clone(),
                        sha256: dependency_tool.sha256.clone(),
                    },
                    name: dependency_tool.name.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(cwd) = cwd {
            if !contract.mounts.contains(&cwd.mount) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime tool working directory is outside the tool mount allowlist",
                ));
            }
            let mount = self.workspace_mounts.get(&cwd.mount).ok_or_else(|| {
                Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime tool working-directory mount disappeared",
                )
            })?;
            let mut directory = mount.source.clone();
            if !cwd.relative.is_empty() {
                directory.push(&cwd.relative);
            }
            let metadata = std::fs::metadata(&directory).map_err(|_| {
                Error::new(
                    ErrorCode::NotFound,
                    "Runtime tool working directory is unavailable",
                )
            })?;
            if !metadata.is_dir() {
                return Err(Error::invalid(
                    "Runtime tool working directory is not a directory",
                ));
            }
            spec.environment.push((
                SANDBOX_HOST_TOOL_CWD_ENV.into(),
                directory.to_string_lossy().into_owned(),
            ));
        }
        let timeout = Duration::from_millis(timeout_ms);
        let timeout_cpu_seconds = timeout
            .as_secs()
            .saturating_add(u64::from(timeout.subsec_nanos() != 0))
            .max(1);
        spec.limits = Some(match spec.limits.take() {
            Some(limit) => ResourceLimits {
                open_files: limit.open_files,
                processes: limit.processes,
                cpu_seconds: tool_cpu_seconds(&limit, timeout_cpu_seconds)
                    .min(remaining_operation_cpu.unwrap_or(u64::MAX)),
                address_space_bytes: limit.address_space_bytes,
                file_size_bytes: limit.file_size_bytes,
                writable_memory_bytes: limit.writable_memory_bytes,
            },
            None => ResourceLimits {
                open_files: 64,
                processes: 8,
                cpu_seconds: timeout_cpu_seconds.min(remaining_operation_cpu.unwrap_or(u64::MAX)),
                address_space_bytes: 512 * 1024 * 1024,
                file_size_bytes: 16 * 1024 * 1024,
                writable_memory_bytes: None,
            },
        });

        let stderr = Arc::new(runtime_stderr::RuntimeToolStderr::default());
        let mut child = semwright_platform_services::sandbox_spawn_with_stderr_observer(
            &spec,
            Some(stderr.clone()),
        )?;
        let cpu_accounting = child.cpu_accounting();
        let mut child_stdin = child.take_stdin()?;
        let child_stdout = child.take_stdout()?;

        let execution = async {
            // A tool may exit, or close its stdin, before it has read the whole
            // program. That is the tool's own outcome: report its exit code and
            // stdout rather than an opaque Host pipe failure.
            let written = async {
                if !stdin_bytes.is_empty() {
                    child_stdin.write_all(&stdin_bytes).await?;
                }
                child_stdin.shutdown().await
            }
            .await;
            match written {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(error) => return Err(error.into()),
            }
            drop(child_stdin);

            let mut stdout = Vec::new();
            let mut bounded = child_stdout.take((MAX_HOST_TOOL_OUTPUT_BYTES + 1) as u64);
            bounded.read_to_end(&mut stdout).await?;
            if stdout.len() > MAX_HOST_TOOL_OUTPUT_BYTES {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Host-mediated sealed tool output exceeded its bound",
                ));
            }

            let exit_code = child.wait_exit_code().await?.ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Host-mediated sealed tool did not expose an exit code",
                )
            })?;
            let captured_stderr = stderr.finish().await?;
            #[cfg(feature = "tool-failure-diagnostics")]
            if exit_code != 0 {
                let tail = |bytes: &[u8]| {
                    String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(4096)..]).into_owned()
                };
                eprintln!(
                    "host tool exited nonzero: exit={:#010x} stdout_bytes={} stdout_tail=\n{}\nstderr_tail=\n{}",
                    exit_code as u32,
                    stdout.len(),
                    tail(&stdout),
                    tail(&captured_stderr)
                );
            }
            let output = ToolExecutionOutput {
                exit_code,
                stdout,
                stderr: captured_stderr,
            };
            output.validate()?;
            Ok(output)
        };

        enum ToolCompletion {
            Finished(Result<ToolExecutionOutput>),
            Cancelled,
            TimedOut,
        }
        let completion = tokio::select! {
            biased;
            _ = cancellation.cancelled() => ToolCompletion::Cancelled,
            error = stderr.failure() => ToolCompletion::Finished(Err(error)),
            result = execution => ToolCompletion::Finished(result),
            _ = tokio::time::sleep(timeout) => ToolCompletion::TimedOut,
        };
        let result = match completion {
            ToolCompletion::Finished(Ok(output)) => Ok(output),
            ToolCompletion::Finished(Err(error)) => {
                let _ = child.kill().await;
                Err(error)
            }
            ToolCompletion::Cancelled => {
                let _ = child.kill().await;
                Err(Error::new(
                    ErrorCode::Cancelled,
                    "Host-mediated sealed tool was cancelled",
                ))
            }
            ToolCompletion::TimedOut => {
                #[cfg(feature = "tool-failure-diagnostics")]
                {
                    let captured = stderr.snapshot();
                    let tail = &captured[captured.len().saturating_sub(4096)..];
                    eprintln!(
                        "host tool timed out; stderr so far=\n{}",
                        String::from_utf8_lossy(tail)
                    );
                }
                let _ = child.kill().await;
                Err(Error::new(
                    ErrorCode::Timeout,
                    "Host-mediated sealed tool timed out",
                ))
            }
        };

        if self.operation_cpu_seconds != 0 {
            let accounting = cpu_accounting.ok_or_else(|| {
                Error::new(
                    ErrorCode::Unsupported,
                    "Host-mediated sealed tool lacks Windows Job CPU accounting",
                )
            })?;
            let consumed = accounting.total_cpu_time()?;
            let charge = consumed
                .as_secs()
                .saturating_add(u64::from(consumed.subsec_nanos() != 0));
            let mut charged = charged_cpu_seconds.lock().await;
            *charged = charged.saturating_add(charge);
            if *charged > self.operation_cpu_seconds {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Host-mediated sealed tools exceeded the parent operation CPU budget",
                ));
            }
        }

        result
    }

    async fn start_session(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<SandboxProcess> {
        validate_runtime_tool_args(&args)?;
        if self.operation_cpu_seconds != 0 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Persistent runtime-tool sessions do not yet provide aggregate per-operation CPU accounting",
            ));
        }
        let tool = self.tools.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested an ungranted sealed session tool",
            )
        })?;
        let _ = semwright_platform_services::verify_sealed_tool_executable(
            &tool.staged.0,
            &tool.sha256,
        )?;
        let contract = self.contracts.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested a sealed session tool without a manifest contract",
            )
        })?;
        let (prepared_args, dependencies, typed_args) =
            prepare_host_tool_args(contract, HostToolArgs::Typed(args))?;
        if !typed_args {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Persistent runtime-tool sessions require typed Host arguments",
            ));
        }

        let mut spec = self.template.clone();
        spec.staged_executable = tool.staged.0.clone();
        spec.args = prepared_args;
        apply_session_limits(spec.limits.as_mut(), contract)?;
        let mut selected_mounts = contract
            .mounts
            .iter()
            .map(|mount| {
                self.workspace_mounts.get(mount).cloned().ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Host-mediated session mount authority disappeared",
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        selected_mounts.extend(
            contract
                .system_config
                .iter()
                .map(|root| {
                    self.system_config_mounts.get(root).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorCode::PolicyDenied,
                            "Host-mediated session system-config authority disappeared",
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
        spec.mounts = selected_mounts;
        spec.windows_lpac = contract.windows_lpac.clone();
        spec.environment.clear();
        spec.environment.push((
            semwright_platform_api::launch::SANDBOX_HOST_TOOL_CHILD_ENV.into(),
            "1".into(),
        ));
        spec.environment
            .push((SANDBOX_HOST_TOOL_TYPED_ARGS_ENV.into(), "1".into()));
        spec.sealed_tools = dependencies
            .iter()
            .map(|dependency| {
                let dependency_tool = self.tools.get(dependency).ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Runtime-tool session dependency disappeared from Host staging",
                    )
                })?;
                Ok(SealedToolMount {
                    source: SealedToolSource::VerifiedFile {
                        path: dependency_tool.staged.0.clone(),
                        sha256: dependency_tool.sha256.clone(),
                    },
                    name: dependency_tool.name.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if let Some(cwd) = cwd {
            if !contract.mounts.contains(&cwd.mount) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime-tool session working directory is outside the tool mount allowlist",
                ));
            }
            let mount = self.workspace_mounts.get(&cwd.mount).ok_or_else(|| {
                Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime-tool session working-directory mount disappeared",
                )
            })?;
            if !mount.source.is_dir() {
                return Err(Error::invalid(
                    "Runtime-tool session working directory is not a directory",
                ));
            }
            spec.environment.push((
                SANDBOX_HOST_TOOL_CWD_ENV.into(),
                mount.source.to_string_lossy().into_owned(),
            ));
        }
        semwright_platform_services::sandbox_spawn(&spec)
    }
}

/// Apply a tool's declared workload. The reservation grows, and the driver's own
/// bound still applies to memory: private writable memory of each process on
/// Linux, where shared memory and temporary files are not covered, and committed
/// memory of the whole process tree on Windows.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn apply_tool_workload(
    limits: Option<&mut ResourceLimits>,
    contract: &DriverToolMount,
) -> Result<()> {
    let Some(resources) = contract.resources.as_ref().filter(|_| !contract.nvidia_gpu) else {
        return Ok(());
    };
    let limits = limits.ok_or_else(|| {
        Error::new(
            ErrorCode::PolicyDenied,
            "Tool workload requires an existing bounded resource template",
        )
    })?;
    if resources.open_files != limits.open_files
        || resources.processes != limits.processes
        || resources.operation_cpu_seconds != 0
        || resources.cpu_seconds < limits.cpu_seconds
        || resources.address_space_bytes < limits.address_space_bytes
        || resources.file_size_bytes < limits.file_size_bytes
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Tool workload may only widen address space, CPU seconds and file size",
        ));
    }
    limits.writable_memory_bytes = Some(limits.address_space_bytes);
    limits.address_space_bytes = resources.address_space_bytes;
    limits.cpu_seconds = resources.cpu_seconds;
    limits.file_size_bytes = resources.file_size_bytes;
    Ok(())
}

/// CPU seconds for one tool process. A declared workload keeps its own bound,
/// because parallel encoders spend more CPU than wall time and the deadline
/// still ends the whole process tree.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn tool_cpu_seconds(limits: &ResourceLimits, deadline: u64) -> u64 {
    if limits.writable_memory_bytes.is_some() {
        limits.cpu_seconds
    } else {
        limits.cpu_seconds.min(deadline)
    }
}

/// The manifest's limits, checked first, and then the processor time of a whole session.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn apply_session_limits(
    mut limits: Option<&mut ResourceLimits>,
    contract: &DriverToolMount,
) -> Result<()> {
    apply_tool_workload(limits.as_deref_mut(), contract)?;
    if let Some(limits) = limits {
        limits.cpu_seconds = tool_sessions::CPU_SECONDS;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_linux_session_limits(spec: &mut SandboxSpec, contract: &DriverToolMount) -> Result<()> {
    apply_linux_gpu_tool_resources(spec, contract)?;
    apply_session_limits(spec.limits.as_mut(), contract)
}

#[cfg(target_os = "linux")]
fn apply_linux_gpu_tool_resources(
    spec: &mut SandboxSpec,
    contract: &DriverToolMount,
) -> Result<()> {
    let Some(resources) = contract.resources.as_ref().filter(|_| contract.nvidia_gpu) else {
        return Ok(());
    };
    if !spec.nvidia_gpu || !contract.nvidia_gpu || contract.name != "blender-session-runner" {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Native address-space override requires the selected authorized GPU runner",
        ));
    }
    let limits = spec.limits.as_mut().ok_or_else(|| {
        Error::new(
            ErrorCode::PolicyDenied,
            "GPU native override requires an existing bounded resource template",
        )
    })?;
    if !(134_217_728..=8_589_934_592).contains(&resources.address_space_bytes)
        || resources.open_files != limits.open_files
        || resources.processes != limits.processes
        || resources.cpu_seconds != limits.cpu_seconds
        || resources.operation_cpu_seconds != 0
        || resources.file_size_bytes != limits.file_size_bytes
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "GPU native override may change only address space within 8 GiB",
        ));
    }
    limits.address_space_bytes = resources.address_space_bytes;
    Ok(())
}

#[cfg(target_os = "linux")]
struct LinuxHostToolBroker {
    tools: BTreeMap<String, LinuxBrokerTool>,
    contracts: BTreeMap<String, DriverToolMount>,
    workspace_mounts: BTreeMap<String, Mount>,
    system_config_mounts: BTreeMap<String, Mount>,
    template: SandboxSpec,
    operation_cpu_seconds: u64,
    nvidia_gpu: bool,
    voice_profile_scripts: voice_profile_scripts::VoiceProfileMount,
}

#[cfg(target_os = "linux")]
impl LinuxHostToolBroker {
    fn new(
        root_spec: &SandboxSpec,
        tools: &[LinuxBrokerTool],
        contracts: &[DriverToolMount],
        system_config: &[SystemConfigMount],
        operation_cpu_seconds: u64,
        nvidia_gpu: bool,
        voice_profile_scripts: voice_profile_scripts::VoiceProfileMount,
    ) -> Result<Self> {
        let mut by_name = BTreeMap::new();
        for tool in tools {
            if by_name.insert(tool.name.clone(), tool.clone()).is_some() {
                return Err(Error::invalid("Duplicate Linux Host-mediated sealed tool"));
            }
        }
        let workspace_mounts = root_spec
            .mounts
            .iter()
            .filter(|mount| mount.class == MountClass::Workspace)
            .map(|mount| (mount.logical_name.clone(), mount.clone()))
            .collect::<BTreeMap<_, _>>();
        let system_config_mounts = host_tool_system_config_mounts(root_spec, system_config)?;
        let mut contract_by_name = BTreeMap::new();
        for contract in contracts {
            if !by_name.contains_key(&contract.name)
                || contract
                    .mounts
                    .iter()
                    .any(|mount| !workspace_mounts.contains_key(mount))
                || contract
                    .system_config
                    .iter()
                    .any(|root| !system_config_mounts.contains_key(root))
                || contract
                    .dependencies
                    .iter()
                    .any(|dependency| !by_name.contains_key(dependency))
                || contract_by_name
                    .insert(contract.name.clone(), contract.clone())
                    .is_some()
            {
                return Err(Error::invalid(
                    "Linux Host-tool contract does not match sealed tool/mount authority",
                ));
            }
        }
        if contract_by_name.len() != by_name.len() {
            return Err(Error::invalid(
                "Every Linux Host tool requires one matching manifest contract",
            ));
        }

        let mut template = root_spec.clone();
        template.mounts.clear();
        template.environment.clear();
        template.sealed_tools.clear();
        template.network = false;
        template.nvidia_gpu = false;
        Ok(Self {
            tools: by_name,
            contracts: contract_by_name,
            workspace_mounts,
            system_config_mounts,
            template,
            operation_cpu_seconds,
            nvidia_gpu,
            voice_profile_scripts,
        })
    }
}

#[cfg(target_os = "linux")]
fn linux_host_tool_cpu_limit(timeout: Duration) -> u64 {
    timeout
        .as_secs()
        .saturating_add(u64::from(timeout.subsec_nanos() != 0))
        .max(5)
}

#[cfg(target_os = "linux")]
#[async_trait]
impl HostToolExecutor for LinuxHostToolBroker {
    async fn execute(
        &self,
        name: &str,
        args: HostToolArgs,
        stdin_bytes: Vec<u8>,
        timeout_ms: u64,
        cwd: Option<RuntimeToolCwd>,
        detached: bool,
        cancellation: CancellationToken,
        _charged_cpu_seconds: Arc<Mutex<u64>>,
        mut stdin_custody: Option<stdin_custody::StdinWriteTicket>,
    ) -> Result<ToolExecutionOutput> {
        if let Some(ticket) = stdin_custody.as_mut() {
            ticket.linux_broker_entered();
        }
        match &args {
            HostToolArgs::Raw(raw) => {
                if detached {
                    validate_runtime_tool_job_start(
                        name,
                        raw,
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                } else {
                    validate_runtime_tool_execute_request(
                        name,
                        raw,
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                }
            }
            HostToolArgs::Typed(typed) => {
                validate_runtime_tool_args(typed)?;
                if detached {
                    validate_runtime_tool_job_start(
                        name,
                        &[],
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                } else {
                    validate_runtime_tool_execute_request(
                        name,
                        &[],
                        &stdin_bytes,
                        timeout_ms,
                        cwd.as_ref(),
                    )?;
                }
            }
        }
        if self.operation_cpu_seconds != 0 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Linux Host-mediated tools do not yet provide aggregate per-operation CPU accounting",
            ));
        }
        let tool = self.tools.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested an ungranted Linux sealed tool",
            )
        })?;
        verify_linux_broker_tool(tool).await?;
        let contract = self.contracts.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested a Linux sealed tool without a manifest contract",
            )
        })?;
        let (prepared_args, dependencies, typed_args) = prepare_host_tool_args(contract, args)?;

        let mut spec = self.template.clone();
        spec.staged_executable = tool.staged.0.clone();
        spec.args = prepared_args;
        spec.nvidia_gpu = self.nvidia_gpu && contract.nvidia_gpu;
        apply_linux_gpu_tool_resources(&mut spec, contract)?;
        apply_tool_workload(spec.limits.as_mut(), contract)?;
        let voice_profile = self.voice_profile_scripts.for_tool(name)?;
        let mut selected_mounts = contract
            .mounts
            .iter()
            .map(|mount| {
                let mut selected = self.workspace_mounts.get(mount).cloned().ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Linux Host-tool mount authority disappeared",
                    )
                })?;
                if let Some(source) =
                    voice_profile.and_then(|profile| profile.source_for_mount(mount))
                {
                    selected.source = source.to_owned();
                }
                Ok(selected)
            })
            .collect::<Result<Vec<_>>>()?;
        selected_mounts.extend(
            contract
                .system_config
                .iter()
                .map(|root| {
                    self.system_config_mounts.get(root).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorCode::PolicyDenied,
                            "Linux Host-tool system-config authority disappeared",
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
        spec.mounts = selected_mounts;
        spec.environment.clear();
        spec.environment.push((
            semwright_platform_api::launch::SANDBOX_HOST_TOOL_CHILD_ENV.into(),
            "1".into(),
        ));
        if typed_args {
            spec.environment
                .push((SANDBOX_HOST_TOOL_TYPED_ARGS_ENV.into(), "1".into()));
        }
        let dependency_files = dependencies
            .iter()
            .map(|dependency| {
                let dependency_tool = self.tools.get(dependency).ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Linux runtime-tool dependency disappeared from Host staging",
                    )
                })?;
                Ok((
                    dependency_tool.name.clone(),
                    dependency_tool.fresh_dependency_file()?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        spec.sealed_tools = dependency_files
            .iter()
            .map(|(name, file)| SealedToolMount {
                source: SealedToolSource::UnixFd(file.as_raw_fd()),
                name: name.clone(),
            })
            .collect();
        if let Some(cwd) = cwd {
            if !contract.mounts.contains(&cwd.mount) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime tool working directory is outside the Linux tool mount allowlist",
                ));
            }
            spec.environment.push((
                SANDBOX_HOST_TOOL_CWD_ENV.into(),
                format!("/workspace/{}", cwd.mount),
            ));
        }

        let timeout = Duration::from_millis(timeout_ms);
        // semwright-sandbox enforces a five-second minimum RLIMIT_CPU.
        // Wall-clock timeout remains the stricter deadline for shorter tool calls.
        let timeout_cpu_seconds = linux_host_tool_cpu_limit(timeout);
        spec.limits = Some(match spec.limits.take() {
            Some(limit) => ResourceLimits {
                open_files: limit.open_files,
                processes: limit.processes,
                cpu_seconds: tool_cpu_seconds(&limit, timeout_cpu_seconds),
                address_space_bytes: limit.address_space_bytes,
                file_size_bytes: limit.file_size_bytes,
                writable_memory_bytes: limit.writable_memory_bytes,
            },
            None => ResourceLimits {
                open_files: 64,
                processes: 8,
                cpu_seconds: timeout_cpu_seconds,
                address_space_bytes: 512 * 1024 * 1024,
                file_size_bytes: 16 * 1024 * 1024,
                writable_memory_bytes: None,
            },
        });

        let deadline = tokio::time::Instant::now() + timeout;
        let stderr = Arc::new(runtime_stderr::RuntimeToolStderr::default());
        let mut child = spawn_linux_broker_tool(
            spec,
            dependency_files,
            Some(cancellation.clone()),
            Some(stderr.clone()),
        )
        .await?;
        let child_completion = stdin_custody
            .as_mut()
            .and_then(stdin_custody::StdinWriteTicket::take_child_completion);
        let execution = async {
            // Every failure after a child has been returned crosses the same
            // uncertain-outcome boundary, including missing pipe handles.
            let mut child_stdin = child.take_stdin()?;
            let child_stdout = child.take_stdout()?;
            stdin_custody::write_all_observed(&mut child_stdin, &stdin_bytes, stdin_custody)
                .await?;
            child_stdin.shutdown().await?;
            drop(child_stdin);

            let mut stdout = Vec::new();
            let mut bounded = child_stdout.take((MAX_HOST_TOOL_OUTPUT_BYTES + 1) as u64);
            bounded.read_to_end(&mut stdout).await?;
            if stdout.len() > MAX_HOST_TOOL_OUTPUT_BYTES {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Linux Host-mediated sealed tool output exceeded its bound",
                ));
            }
            let exit_code = child.wait_exit_code().await?.ok_or_else(|| {
                Error::new(
                    ErrorCode::BackendFailed,
                    "Linux Host-mediated sealed tool did not expose an exit code",
                )
            })?;
            let captured_stderr = stderr.finish().await?;
            let output = ToolExecutionOutput {
                exit_code,
                stdout,
                stderr: captured_stderr,
            };
            output.validate()?;
            Ok(output)
        };

        enum ToolCompletion {
            Finished(Result<ToolExecutionOutput>),
            Cancelled,
            TimedOut,
        }
        let completion = tokio::select! {
            biased;
            _ = cancellation.cancelled() => ToolCompletion::Cancelled,
            error = stderr.failure() => ToolCompletion::Finished(Err(error)),
            _ = tokio::time::sleep_until(deadline) => ToolCompletion::TimedOut,
            result = execution => ToolCompletion::Finished(result),
        };
        match completion {
            ToolCompletion::Finished(Ok(output)) => {
                if let Some(ticket) = child_completion {
                    ticket.finish(&output);
                }
                Ok(output)
            }
            ToolCompletion::Finished(Err(error)) => {
                let _ = child.kill().await;
                // Output/read/wait failure cannot roll back effects of a tool
                // that has already started. Keep its code and uncertainty.
                Err(error.uncertain())
            }
            ToolCompletion::Cancelled => {
                let _ = child.kill().await;
                Err(Error::new(
                    ErrorCode::Cancelled,
                    "Linux Host-mediated sealed tool was cancelled",
                )
                .uncertain())
            }
            ToolCompletion::TimedOut => {
                let _ = child.kill().await;
                Err(Error::new(
                    ErrorCode::Timeout,
                    "Linux Host-mediated sealed tool timed out",
                )
                .uncertain())
            }
        }
    }

    async fn start_session(
        &self,
        name: &str,
        args: Vec<RuntimeToolArg>,
        cwd: Option<RuntimeToolCwd>,
    ) -> Result<SandboxProcess> {
        validate_runtime_tool_args(&args)?;
        if self.operation_cpu_seconds != 0 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Persistent runtime-tool sessions do not yet provide aggregate per-operation CPU accounting",
            ));
        }
        let tool = self.tools.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested an ungranted Linux session tool",
            )
        })?;
        verify_linux_broker_tool(tool).await?;
        let contract = self.contracts.get(name).ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "Driver requested a Linux session tool without a manifest contract",
            )
        })?;
        let (prepared_args, dependencies, typed_args) =
            prepare_host_tool_args(contract, HostToolArgs::Typed(args))?;
        if !typed_args {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Persistent runtime-tool sessions require typed Host arguments",
            ));
        }

        let mut spec = self.template.clone();
        spec.staged_executable = tool.staged.0.clone();
        spec.args = prepared_args;
        spec.nvidia_gpu = self.nvidia_gpu && contract.nvidia_gpu;
        apply_linux_session_limits(&mut spec, contract)?;
        let mut selected_mounts = contract
            .mounts
            .iter()
            .map(|mount| {
                self.workspace_mounts.get(mount).cloned().ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Linux Host-session mount authority disappeared",
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        selected_mounts.extend(
            contract
                .system_config
                .iter()
                .map(|root| {
                    self.system_config_mounts.get(root).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorCode::PolicyDenied,
                            "Linux Host-session system-config authority disappeared",
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?,
        );
        spec.mounts = selected_mounts;
        spec.environment.clear();
        spec.environment.push((
            semwright_platform_api::launch::SANDBOX_HOST_TOOL_CHILD_ENV.into(),
            "1".into(),
        ));
        spec.environment
            .push((SANDBOX_HOST_TOOL_TYPED_ARGS_ENV.into(), "1".into()));
        let dependency_files = dependencies
            .iter()
            .map(|dependency| {
                let dependency_tool = self.tools.get(dependency).ok_or_else(|| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Linux runtime-tool session dependency disappeared from Host staging",
                    )
                })?;
                Ok((
                    dependency_tool.name.clone(),
                    dependency_tool.fresh_dependency_file()?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        spec.sealed_tools = dependency_files
            .iter()
            .map(|(name, file)| SealedToolMount {
                source: SealedToolSource::UnixFd(file.as_raw_fd()),
                name: name.clone(),
            })
            .collect();
        if let Some(cwd) = cwd {
            if !contract.mounts.contains(&cwd.mount) {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Runtime-tool session working directory is outside the Linux tool mount allowlist",
                ));
            }
            spec.environment.push((
                SANDBOX_HOST_TOOL_CWD_ENV.into(),
                format!("/workspace/{}", cwd.mount),
            ));
        }
        spawn_linux_broker_tool(spec, dependency_files, None, None).await
    }
}

#[cfg(target_os = "linux")]
fn stage_linux_broker_tool(
    path: &Path,
    digest: &str,
    name: &str,
    state: &Path,
    dependency_file: std::fs::File,
) -> Result<LinuxBrokerTool> {
    let bytes = semwright_platform_services::verify_sealed_tool_executable(path, digest)?;
    let staged_path = state.join(format!("driver-host-tool-{name}-{}", unique_id()));
    let staged = Arc::new(StagedFile(staged_path.clone()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    file.set_permissions(std::fs::Permissions::from_mode(0o500))?;
    drop(file);
    let _ = semwright_platform_services::verify_sealed_tool_executable(&staged_path, digest)?;
    Ok(LinuxBrokerTool {
        name: name.to_owned(),
        staged,
        sha256: digest.to_ascii_lowercase(),
        dependency_file: Arc::new(dependency_file),
    })
}

#[cfg(target_os = "windows")]
fn seal_verified_tool(path: &Path, digest: &str, name: &str, state: &Path) -> Result<SealedTool> {
    let bytes = semwright_platform_services::verify_sealed_tool_executable(path, digest)?;
    let staged_path = state.join(format!("driver-tool-{name}-{}.exe", unique_id()));
    let staged = Arc::new(StagedFile(staged_path.clone()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged_path)?;
    semwright_platform_services::protect_owner_only_file(&staged_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    // Re-attest the exact private copy that will become visible to the LPAC child.
    let _ = semwright_platform_services::verify_sealed_tool_executable(&staged_path, digest)?;
    Ok(SealedTool {
        name: name.to_owned(),
        staged,
        sha256: profile_observation::sha256_bytes(&bytes),
    })
}

#[cfg(target_os = "linux")]
fn seal_verified_tool(path: &Path, digest: &str, name: &str) -> Result<SealedTool> {
    let bytes = semwright_platform_services::verify_sealed_tool_executable(path, digest)?;
    let label = CString::new(format!("semwright-tool-{name}"))
        .map_err(|_| Error::invalid("Invalid tool name"))?;
    // SAFETY: label is a live NUL-terminated CString and flags contain no pointers.
    let fd =
        unsafe { libc::memfd_create(label.as_ptr(), libc::MFD_ALLOW_SEALING | libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: memfd_create returned a new owned descriptor on success.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(&bytes)?;
    file.sync_all()?;
    // SAFETY: fd is live and fchmod only reads scalar arguments.
    if unsafe { libc::fchmod(fd, 0o500) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fd is a live memfd created with MFD_ALLOW_SEALING.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: F_GET_SEALS returns scalar seal bits for a live memfd.
    let actual = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
    if actual < 0 || actual & seals != seals {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Driver tool memfd could not be sealed",
        ));
    }
    let proc_path = CString::new(format!("/proc/self/fd/{fd}"))
        .map_err(|_| Error::invalid("Invalid sealed tool descriptor path"))?;
    // Re-open the sealed inode read-only. This descriptor deliberately omits
    // O_CLOEXEC so Bubblewrap can consume it with --file; the original
    // read-write memfd stays CLOEXEC and sealed.
    // SAFETY: proc_path is a live NUL-terminated path to the sealed memfd.
    let data_fd = unsafe { libc::open(proc_path.as_ptr(), libc::O_RDONLY) };
    if data_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: open returned a new owned read-only descriptor on success.
    let data_file = unsafe { std::fs::File::from_raw_fd(data_fd) };
    // SAFETY: F_GETFD reads scalar descriptor flags only.
    let fd_flags = unsafe { libc::fcntl(data_fd, libc::F_GETFD) };
    // SAFETY: F_GETFL reads scalar file status flags only.
    let status_flags = unsafe { libc::fcntl(data_fd, libc::F_GETFL) };
    if fd_flags < 0
        || status_flags < 0
        || fd_flags & libc::FD_CLOEXEC != 0
        || status_flags & libc::O_ACCMODE != libc::O_RDONLY
    {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Driver tool materialization descriptor is not read-only/inheritable",
        ));
    }
    Ok(SealedTool {
        name: name.to_owned(),
        _file: file,
        data_file,
        sha256: profile_observation::sha256_bytes(&bytes),
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
fn seal_verified_tool(_path: &Path, _digest: &str, _name: &str) -> Result<SealedTool> {
    Err(Error::new(
        ErrorCode::Unsupported,
        "Sealed Driver Host tools are not implemented on this platform",
    ))
}

fn verify_owned_executable(path: &Path, digest: &str) -> Result<Vec<u8>> {
    semwright_platform_services::verify_executable(path, digest)
}

#[cfg(target_os = "linux")]
fn one_process_cpu_ticks(pid: u32) -> Result<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| Error::unavailable("Driver process CPU accounting disappeared"))?;
    let end = stat
        .rfind(')')
        .ok_or_else(|| Error::new(ErrorCode::Internal, "Malformed /proc process stat"))?;
    let fields = stat[end + 1..].split_whitespace().collect::<Vec<_>>();
    if fields.len() <= 14 {
        return Err(Error::new(
            ErrorCode::Internal,
            "Malformed /proc process CPU fields",
        ));
    }
    let mut total = 0u64;
    // After the command name, indexes 11..=14 are utime, stime, cutime and cstime.
    // Including waited-for children plus live descendants prevents secondary runners from
    // escaping a per-operation CPU budget.
    for field in &fields[11..=14] {
        total = total
            .checked_add(
                field
                    .parse::<u64>()
                    .map_err(|_| Error::new(ErrorCode::Internal, "Malformed process CPU ticks"))?,
            )
            .ok_or_else(|| Error::new(ErrorCode::ResourceExhausted, "Process CPU tick overflow"))?;
    }
    Ok(total)
}

#[cfg(target_os = "linux")]
fn process_children(pid: u32) -> Result<Vec<u32>> {
    let task_dir = match std::fs::read_dir(format!("/proc/{pid}/task")) {
        Ok(task_dir) => task_dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut tids = 0usize;
    let mut children = std::collections::BTreeSet::new();
    for entry in task_dir {
        let entry = entry?;
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        tids += 1;
        if tids > 256 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Driver thread count exceeded CPU accounting bounds",
            ));
        }
        let path = format!("/proc/{pid}/task/{tid}/children");
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for child in text.split_whitespace() {
            if let Ok(child) = child.parse::<u32>() {
                children.insert(child);
                if children.len() > 256 {
                    return Err(Error::new(
                        ErrorCode::ResourceExhausted,
                        "Driver child count exceeded CPU accounting bounds",
                    ));
                }
            }
        }
    }
    Ok(children.into_iter().collect())
}

#[cfg(target_os = "linux")]
fn process_tree_cpu_ticks(root: u32) -> Result<u64> {
    let mut pending = vec![root];
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0u64;
    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if seen.len() > 256 {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Driver process tree exceeded CPU accounting bounds",
            ));
        }
        let ticks = match one_process_cpu_ticks(pid) {
            Ok(ticks) => ticks,
            Err(error) if pid != root && error.code == ErrorCode::Unavailable => continue,
            Err(error) => return Err(error),
        };
        total = total
            .checked_add(ticks)
            .ok_or_else(|| Error::new(ErrorCode::ResourceExhausted, "Process CPU tick overflow"))?;
        pending.extend(process_children(pid)?);
    }
    Ok(total)
}

#[cfg(target_os = "linux")]
fn cpu_ticks_per_second() -> Result<u64> {
    // SAFETY: sysconf with _SC_CLK_TCK has no pointer arguments or memory-safety preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks)
        .ok()
        .filter(|ticks| *ticks > 0)
        .ok_or_else(|| Error::new(ErrorCode::Unavailable, "CPU clock tick rate is unavailable"))
}

#[cfg(target_os = "linux")]
async fn wait_for_operation_cpu_budget(
    pid: u32,
    _cpu_accounting: Option<Arc<dyn SandboxCpuAccounting>>,
    seconds: u64,
) -> Result<()> {
    if seconds == 0 {
        return std::future::pending::<Result<()>>().await;
    }
    let start = process_tree_cpu_ticks(pid)?;
    let limit = seconds
        .checked_mul(cpu_ticks_per_second()?)
        .ok_or_else(|| Error::new(ErrorCode::ResourceExhausted, "CPU budget overflow"))?;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let current = process_tree_cpu_ticks(pid)?;
        if current.saturating_sub(start) >= limit {
            return Ok(());
        }
    }
}

#[cfg(target_os = "windows")]
async fn wait_for_operation_cpu_budget(
    _pid: u32,
    cpu_accounting: Option<Arc<dyn SandboxCpuAccounting>>,
    seconds: u64,
) -> Result<()> {
    if seconds == 0 {
        return std::future::pending::<Result<()>>().await;
    }
    let accounting = cpu_accounting.ok_or_else(|| {
        Error::new(
            ErrorCode::Unsupported,
            "Windows sandbox does not expose cumulative Job CPU accounting",
        )
    })?;
    let start = accounting.total_cpu_time()?;
    let limit = Duration::from_secs(seconds);
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let current = accounting.total_cpu_time()?;
        let used = current.checked_sub(start).ok_or_else(|| {
            Error::new(
                ErrorCode::BackendFailed,
                "Windows sandbox CPU accounting moved backwards",
            )
        })?;
        if used >= limit {
            return Ok(());
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
async fn wait_for_operation_cpu_budget(
    _pid: u32,
    _cpu_accounting: Option<Arc<dyn SandboxCpuAccounting>>,
    seconds: u64,
) -> Result<()> {
    if seconds == 0 {
        std::future::pending::<Result<()>>().await
    } else {
        Err(Error::new(
            ErrorCode::Unsupported,
            "Per-operation driver CPU accounting is unavailable on this platform",
        ))
    }
}

fn validate_secret_source(path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        semwright_platform_services::verify_private_data_file(path, 4096)
    }

    #[cfg(not(target_os = "windows"))]
    {
        if std::fs::canonicalize(path)? != path {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver secret source must be canonical",
            ));
        }
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 4096 {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver secret source must be a small regular file",
            ));
        }
        #[cfg(unix)]
        {
            if metadata.uid() != semwright_platform_services::current_uid()
                || metadata.mode() & 0o077 != 0
                || metadata.nlink() != 1
            {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    "Driver secret source must be owner-only and single-linked",
                ));
            }
        }
        Ok(())
    }
}

fn validate_nvidia_gpu_permission(manifest: &Manifest, allow_nvidia_gpu: bool) -> Result<()> {
    if manifest.nvidia_gpu && !allow_nvidia_gpu {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Driver requests NVIDIA compute but owner configuration denies it",
        ));
    }
    if manifest.nvidia_gpu && !cfg!(target_os = "linux") {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "NVIDIA compute is unavailable on this platform",
        ));
    }
    Ok(())
}

fn validate_owner_permissions(
    manifest: &Manifest,
    roots: &[FilesystemGrant],
    allow_network: bool,
) -> Result<()> {
    manifest.validate()?;
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    if manifest.resources.operation_cpu_seconds != 0 {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Per-operation driver CPU accounting is unavailable on this platform",
        ));
    }
    if manifest.network && !allow_network {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Driver requests network but owner configuration denies it",
        ));
    }
    for mount in &manifest.mounts {
        let grant = roots
            .iter()
            .find(|grant| grant.name == mount.root)
            .ok_or_else(|| {
                Error::new(ErrorCode::PolicyDenied, "Driver mount has no owner grant")
            })?;
        if !grant.read || (!mount.read_only && !grant.write) {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver mount exceeds its filesystem grant",
            ));
        }
        #[cfg(unix)]
        if std::fs::canonicalize(&grant.path)? != grant.path {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver filesystem grants must be canonical paths",
            ));
        }
        #[cfg(target_os = "windows")]
        if !grant.path.is_absolute() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Windows driver filesystem grants must use absolute paths",
            ));
        }
    }
    for mount in &manifest.system_config {
        let grant = roots
            .iter()
            .find(|grant| grant.name == mount.root)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PolicyDenied,
                    "Driver system config mount has no owner grant",
                )
            })?;
        if !grant.read {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver system config mount requires a readable owner grant",
            ));
        }
        #[cfg(unix)]
        if std::fs::canonicalize(&grant.path)? != grant.path {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver system config mount requires a canonical owner grant",
            ));
        }
        #[cfg(target_os = "windows")]
        if !grant.path.is_absolute() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Windows driver system config grant must use an absolute path",
            ));
        }
    }
    for secret in &manifest.secrets {
        let grant = roots
            .iter()
            .find(|grant| grant.name == secret.root)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::PolicyDenied,
                    "Driver secret mount has no owner grant",
                )
            })?;
        if !grant.read {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver secret mount requires readable owner grant",
            ));
        }
        validate_secret_source(&grant.path)?;
    }
    if manifest.interfaces.pairing && manifest.protocol < 9 {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Plugin pairing approval requires driver protocol v9",
        ));
    }
    #[cfg(target_os = "windows")]
    if !manifest.tools.is_empty() && (manifest.protocol < 4 || !manifest.interfaces.host_tools) {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Windows sealed tools require Host-mediated driver protocol v4",
        ));
    }
    for tool in &manifest.tools {
        let grant = roots
            .iter()
            .find(|grant| grant.name == tool.root)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Driver tool has no owner grant"))?;
        if !grant.read {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver tool requires readable owner grant",
            ));
        }
        #[cfg(unix)]
        if std::fs::canonicalize(&grant.path)? != grant.path {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Driver tool requires canonical readable owner grant",
            ));
        }
        #[cfg(target_os = "windows")]
        if !grant.path.is_absolute() {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Windows driver tool grant must use an absolute path",
            ));
        }
    }
    if manifest.protocol == 1
        && (manifest.interfaces.dynamic_capabilities
            || manifest.interfaces.cooperative_cancellation
            || manifest.interfaces.events
            || manifest.interfaces.progress
            || manifest.interfaces.artifacts)
    {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Driver protocol v1 cannot negotiate dynamic/events/progress/artifacts/cancellation",
        ));
    }
    if manifest.interfaces.artifacts && !manifest.interfaces.progress {
        return Err(Error::invalid(
            "Driver artifact reporting requires negotiated progress reporting",
        ));
    }
    Ok(())
}

struct Io {
    input: SandboxStdin,
    output: SandboxStdout,
}

struct PendingResponse {
    sender: oneshot::Sender<Response>,
    expects_shutdown: bool,
    allows_host_tools: bool,
    owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
    session: Option<String>,
    /// Cancelled when the caller stops the command, before the driver knows.
    caller: CancellationToken,
    cancellation: CancellationToken,
    charged_tool_cpu_seconds: Arc<Mutex<u64>>,
    native_mux: Option<Arc<native_mux::Observation>>,
    voice_alignment: Option<Arc<voice_alignment::Observation>>,
}

#[derive(Clone)]
struct V2Io {
    input: Arc<Mutex<SandboxStdin>>,
    pending: Arc<Mutex<BTreeMap<String, PendingResponse>>>,
    tool_sessions: Arc<tool_sessions::Sessions>,
}

#[cfg_attr(target_os = "windows", allow(dead_code))]
enum ProtocolIo {
    V1(Mutex<Io>),
    V2(V2Io),
}

impl V2Io {
    /// Must be called inside the runtime that serves the driver.
    fn new(input: SandboxStdin) -> Self {
        let input = Arc::new(Mutex::new(input));
        Self {
            pending: Arc::default(),
            tool_sessions: tool_sessions::Sessions::new(input.clone()),
            input,
        }
    }

    async fn begin(&self, request: &Request, id: &str) -> Result<oneshot::Receiver<Response>> {
        self.begin_with_owner_scope(request, id, None).await
    }

    async fn begin_with_owner_scope(
        &self,
        request: &Request,
        id: &str,
        owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
    ) -> Result<oneshot::Receiver<Response>> {
        let caller = CancellationToken::new();
        self.begin_observed(request, id, caller, owner_scope, None, None)
            .await
    }

    async fn begin_observed(
        &self,
        request: &Request,
        id: &str,
        caller: CancellationToken,
        owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
        native_mux: Option<Arc<native_mux::Observation>>,
        voice_alignment: Option<Arc<voice_alignment::Observation>>,
    ) -> Result<oneshot::Receiver<Response>> {
        if owner_scope.is_some()
            && !matches!(request, Request::Execute { id: request_id, .. } if request_id == id)
        {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Owner operation scope requires the original Execute request",
            ));
        }
        let (sender, receiver) = oneshot::channel();
        let cancellation = CancellationToken::new();
        let (allows_host_tools, session) = match request {
            Request::Execute { context, .. } => (
                true,
                context.as_ref().map(|context| context.session.clone()),
            ),
            _ => (false, None),
        };
        {
            let mut pending = self.pending.lock().await;
            if pending.len() >= 256 {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Driver protocol has too many pending requests",
                ));
            }
            if pending.contains_key(id) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Driver protocol request ID is already pending",
                ));
            }
            pending.insert(
                id.to_owned(),
                PendingResponse {
                    sender,
                    expects_shutdown: matches!(request, Request::Shutdown { id: request_id } if request_id == id),
                    allows_host_tools,
                    owner_scope,
                    session,
                    caller,
                    cancellation,
                    charged_tool_cpu_seconds: Arc::new(Mutex::new(0)),
                    native_mux,
                    voice_alignment,
                },
            );
        }
        let result = {
            let mut input = self.input.lock().await;
            write_frame(&mut *input, request).await
        };
        if let Err(error) = result {
            self.cancel_pending(id).await;
            return Err(error);
        }
        Ok(receiver)
    }

    async fn cancel_pending(&self, id: &str) {
        if let Some(pending) = self.pending.lock().await.remove(id) {
            pending.cancellation.cancel();
        }
    }

    async fn request(&self, request: &Request, id: &str, timeout: Duration) -> Result<Response> {
        let receiver = self.begin(request, id).await?;
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err(Error::unavailable("Driver response channel closed")),
            Err(_) => {
                self.cancel_pending(id).await;
                Err(Error::new(
                    ErrorCode::Timeout,
                    "Driver protocol request timed out",
                ))
            }
        }
    }
}

async fn observe_owned_process_exit(
    child: &mut SandboxProcess,
    terminate: &CancellationToken,
    owner: &operation_permits::OwnerOperations,
) {
    let natural = tokio::select! {
        biased;
        result = child.wait_exit_code() => Some(result),
        _ = terminate.cancelled() => None,
    };
    let clean = match natural {
        // A normal wait can return a nonzero code or None (signal/unknown).
        // It is already reaped; never attempt a second kill in this branch.
        Some(Ok(code)) => Some(code == Some(0)),
        _ => {
            // Failed emergency cleanup still permits a bounded OS wait.
            // Only a confirmed wait discharges custody, never clean authority.
            tokio::time::timeout(Duration::from_secs(4), async {
                let _ = tokio::time::timeout(Duration::from_secs(2), child.kill()).await;
                child.wait_exit_code().await
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(|_| false)
        }
    };
    if let Some(clean) = clean {
        let _ = owner.confirmed_physical_exit(clean);
    }
}

async fn shutdown_owned_driver(
    io: &V2Io,
    owner: &operation_permits::OwnerOperations,
    closed: &CancellationToken,
    terminate: &CancellationToken,
) -> Result<()> {
    let graceful = async {
        // Preserve the owner contract: an already-closed provider cannot
        // acknowledge this new release, even when its OS exit was clean.
        if closed.is_cancelled() {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "Owned driver exited before authenticated shutdown",
            )
            .uncertain());
        }
        let id = unique_id();
        let response = io
            .request(
                &Request::Shutdown { id: id.clone() },
                &id,
                Duration::from_secs(3),
            )
            .await?;
        if !matches!(response, Response::Shutdown { id: response_id } if response_id == id)
            || !owner.shutdown_acknowledged()?
        {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Owned driver shutdown acknowledgement mismatch",
            )
            .uncertain());
        }
        tokio::time::timeout(Duration::from_secs(4), owner.wait_graceful_shutdown())
            .await
            .map_err(|_| {
                Error::new(
                    ErrorCode::Timeout,
                    "Owned driver did not complete graceful shutdown",
                )
                .uncertain()
            })?
    }
    .await;
    if graceful.is_err() {
        // Emergency cleanup never upgrades this original failed result.
        terminate.cancel();
    }
    graceful.map_err(Error::uncertain)
}

fn provider_interfaces(interfaces: DriverInterfaces) -> ProviderInterfaces {
    ProviderInterfaces {
        dynamic_capabilities: interfaces.dynamic_capabilities,
        cooperative_cancellation: interfaces.cooperative_cancellation,
        events: interfaces.events,
        progress: interfaces.progress,
        artifacts: interfaces.artifacts,
        health: interfaces.health,
        native_refs: interfaces.native_refs,
    }
}

fn response_id(response: &Response) -> Option<&str> {
    match response {
        Response::Interfaces { id, .. }
        | Response::Capabilities { id, .. }
        | Response::Result { id, .. }
        | Response::Failure { id, .. }
        | Response::Cancelled { id, .. }
        | Response::Validated { id }
        | Response::Healthy { id, .. }
        | Response::Shutdown { id } => Some(id),
        Response::Ready { .. }
        | Response::Event { .. }
        | Response::PairingRequest { .. }
        | Response::PairingForget { .. }
        | Response::CapabilitiesChanged
        | Response::Progress { .. }
        | Response::ToolExecute { .. }
        | Response::ToolExecuteV7 { .. }
        | Response::ToolJobStart { .. }
        | Response::ToolJobStartV7 { .. }
        | Response::ToolJobStatus { .. }
        | Response::ToolJobCancel { .. }
        | Response::ToolSessionStartV8 { .. }
        | Response::ToolSessionRequest { .. }
        | Response::ToolSessionClose { .. }
        | Response::OperationPermitAcquire { .. }
        | Response::OperationPermitRelease { .. } => None,
    }
}

fn host_tool_parent(
    pending: &BTreeMap<String, PendingResponse>,
    tool_id: &str,
    parent: &str,
) -> Option<(CancellationToken, Arc<Mutex<u64>>, Option<String>)> {
    if pending.contains_key(tool_id) {
        return None;
    }
    pending.get(parent).and_then(|entry| {
        entry.allows_host_tools.then(|| {
            (
                entry.cancellation.clone(),
                entry.charged_tool_cpu_seconds.clone(),
                entry.session.clone(),
            )
        })
    })
}

fn ordinary_host_tool_parent(
    pending: &BTreeMap<String, PendingResponse>,
    tool_id: &str,
    parent: &str,
) -> Option<(CancellationToken, Arc<Mutex<u64>>, Option<String>)> {
    if pending
        .get(parent)
        .is_some_and(|entry| entry.voice_alignment.is_some())
    {
        return None;
    }
    host_tool_parent(pending, tool_id, parent)
}

fn register_host_tool_call(
    calls: &mut BTreeSet<String>,
    parents: &mut BTreeSet<String>,
    id: &str,
    parent: &str,
) -> bool {
    if calls.len() >= MAX_HOST_TOOL_CALLS || calls.contains(id) || parents.contains(parent) {
        return false;
    }
    calls.insert(id.to_owned());
    parents.insert(parent.to_owned());
    true
}

struct V2ReaderProtocol {
    interfaces: DriverInterfaces,
    version: u32,
}

fn spawn_v2_reader(
    mut output: SandboxStdout,
    io: V2Io,
    signals: broadcast::Sender<ProviderSignal>,
    reader_protocol: V2ReaderProtocol,
    tool_broker: Option<Arc<dyn HostToolExecutor>>,
    stdin_custody: Option<stdin_custody::BoundHostStdinCustody>,
    owner_operations: Arc<operation_permits::OwnerOperations>,
    closed: CancellationToken,
    terminate: CancellationToken,
) {
    let V2ReaderProtocol {
        interfaces,
        version: protocol,
    } = reader_protocol;
    let V2Io {
        input,
        pending,
        tool_sessions: host_tool_sessions,
    } = io;
    let tool_calls = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    let tool_parents = Arc::new(Mutex::new(BTreeSet::<String>::new()));
    let host_tool_jobs = Arc::new(Mutex::new(BTreeMap::<String, HostToolJobEntry>::new()));
    tokio::spawn(async move {
        let mut clean_shutdown_eof = false;
        loop {
            // Only EOF before a new frame is a clean stream end. Reuse the
            // bounded parser for the first byte and the rest of each frame.
            let mut first = [0u8; 1];
            match output.read(&mut first).await {
                Ok(0) => {
                    clean_shutdown_eof =
                        protocol >= 9 && owner_operations.shutdown_acknowledged().unwrap_or(false);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
            let mut framed = first.as_slice().chain(&mut output);
            let response = match read_frame::<_, Response>(&mut framed).await {
                Ok(response) => response,
                Err(_) => {
                    break;
                }
            };
            match response {
                Response::OperationPermitAcquire { id, parent } => {
                    if protocol < 9
                        || !operation_permits::valid_id(&id)
                        || !operation_permits::valid_id(&parent)
                        || id == parent
                    {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let authority = {
                        let mut pending = pending.lock().await;
                        if pending.contains_key(&id) {
                            terminate.cancel();
                            closed.cancel();
                            break;
                        }
                        // The marker means original Execute, not host_tools capability.
                        pending
                            .get_mut(&parent)
                            .filter(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                            .and_then(|entry| entry.owner_scope.take())
                    };
                    if owner_operations
                        .acquire_and_reply(id, parent, authority, input.clone(), terminate.clone())
                        .await
                        .is_err()
                    {
                        closed.cancel();
                        break;
                    }
                }
                Response::OperationPermitRelease { id, parent, permit } => {
                    if protocol < 9
                        || !operation_permits::valid_id(&id)
                        || !operation_permits::valid_id(&parent)
                        || !operation_permits::valid_id(&permit)
                        || owner_operations.release(&parent, &permit).is_err()
                    {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                }
                Response::Event { kind, payload } => {
                    if !interfaces.events {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let _ = signals.send(ProviderSignal::Event { kind, payload });
                }
                Response::PairingRequest { prompt } => {
                    if protocol < 9 || !interfaces.pairing || prompt.validate().is_err() {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let _ = signals.send(ProviderSignal::PairingRequested(prompt));
                }
                Response::PairingForget { token } => {
                    if protocol < 9 || !interfaces.pairing || token.validate().is_err() {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let _ = signals.send(ProviderSignal::PairingForgotten(token));
                }
                Response::CapabilitiesChanged => {
                    if !interfaces.dynamic_capabilities {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let _ = signals.send(ProviderSignal::CapabilitiesChanged);
                }
                Response::Progress {
                    id,
                    progress,
                    artifacts,
                } => {
                    if !interfaces.progress
                        || (!artifacts.is_empty() && !interfaces.artifacts)
                        || progress.validate().is_err()
                        || artifacts.len() > 32
                        || artifacts
                            .iter()
                            .any(|artifact| artifact.validate().is_err())
                    {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let _ = signals.send(ProviderSignal::Progress {
                        request_id: id,
                        progress,
                        artifacts,
                    });
                }
                Response::ToolExecute {
                    id,
                    parent,
                    name,
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                    };
                    let valid = protocol >= if cwd.is_some() { 5 } else { 4 }
                        && interfaces.host_tools
                        && voice_alignment::is_ordinary_tool(&name)
                        && validate_runtime_tool_execute_request(
                            &name,
                            &args,
                            &stdin,
                            timeout_ms,
                            cwd.as_ref(),
                        )
                        .is_ok()
                        && parent_state.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let (parent_cancellation, charged_cpu_seconds, _parent_session) =
                        parent_state.expect("validated Host-tool parent");
                    let input = input.clone();
                    let pending = pending.clone();
                    let broker = tool_broker.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let execution_cancellation = CancellationToken::new();
                        let execution = async {
                            match broker {
                                Some(broker) => {
                                    broker
                                        .execute(
                                            &name,
                                            HostToolArgs::Raw(args),
                                            stdin,
                                            timeout_ms,
                                            cwd,
                                            false,
                                            execution_cancellation.clone(),
                                            charged_cpu_seconds,
                                            None,
                                        )
                                        .await
                                }
                                None => Err(Error::new(
                                    ErrorCode::Unsupported,
                                    "Host-mediated sealed tools are unavailable on this platform",
                                )),
                            }
                        };
                        tokio::pin!(execution);
                        let result = tokio::select! {
                            biased;
                            result = &mut execution => result,
                            _ = parent_cancellation.cancelled() => {
                                execution_cancellation.cancel();
                                execution.await
                            },
                            _ = closed_call.cancelled() => {
                                execution_cancellation.cancel();
                                let _ = execution.await;
                                Err(Error::unavailable(
                                    "Driver connection closed during Host-mediated tool execution",
                                ))
                            },
                        };
                        tool_calls.lock().await.remove(&id);
                        tool_parents.lock().await.remove(&parent);

                        let parent_active = {
                            let pending = pending.lock().await;
                            pending.get(&parent).is_some_and(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                        };
                        if !parent_active {
                            return;
                        }

                        let request = match result {
                            Ok(output) => Request::ToolResult { id, output },
                            Err(error) => Request::ToolFailure {
                                id,
                                error: redact_host_tool_error(
                                    error,
                                    "Host-mediated sealed tool failed",
                                ),
                            },
                        };
                        #[cfg(any(target_os = "linux", target_os = "windows"))]
                        let request = match runtime_stderr::bounded_reply(request) {
                            Ok(request) => request,
                            Err(_) => {
                                terminate_call.cancel();
                                closed_call.cancel();
                                return;
                            }
                        };
                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                Response::ToolExecuteV7 {
                    id,
                    parent,
                    name,
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                    };
                    let valid = protocol >= 7
                        && interfaces.host_tools
                        && voice_alignment::is_ordinary_tool(&name)
                        && validate_runtime_tool_args(&args).is_ok()
                        && validate_runtime_tool_execute_request(
                            &name,
                            &[],
                            &stdin,
                            timeout_ms,
                            cwd.as_ref(),
                        )
                        .is_ok()
                        && parent_state.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let (parent_cancellation, charged_cpu_seconds, _parent_session) =
                        parent_state.expect("validated typed Host-tool parent");
                    let input = input.clone();
                    let pending = pending.clone();
                    let broker = tool_broker.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let execution_cancellation = CancellationToken::new();
                        let execution = async {
                            match broker {
                                Some(broker) => {
                                    broker
                                        .execute(
                                            &name,
                                            HostToolArgs::Typed(args),
                                            stdin,
                                            timeout_ms,
                                            cwd,
                                            false,
                                            execution_cancellation.clone(),
                                            charged_cpu_seconds,
                                            None,
                                        )
                                        .await
                                }
                                None => Err(Error::new(
                                    ErrorCode::Unsupported,
                                    "Typed Host-mediated sealed tools are unavailable on this platform",
                                )),
                            }
                        };
                        tokio::pin!(execution);
                        let result = tokio::select! {
                            biased;
                            result = &mut execution => result,
                            _ = parent_cancellation.cancelled() => {
                                execution_cancellation.cancel();
                                execution.await
                            },
                            _ = closed_call.cancelled() => {
                                execution_cancellation.cancel();
                                let _ = execution.await;
                                Err(Error::unavailable(
                                    "Driver connection closed during typed Host-tool execution",
                                ))
                            },
                        };
                        tool_calls.lock().await.remove(&id);
                        tool_parents.lock().await.remove(&parent);

                        let parent_active = {
                            let pending = pending.lock().await;
                            pending.get(&parent).is_some_and(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                        };
                        if !parent_active {
                            return;
                        }

                        let request = match result {
                            Ok(output) => Request::ToolResult { id, output },
                            Err(error) => Request::ToolFailure {
                                id,
                                error: redact_host_tool_error(
                                    error,
                                    "Typed Host-mediated sealed tool failed",
                                ),
                            },
                        };
                        #[cfg(any(target_os = "linux", target_os = "windows"))]
                        let request = match runtime_stderr::bounded_reply(request) {
                            Ok(request) => request,
                            Err(_) => {
                                terminate_call.cancel();
                                closed_call.cancel();
                                return;
                            }
                        };
                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                Response::ToolJobStart {
                    id,
                    parent,
                    name,
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                    };
                    let parent_session = parent_state
                        .as_ref()
                        .and_then(|(_, _, session)| session.clone());
                    let valid = protocol >= 6
                        && interfaces.host_tools
                        && voice_alignment::is_ordinary_tool(&name)
                        && validate_runtime_tool_job_start(
                            &name,
                            &args,
                            &stdin,
                            timeout_ms,
                            cwd.as_ref(),
                        )
                        .is_ok()
                        && parent_session.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let owner_session =
                        parent_session.expect("validated runtime-tool job parent session");
                    let input = input.clone();
                    let pending = pending.clone();
                    let broker = tool_broker.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let host_tool_jobs = host_tool_jobs.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let request = match broker {
                            None => Request::ToolJobFailure {
                                id: id.clone(),
                                error: Error::new(
                                    ErrorCode::Unsupported,
                                    "Detached runtime-tool jobs are unavailable on this platform",
                                ),
                            },
                            Some(broker) => {
                                let job = RuntimeToolJob {
                                    id: format!("tool-job-{}", unique_id()),
                                };
                                let cancellation = CancellationToken::new();
                                let status = Arc::new(Mutex::new(RuntimeToolJobStatus::Running));
                                let inserted = {
                                    let mut jobs = host_tool_jobs.lock().await;
                                    if jobs.len() >= MAX_HOST_TOOL_JOBS {
                                        false
                                    } else {
                                        jobs.insert(
                                            job.id.clone(),
                                            HostToolJobEntry {
                                                owner_session: owner_session.clone(),
                                                cancellation: cancellation.clone(),
                                                status: status.clone(),
                                                native_mux: None,
                                                voice_alignment: None,
                                            },
                                        )
                                        .is_none()
                                    }
                                };
                                if !inserted {
                                    Request::ToolJobFailure {
                                        id: id.clone(),
                                        error: Error::new(
                                            ErrorCode::ResourceExhausted,
                                            "Driver Host has too many detached runtime-tool jobs",
                                        ),
                                    }
                                } else {
                                    let status_task = status.clone();
                                    let cancellation_task = cancellation.clone();
                                    tokio::spawn(async move {
                                        let result = broker
                                            .execute(
                                                &name,
                                                HostToolArgs::Raw(args),
                                                stdin,
                                                timeout_ms,
                                                cwd,
                                                true,
                                                cancellation_task,
                                                Arc::new(Mutex::new(0)),
                                                None,
                                            )
                                            .await;
                                        let next = match result {
                                            Ok(output) => {
                                                RuntimeToolJobStatus::Succeeded { output }
                                            }
                                            Err(error) if error.code == ErrorCode::Cancelled => {
                                                RuntimeToolJobStatus::Cancelled
                                            }
                                            Err(error) => RuntimeToolJobStatus::Failed {
                                                error: redact_host_tool_error(
                                                    error,
                                                    "Host-mediated detached runtime-tool job failed",
                                                ),
                                            },
                                        };
                                        *status_task.lock().await = next;
                                    });
                                    Request::ToolJobStarted {
                                        id: id.clone(),
                                        job,
                                    }
                                }
                            }
                        };

                        tool_calls.lock().await.remove(&id);
                        tool_parents.lock().await.remove(&parent);
                        let parent_active = {
                            let pending = pending.lock().await;
                            pending.get(&parent).is_some_and(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                        };
                        if !parent_active {
                            if let Request::ToolJobStarted { job, .. } = &request
                                && let Some(entry) = host_tool_jobs.lock().await.remove(&job.id)
                            {
                                entry.cancellation.cancel();
                            }
                            return;
                        }

                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                Response::ToolJobStartV7 {
                    id,
                    parent,
                    name,
                    args,
                    stdin,
                    timeout_ms,
                    cwd,
                } => {
                    let (parent_state, native_mux, voice_alignment) = {
                        let pending = pending.lock().await;
                        let entry = pending.get(&parent);
                        (
                            host_tool_parent(&pending, &id, &parent),
                            entry
                                .filter(|entry| !entry.cancellation.is_cancelled())
                                .and_then(|entry| entry.native_mux.clone()),
                            entry.and_then(|entry| entry.voice_alignment.clone()),
                        )
                    };
                    let parent_session = parent_state
                        .as_ref()
                        .and_then(|(_, _, session)| session.clone());
                    let valid = protocol >= 7
                        && interfaces.host_tools
                        && validate_runtime_tool_args(&args).is_ok()
                        && validate_runtime_tool_job_start(
                            &name,
                            &[],
                            &stdin,
                            timeout_ms,
                            cwd.as_ref(),
                        )
                        .is_ok()
                        && parent_session.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let owner_session =
                        parent_session.expect("validated typed runtime-tool job parent session");
                    let voice_alignment_parent = voice_alignment.as_ref().and_then(|_| {
                        parent_state
                            .as_ref()
                            .map(|(cancellation, _, _)| cancellation.clone())
                    });
                    if !voice_alignment::authorize_tool_job(
                        voice_alignment.as_deref(),
                        &name,
                        &args,
                        &stdin,
                        timeout_ms,
                        cwd.as_ref(),
                    ) {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let native_mux =
                        native_mux.filter(|mux| mux.start(&name, &args, &stdin, cwd.as_ref()));
                    let input = input.clone();
                    let pending = pending.clone();
                    let broker = tool_broker.clone();
                    let stdin_custody = stdin_custody.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let host_tool_jobs = host_tool_jobs.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let request = match broker {
                            None => Request::ToolJobFailure {
                                id: id.clone(),
                                error: Error::new(
                                    ErrorCode::Unsupported,
                                    "Typed detached runtime-tool jobs are unavailable on this platform",
                                ),
                            },
                            Some(broker) => {
                                let job = RuntimeToolJob {
                                    id: format!("tool-job-{}", unique_id()),
                                };
                                // Alignment is proved only inside its original Execute.
                                // Ordinary detached jobs keep their existing lifetime.
                                let cancellation = voice_alignment_parent
                                    .as_ref()
                                    .map(CancellationToken::child_token)
                                    .unwrap_or_default();
                                let status = Arc::new(Mutex::new(RuntimeToolJobStatus::Running));
                                let inserted = {
                                    let mut jobs = host_tool_jobs.lock().await;
                                    if jobs.len() >= MAX_HOST_TOOL_JOBS {
                                        false
                                    } else {
                                        jobs.insert(
                                            job.id.clone(),
                                            HostToolJobEntry {
                                                owner_session: owner_session.clone(),
                                                cancellation: cancellation.clone(),
                                                status: status.clone(),
                                                native_mux,
                                                voice_alignment: voice_alignment.clone(),
                                            },
                                        )
                                        .is_none()
                                    }
                                };
                                if inserted && let Some(trace) = &voice_alignment {
                                    trace.bind_job(&job.id);
                                }
                                if !inserted {
                                    Request::ToolJobFailure {
                                        id: id.clone(),
                                        error: Error::new(
                                            ErrorCode::ResourceExhausted,
                                            "Driver Host has too many detached runtime-tool jobs",
                                        ),
                                    }
                                } else {
                                    // Job and parent/session are already Host-validated.
                                    // Observe the exact Vec before its original broker move.
                                    let stdin_custody =
                                        stdin_custody.as_ref().and_then(|custody| {
                                            custody.capture(
                                                &job,
                                                &id,
                                                &parent,
                                                &owner_session,
                                                &name,
                                                &stdin,
                                            )
                                        });
                                    let status_task = status.clone();
                                    let cancellation_task = cancellation.clone();
                                    tokio::spawn(async move {
                                        let result = broker
                                            .execute(
                                                &name,
                                                HostToolArgs::Typed(args),
                                                stdin,
                                                timeout_ms,
                                                cwd,
                                                true,
                                                cancellation_task,
                                                Arc::new(Mutex::new(0)),
                                                stdin_custody,
                                            )
                                            .await;
                                        let next = match result {
                                            Ok(output) => {
                                                RuntimeToolJobStatus::Succeeded { output }
                                            }
                                            Err(error) if error.code == ErrorCode::Cancelled => {
                                                RuntimeToolJobStatus::Cancelled
                                            }
                                            Err(error) => RuntimeToolJobStatus::Failed {
                                                error: redact_host_tool_error(
                                                    error,
                                                    "Typed Host-mediated detached runtime-tool job failed",
                                                ),
                                            },
                                        };
                                        *status_task.lock().await = next;
                                    });
                                    Request::ToolJobStarted {
                                        id: id.clone(),
                                        job,
                                    }
                                }
                            }
                        };

                        tool_calls.lock().await.remove(&id);
                        tool_parents.lock().await.remove(&parent);
                        let parent_active = {
                            let pending = pending.lock().await;
                            pending.get(&parent).is_some_and(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                        };
                        if !parent_active {
                            if let Request::ToolJobStarted { job, .. } = &request
                                && let Some(entry) = host_tool_jobs.lock().await.remove(&job.id)
                            {
                                entry.cancellation.cancel();
                            }
                            return;
                        }

                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                Response::ToolJobStatus { id, parent, job } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        host_tool_parent(&pending, &id, &parent)
                    };
                    let caller_session = parent_state
                        .as_ref()
                        .and_then(|(_, _, session)| session.clone());
                    let valid = protocol >= 6
                        && interfaces.host_tools
                        && job.validate().is_ok()
                        && caller_session.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let caller_session =
                        caller_session.expect("validated runtime-tool job caller session");
                    let alignment_owner = pending
                        .lock()
                        .await
                        .get(&parent)
                        .filter(|entry| !entry.cancellation.is_cancelled())
                        .and_then(|entry| entry.voice_alignment.clone());
                    let entry = host_tool_jobs.lock().await.get(&job.id).cloned();
                    let request = match entry {
                        Some(entry)
                            if entry.owner_session == caller_session
                                && voice_alignment::same_operation(
                                    entry.voice_alignment.as_ref(),
                                    alignment_owner.as_ref(),
                                ) =>
                        {
                            let status = entry.status.lock().await.clone();
                            let terminal = status.terminal();
                            if terminal && let Some(trace) = &entry.voice_alignment {
                                trace.collect(&job.id, &status);
                            }
                            if terminal && let Some(mux) = &entry.native_mux {
                                let owner = pending
                                    .lock()
                                    .await
                                    .get(&parent)
                                    .filter(|entry| !entry.cancellation.is_cancelled())
                                    .and_then(|entry| entry.native_mux.clone());
                                if owner.is_some_and(|owner| Arc::ptr_eq(&owner, mux)) {
                                    mux.collect(&status);
                                }
                            }
                            let request = Request::ToolJobState {
                                id: id.clone(),
                                job: job.clone(),
                                status,
                            };
                            #[cfg(any(target_os = "linux", target_os = "windows"))]
                            let request = match runtime_stderr::bounded_reply(request) {
                                Ok(request) => request,
                                Err(_) => {
                                    terminate.cancel();
                                    closed.cancel();
                                    break;
                                }
                            };
                            if terminal {
                                host_tool_jobs.lock().await.remove(&job.id);
                            }
                            request
                        }
                        Some(_) => Request::ToolJobFailure {
                            id: id.clone(),
                            error: Error::new(
                                ErrorCode::PolicyDenied,
                                "Detached runtime-tool job belongs to another driver session",
                            ),
                        },
                        None => Request::ToolJobFailure {
                            id: id.clone(),
                            error: Error::new(
                                ErrorCode::NotFound,
                                "Detached runtime-tool job is unknown or already collected",
                            ),
                        },
                    };
                    tool_calls.lock().await.remove(&id);
                    tool_parents.lock().await.remove(&parent);
                    let mut input = input.lock().await;
                    if write_frame(&mut *input, &request).await.is_err() {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                }
                Response::ToolJobCancel { id, parent, job } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        host_tool_parent(&pending, &id, &parent)
                    };
                    let caller_session = parent_state
                        .as_ref()
                        .and_then(|(_, _, session)| session.clone());
                    let valid = protocol >= 6
                        && interfaces.host_tools
                        && job.validate().is_ok()
                        && caller_session.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let caller_session =
                        caller_session.expect("validated runtime-tool job caller session");
                    let alignment_owner = pending
                        .lock()
                        .await
                        .get(&parent)
                        .filter(|entry| !entry.cancellation.is_cancelled())
                        .and_then(|entry| entry.voice_alignment.clone());
                    let entry = host_tool_jobs.lock().await.get(&job.id).cloned();
                    let request = match entry {
                        Some(entry)
                            if entry.owner_session == caller_session
                                && voice_alignment::same_operation(
                                    entry.voice_alignment.as_ref(),
                                    alignment_owner.as_ref(),
                                ) =>
                        {
                            if let Some(trace) = &entry.voice_alignment {
                                trace.reject();
                            }
                            let mut status = entry.status.lock().await;
                            if matches!(*status, RuntimeToolJobStatus::Running) {
                                *status = RuntimeToolJobStatus::Cancelling;
                                entry.cancellation.cancel();
                            }
                            let observed = status.clone();
                            let terminal = observed.terminal();
                            drop(status);
                            let request = Request::ToolJobState {
                                id: id.clone(),
                                job: job.clone(),
                                status: observed,
                            };
                            #[cfg(any(target_os = "linux", target_os = "windows"))]
                            let request = match runtime_stderr::bounded_reply(request) {
                                Ok(request) => request,
                                Err(_) => {
                                    terminate.cancel();
                                    closed.cancel();
                                    break;
                                }
                            };
                            if terminal {
                                host_tool_jobs.lock().await.remove(&job.id);
                            }
                            request
                        }
                        Some(_) => Request::ToolJobFailure {
                            id: id.clone(),
                            error: Error::new(
                                ErrorCode::PolicyDenied,
                                "Detached runtime-tool job belongs to another driver session",
                            ),
                        },
                        None => Request::ToolJobFailure {
                            id: id.clone(),
                            error: Error::new(
                                ErrorCode::NotFound,
                                "Detached runtime-tool job is unknown or already collected",
                            ),
                        },
                    };
                    tool_calls.lock().await.remove(&id);
                    tool_parents.lock().await.remove(&parent);
                    let mut input = input.lock().await;
                    if write_frame(&mut *input, &request).await.is_err() {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                }
                Response::ToolSessionStartV8 {
                    id,
                    parent,
                    name,
                    args,
                    lifetime_ms,
                    cwd,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                    };
                    let valid = protocol >= 8
                        && interfaces.host_tools
                        && voice_alignment::is_ordinary_tool(&name)
                        && validate_runtime_tool_args(&args).is_ok()
                        && cwd.as_ref().is_none_or(|cwd| cwd.validate().is_ok())
                        && (1..=tool_sessions::MAX_IDLE_MS).contains(&lifetime_ms)
                        && parent_state.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let user = parent_state.and_then(|(_, _, session)| session);
                    let input = input.clone();
                    let pending = pending.clone();
                    let broker = tool_broker.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let host_tool_sessions = host_tool_sessions.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let request = match broker {
                            None => Request::ToolSessionFailure {
                                id: id.clone(),
                                error: Error::new(
                                    ErrorCode::Unsupported,
                                    "Persistent runtime-tool sessions are unavailable on this platform",
                                ),
                            },
                            Some(broker) => {
                                if let Err(error) = host_tool_sessions.admit(&parent) {
                                    Request::ToolSessionFailure {
                                        id: id.clone(),
                                        error,
                                    }
                                } else {
                                    match broker.start_session(&name, args, cwd).await {
                                        Err(error) => Request::ToolSessionFailure {
                                            id: id.clone(),
                                            error: Error::new(
                                                error.code,
                                                "Host-mediated runtime-tool session failed to start",
                                            ),
                                        },
                                        Ok(mut process) => {
                                            let stdin = process.take_stdin();
                                            let stdout = process.take_stdout();
                                            match (stdin, stdout) {
                                                (Ok(stdin), Ok(stdout)) => {
                                                    let session = RuntimeToolSession {
                                                        id: format!("tool-session-{}", unique_id()),
                                                    };
                                                    let inserted = host_tool_sessions
                                                        .insert(
                                                            &parent,
                                                            session.id.clone(),
                                                            tool_sessions::Channel {
                                                                process,
                                                                stdin,
                                                                stdout,
                                                            },
                                                            user,
                                                            Duration::from_millis(lifetime_ms),
                                                        )
                                                        .await;
                                                    match inserted {
                                                        Ok(()) => Request::ToolSessionStarted {
                                                            id: id.clone(),
                                                            session,
                                                        },
                                                        Err(error) => Request::ToolSessionFailure {
                                                            id: id.clone(),
                                                            error,
                                                        },
                                                    }
                                                }
                                                _ => {
                                                    let _ = process.kill().await;
                                                    Request::ToolSessionFailure {
                                                        id: id.clone(),
                                                        error: Error::unavailable(
                                                            "Persistent runtime-tool session pipes are unavailable",
                                                        ),
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        };

                        tool_calls.lock().await.remove(&id);
                        tool_parents.lock().await.remove(&parent);
                        let parent_active = {
                            let pending = pending.lock().await;
                            pending.get(&parent).is_some_and(|entry| {
                                entry.allows_host_tools && !entry.cancellation.is_cancelled()
                            })
                        };
                        if !parent_active {
                            if let Request::ToolSessionStarted { session, .. } = &request {
                                host_tool_sessions.close(&session.id).await;
                            }
                            return;
                        }

                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                Response::ToolSessionRequest {
                    id,
                    parent,
                    session,
                    payload,
                    timeout_ms,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                            .zip(pending.get(&parent).map(|entry| entry.caller.clone()))
                    };
                    let valid = protocol >= 8
                        && interfaces.host_tools
                        && session.validate().is_ok()
                        && payload.len() <= MAX_HOST_TOOL_SESSION_FRAME_BYTES
                        && (1..=MAX_TOOL_SESSION_REQUEST_TIMEOUT_MS).contains(&timeout_ms)
                        && parent_state.is_some();
                    let registered = if valid {
                        let mut calls = tool_calls.lock().await;
                        let mut parents = tool_parents.lock().await;
                        register_host_tool_call(&mut calls, &mut parents, &id, &parent)
                    } else {
                        false
                    };
                    if !registered {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }

                    let ((parent_cancellation, _, user), caller) =
                        parent_state.expect("validated runtime-tool session parent");
                    let input = input.clone();
                    let tool_calls = tool_calls.clone();
                    let tool_parents = tool_parents.clone();
                    let host_tool_sessions = host_tool_sessions.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    tokio::spawn(async move {
                        let reply = async |answer: Result<Vec<u8>>| {
                            let request = match answer {
                                Ok(payload) => Request::ToolSessionFrame {
                                    id: id.clone(),
                                    session: session.clone(),
                                    payload,
                                },
                                Err(error) => Request::ToolSessionFailure {
                                    id: id.clone(),
                                    error,
                                },
                            };
                            tool_calls.lock().await.remove(&id);
                            tool_parents.lock().await.remove(&parent);
                            let mut input = input.lock().await;
                            if write_frame(&mut *input, &request).await.is_err() {
                                terminate_call.cancel();
                                closed_call.cancel();
                            }
                        };
                        host_tool_sessions
                            .exchange(
                                &session.id,
                                tool_sessions::Parent {
                                    request: &parent,
                                    user: user.as_deref(),
                                    caller: &caller,
                                },
                                payload,
                                Duration::from_millis(timeout_ms),
                                &parent_cancellation,
                                reply,
                            )
                            .await;
                    });
                }
                Response::ToolSessionClose {
                    id,
                    parent,
                    session,
                } => {
                    let parent_state = {
                        let pending = pending.lock().await;
                        ordinary_host_tool_parent(&pending, &id, &parent)
                            .zip(pending.get(&parent).map(|entry| entry.caller.clone()))
                    };
                    let valid = protocol >= 8
                        && interfaces.host_tools
                        && session.validate().is_ok()
                        && parent_state.is_some();
                    // Closing is also how a driver cleans up after a request that is still under way,
                    // so it neither waits for that request nor holds up the other sessions.
                    if !valid {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    let input = input.clone();
                    let host_tool_sessions = host_tool_sessions.clone();
                    let terminate_call = terminate.clone();
                    let closed_call = closed.clone();
                    let stopped = parent_state.is_some_and(|(_, caller)| caller.is_cancelled());
                    tokio::spawn(async move {
                        let found = if stopped {
                            host_tool_sessions.leave(&session.id)
                        } else {
                            host_tool_sessions.close(&session.id).await
                        };
                        let request = if found {
                            Request::ToolSessionClosed { id, session }
                        } else {
                            Request::ToolSessionFailure {
                                id,
                                error: Error::new(
                                    ErrorCode::NotFound,
                                    "Persistent runtime-tool session is unknown or already closed",
                                ),
                            }
                        };
                        let mut input = input.lock().await;
                        if write_frame(&mut *input, &request).await.is_err() {
                            terminate_call.cancel();
                            closed_call.cancel();
                        }
                    });
                }
                other => {
                    let Some(id) = response_id(&other).map(str::to_owned) else {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    };
                    let pending_response = pending.lock().await.remove(&id);
                    let Some(pending_response) = pending_response else {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    };
                    if protocol >= 9
                        && pending_response.expects_shutdown
                        && matches!(&other, Response::Shutdown { id: response_id } if response_id == &id)
                        && owner_operations.confirm_shutdown_acknowledgement().is_err()
                    {
                        terminate.cancel();
                        closed.cancel();
                        break;
                    }
                    pending_response.cancellation.cancel();
                    let _ = pending_response.sender.send(other);
                }
            }
        }
        if protocol >= 9
            && owner_operations
                .finish_shutdown_stream(clean_shutdown_eof)
                .is_err()
        {
            clean_shutdown_eof = false;
        }
        if !clean_shutdown_eof {
            terminate.cancel();
        }
        closed.cancel();
        let pending_responses = {
            let mut pending = pending.lock().await;
            std::mem::take(&mut *pending)
        };
        for (_, pending_response) in pending_responses {
            pending_response.cancellation.cancel();
        }
        let jobs = {
            let mut jobs = host_tool_jobs.lock().await;
            std::mem::take(&mut *jobs)
        };
        for (_, job) in jobs {
            job.cancellation.cancel();
        }
        host_tool_sessions.close_all().await;
        let _ = signals.send(ProviderSignal::Disconnected);
    });
}

async fn request<T: Serialize>(io: &mut Io, request: &T, timeout: Duration) -> Result<Response> {
    tokio::time::timeout(timeout, async {
        write_frame(&mut io.input, request).await?;
        read_frame::<_, Response>(&mut io.output).await
    })
    .await
    .map_err(|_| Error::new(ErrorCode::Timeout, "Driver protocol request timed out"))?
}

#[cfg(unix)]
fn sandbox_spec(
    manifest: &Manifest,
    staged: &Path,
    helper: &Path,
    roots: &[FilesystemGrant],
    loopback_directory: Option<&Path>,
    sealed_tools: &[SealedTool],
) -> Result<semwright_platform_api::launch::SandboxSpec> {
    use semwright_platform_api::launch::{
        Mount, MountClass, ResourceLimits, SandboxKind, SandboxSpec,
    };
    let lookup = |name: &str| -> Result<&FilesystemGrant> {
        roots
            .iter()
            .find(|g| g.name == name)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Driver grant disappeared"))
    };
    let mut mounts = manifest
        .mounts
        .iter()
        .map(|m| {
            Ok(Mount {
                source: lookup(&m.root)?.path.clone(),
                class: MountClass::Workspace,
                logical_name: m.root.clone(),
                read_only: m.read_only,
                execute: m.execute,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    mounts.extend(
        manifest
            .system_config
            .iter()
            .map(|m| {
                let relative = m.destination.strip_prefix("/etc").map_err(|_| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Driver system config destination must remain under /etc",
                    )
                })?;
                let logical_name = relative
                    .to_str()
                    .ok_or_else(|| {
                        Error::invalid("Driver system config destination must be UTF-8")
                    })?
                    .trim_start_matches('/')
                    .to_owned();
                Ok(Mount {
                    source: lookup(&m.root)?.path.clone(),
                    class: MountClass::SystemConfig,
                    logical_name,
                    read_only: true,
                    execute: false,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    );
    mounts.extend(
        manifest
            .secrets
            .iter()
            .map(|secret| {
                Ok(Mount {
                    source: lookup(&secret.root)?.path.clone(),
                    class: MountClass::Secret,
                    logical_name: secret.name.clone(),
                    read_only: true,
                    execute: false,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    );
    let mut environment = Vec::new();
    if let Some(directory) = loopback_directory {
        mounts.push(Mount {
            source: directory.to_path_buf(),
            class: MountClass::Workspace,
            logical_name: loopback::MOUNT_NAME.into(),
            read_only: false,
            execute: false,
        });
        environment.push((
            "SEMWRIGHT_DRIVER_LOOPBACK_SOCKET".into(),
            loopback::SANDBOX_SOCKET.into(),
        ));
    }
    if manifest.interfaces.host_tools {
        environment.push(("SEMWRIGHT_DRIVER_HOST_TOOLS".into(), "1".into()));
    }
    Ok(SandboxSpec {
        kind: SandboxKind::Driver,
        staged_executable: staged.into(),
        helper: helper.into(),
        mounts,
        args: vec![],
        environment,
        sealed_tools: sealed_tools.iter().map(SealedTool::sandbox_mount).collect(),
        network: manifest.network,
        nvidia_gpu: false,
        windows_lpac: Vec::new(),
        limits: Some(ResourceLimits {
            open_files: manifest.resources.open_files,
            processes: manifest.resources.processes,
            cpu_seconds: manifest.resources.cpu_seconds,
            address_space_bytes: manifest.resources.address_space_bytes,
            file_size_bytes: manifest.resources.file_size_bytes,
            writable_memory_bytes: None,
        }),
    })
}

#[cfg(all(test, unix))]
fn sandbox_command(
    manifest: &Manifest,
    staged: &Path,
    helper: &Path,
    roots: &[FilesystemGrant],
    loopback_directory: Option<&Path>,
    sealed_tools: &[SealedTool],
) -> Result<Command> {
    semwright_platform_services::sandbox_command(&sandbox_spec(
        manifest,
        staged,
        helper,
        roots,
        loopback_directory,
        sealed_tools,
    )?)
}

#[cfg(target_os = "windows")]
fn sandbox_spec_windows(
    manifest: &Manifest,
    staged: &Path,
    helper: &Path,
    roots: &[FilesystemGrant],
    loopback_pipe: Option<&Path>,
) -> Result<semwright_platform_api::launch::SandboxSpec> {
    use semwright_platform_api::launch::{
        Mount, MountClass, ResourceLimits, SandboxKind, SandboxSpec,
    };

    let lookup = |name: &str| -> Result<&FilesystemGrant> {
        roots
            .iter()
            .find(|grant| grant.name == name)
            .ok_or_else(|| Error::new(ErrorCode::PolicyDenied, "Driver grant disappeared"))
    };
    let mut mounts = manifest
        .mounts
        .iter()
        .map(|mount| {
            let grant = lookup(&mount.root)?;
            Ok(Mount {
                source: grant.path.clone(),
                class: MountClass::Workspace,
                logical_name: mount.root.clone(),
                read_only: mount.read_only,
                execute: mount.execute,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    mounts.extend(
        manifest
            .system_config
            .iter()
            .map(|mount| {
                let relative = mount.destination.strip_prefix("/etc").map_err(|_| {
                    Error::new(
                        ErrorCode::PolicyDenied,
                        "Driver system config destination must remain under /etc",
                    )
                })?;
                let logical_name = relative
                    .to_str()
                    .ok_or_else(|| {
                        Error::invalid("Driver system config destination must be UTF-8")
                    })?
                    .trim_start_matches('/')
                    .to_owned();
                let grant = lookup(&mount.root)?;
                Ok(Mount {
                    source: grant.path.clone(),
                    class: MountClass::SystemConfig,
                    logical_name,
                    read_only: true,
                    execute: false,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    );
    mounts.extend(
        manifest
            .secrets
            .iter()
            .map(|secret| {
                let grant = lookup(&secret.root)?;
                Ok(Mount {
                    source: grant.path.clone(),
                    class: MountClass::Secret,
                    logical_name: secret.name.clone(),
                    read_only: true,
                    execute: false,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    );
    let mut environment = loopback_pipe
        .map(|path| {
            path.to_str()
                .ok_or_else(|| Error::invalid("Windows loopback pipe path must be Unicode"))
                .map(|value| vec![(loopback::SANDBOX_PIPE_ENV.into(), value.to_owned())])
        })
        .transpose()?
        .unwrap_or_default();
    if manifest.interfaces.host_tools {
        environment.push(("SEMWRIGHT_DRIVER_HOST_TOOLS".into(), "1".into()));
    }
    Ok(SandboxSpec {
        kind: SandboxKind::Driver,
        staged_executable: staged.into(),
        helper: helper.into(),
        mounts,
        args: vec![],
        environment,
        sealed_tools: Vec::new(),
        network: manifest.network,
        nvidia_gpu: false,
        windows_lpac: Vec::new(),
        limits: Some(ResourceLimits {
            open_files: manifest.resources.open_files,
            processes: manifest.resources.processes,
            cpu_seconds: manifest.resources.cpu_seconds,
            address_space_bytes: manifest.resources.address_space_bytes,
            file_size_bytes: manifest.resources.file_size_bytes,
            writable_memory_bytes: None,
        }),
    })
}

pub struct DriverProvider {
    profile_observation: Option<Arc<HostProfileObservation>>,
    workspace_mounts: Result<Vec<Arc<dyn semwright_platform_api::launch::WorkspaceMountBinding>>>,
    identity: ProviderIdentity,
    manifest: Manifest,
    capabilities: StdRwLock<Vec<ProvidedCapability>>,
    descriptor_digests: StdRwLock<BTreeMap<String, String>>,
    io: ProtocolIo,
    signals: Option<broadcast::Sender<ProviderSignal>>,
    interfaces: ProviderInterfaces,
    closed: CancellationToken,
    terminate: CancellationToken,
    process_id: u32,
    cpu_accounting: Option<Arc<dyn SandboxCpuAccounting>>,
    operation_cpu_gate: Mutex<()>,
    _owner_operations: Arc<operation_permits::OwnerOperations>,
    _staged: Arc<StagedFile>,
    #[cfg(any(unix, windows))]
    _loopback: Option<Arc<loopback::LoopbackProxy>>,
    #[cfg(any(unix, target_os = "windows"))]
    _tools: Arc<Vec<SealedTool>>,
}

impl DriverProvider {
    pub async fn connect(
        manifest: Manifest,
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
    ) -> Result<Arc<Self>> {
        Self::connect_with_gpu(manifest, state, helper, roots, allow_network, false).await
    }

    /// Explicit owner gate. Legacy callers preserve the device-free sandbox contract.
    pub async fn connect_with_gpu(
        manifest: Manifest,
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
        allow_nvidia_gpu: bool,
    ) -> Result<Arc<Self>> {
        Self::connect_with_gpu_and_stdin_custody(
            manifest,
            state,
            helper,
            roots,
            allow_network,
            allow_nvidia_gpu,
            None,
        )
        .await
    }

    /// Explicit trusted-owner observation sink for an existing V7 Host tool.
    /// The default constructors disable it. This adds no execution permission,
    /// wire fields, public logs, or file destination. Pipe-write terminals are
    /// currently observed only in the Linux broker; other paths remain NotObserved.
    pub async fn connect_with_gpu_and_stdin_custody(
        manifest: Manifest,
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
        allow_nvidia_gpu: bool,
        stdin_custody: Option<HostStdinCustody>,
    ) -> Result<Arc<Self>> {
        Self::connect_with_gpu_and_observations(
            manifest,
            state,
            helper,
            roots,
            allow_network,
            allow_nvidia_gpu,
            (None, stdin_custody, None),
        )
        .await
    }

    /// Trusted owner bootstrap retaining the same bounded original manifest input.
    /// The pair is validated before any launch; it grants no execution readiness.
    pub async fn connect_with_gpu_and_retained_manifest(
        retained_manifest: (Manifest, Arc<[u8]>),
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
        allow_nvidia_gpu: bool,
        stdin_custody: Option<HostStdinCustody>,
    ) -> Result<Arc<Self>> {
        let (manifest, original) = retained_manifest;
        let retained = profile_observation::validate_retained_manifest(&manifest, original)?;
        Self::connect_with_gpu_and_observations(
            manifest,
            state,
            helper,
            roots,
            allow_network,
            allow_nvidia_gpu,
            (Some(retained), stdin_custody, None),
        )
        .await
    }

    /// Explicit private stderr selection for the existing retained-manifest
    /// launch. It adds no authority and does not alter the default constructor.
    pub async fn connect_with_gpu_and_retained_manifest_observed(
        retained_manifest: (Manifest, Arc<[u8]>),
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
        allow_nvidia_gpu: bool,
        observations: (Option<HostStdinCustody>, DriverStartupStderrCustody),
    ) -> Result<Arc<Self>> {
        let (manifest, original) = retained_manifest;
        let retained = profile_observation::validate_retained_manifest(&manifest, original)?;
        Self::connect_with_gpu_and_observations(
            manifest,
            state,
            helper,
            roots,
            allow_network,
            allow_nvidia_gpu,
            (Some(retained), observations.0, Some(observations.1)),
        )
        .await
    }

    async fn connect_with_gpu_and_observations(
        manifest: Manifest,
        state: &Path,
        helper: &Path,
        roots: &[FilesystemGrant],
        allow_network: bool,
        allow_nvidia_gpu: bool,
        observations: (
            Option<profile_observation::ValidatedManifestInput>,
            Option<HostStdinCustody>,
            Option<DriverStartupStderrCustody>,
        ),
    ) -> Result<Arc<Self>> {
        let (retained_manifest, stdin_custody, startup_stderr) = observations;
        validate_owner_permissions(&manifest, roots, allow_network)?;
        validate_nvidia_gpu_permission(&manifest, allow_nvidia_gpu)?;
        if let Some(custody) = stdin_custody.as_ref() {
            custody.validate_manifest(&manifest)?;
        }
        if let Some(custody) = startup_stderr.as_ref() {
            custody.validate_manifest(&manifest)?;
        }
        #[cfg(target_os = "windows")]
        {
            semwright_protocol::private_directory(state)?;
            let identity = manifest.identity()?;
            let bytes = verify_owned_executable(&manifest.executable, &manifest.sha256)?;
            let staged_path = state.join(format!("driver-{}.exe", unique_id()));
            let staged = Arc::new(StagedFile(staged_path.clone()));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staged_path)?;
            semwright_platform_services::protect_owner_only_file(&staged_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);

            // Bind trust checks to the exact staged file that will execute.
            let _ = verify_owned_executable(&staged_path, &manifest.sha256)?;
            if !manifest.tools.is_empty()
                && (manifest.protocol < 4 || !manifest.interfaces.host_tools)
            {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Windows sealed tools require protocol v4 Host-mediated execution",
                ));
            }
            let sealed_tools = manifest
                .tools
                .iter()
                .map(|tool| {
                    let grant = roots
                        .iter()
                        .find(|grant| grant.name == tool.root)
                        .ok_or_else(|| {
                            Error::new(ErrorCode::PolicyDenied, "Driver tool grant disappeared")
                        })?;
                    seal_verified_tool(&grant.path, &tool.sha256, &tool.name, state)
                })
                .collect::<Result<Vec<_>>>()?;
            let prepared_profile = retained_manifest
                .map(|input| {
                    profile_observation::prepare_profile_observation(
                        input,
                        &manifest,
                        &identity,
                        &bytes,
                        &sealed_tools,
                        None,
                    )
                })
                .transpose()?;
            let loopback = match manifest.loopback_port {
                Some(port) => Some(loopback::start(state, port).await?),
                None => None,
            };
            let spec = sandbox_spec_windows(
                &manifest,
                &staged_path,
                helper,
                roots,
                loopback.as_deref().map(loopback::LoopbackProxy::pipe_path),
            )?;
            let tool_broker: Option<Arc<dyn HostToolExecutor>> = if manifest.interfaces.host_tools {
                Some(Arc::new(HostToolBroker::new(
                    &spec,
                    &sealed_tools,
                    &manifest.tools,
                    &manifest.system_config,
                    manifest.resources.operation_cpu_seconds,
                )?))
            } else {
                None
            };
            let mut child = match startup_stderr.as_ref() {
                Some(custody) => semwright_platform_services::sandbox_spawn_with_stderr_observer(
                    &spec,
                    Some(custody.observer()?),
                )?,
                None => semwright_platform_services::sandbox_spawn(&spec)?,
            };
            let process_id = child
                .id()
                .ok_or_else(|| Error::new(ErrorCode::Internal, "Driver child has no PID"))?;
            if let Some(proxy) = &loopback {
                // A driver that cannot read its configuration stops without connecting. Its exit
                // code says more than a timeout.
                let connected = tokio::select! {
                    biased;
                    connected = proxy.activate(process_id) => connected,
                    exited = child.wait_exit_code() => Err(match exited {
                        Ok(Some(code)) => Error::unavailable(format!(
                            "Driver exited before it connected to the Host (exit={:#010x})",
                            code as u32
                        )),
                        _ => Error::unavailable("Driver exited before it connected to the Host"),
                    }),
                };
                if let Err(error) = connected {
                    let _ = child.kill().await;
                    return Err(error);
                }
            }
            let cpu_accounting = child.cpu_accounting();
            #[cfg(target_os = "windows")]
            if manifest.resources.operation_cpu_seconds != 0 && cpu_accounting.is_none() {
                let _ = child.kill().await;
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Windows Driver Host requires Job CPU accounting for per-operation budgets",
                ));
            }
            let input = child.take_stdin()?;
            let output = child.take_stdout()?;
            let mut io = Io { input, output };
            let timeout = Duration::from_millis(manifest.request_timeout_ms.min(30_000));

            let hello = match request(
                &mut io,
                &Request::Hello {
                    protocol: manifest.protocol,
                    provider: identity.clone(),
                    executable_sha256: manifest.sha256.to_ascii_lowercase(),
                },
                timeout,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    let exit_code =
                        match tokio::time::timeout(Duration::from_secs(2), child.wait_exit_code())
                            .await
                        {
                            Ok(Ok(code)) => code,
                            _ => {
                                let _ = child.kill().await;
                                None
                            }
                        };
                    let (error_code, message) = match exit_code {
                        Some(code) if code as u32 == 0xC000_0017 => (
                            ErrorCode::ResourceExhausted,
                            format!(
                                "Driver exhausted Windows process memory before protocol Hello completed (exit=0xc0000017, address_space_bytes={}); x64 emulation on ARM64 may require a larger declared budget",
                                manifest.resources.address_space_bytes
                            ),
                        ),
                        Some(code) => (
                            error.code,
                            format!(
                                "Driver exited before protocol Hello completed (exit={:#010x})",
                                code as u32
                            ),
                        ),
                        None => (
                            error.code,
                            "Driver transport failed before protocol Hello completed".to_owned(),
                        ),
                    };
                    return Err(Error::new(error_code, message));
                }
            };
            match hello {
                Response::Ready {
                    protocol,
                    id,
                    version,
                } if protocol == manifest.protocol
                    && id == manifest.id
                    && version == manifest.version => {}
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver handshake did not attest the expected identity/version",
                    ));
                }
            }

            if manifest.protocol >= 2 {
                let interfaces_id = unique_id();
                match request(
                    &mut io,
                    &Request::Interfaces {
                        id: interfaces_id.clone(),
                    },
                    timeout,
                )
                .await?
                {
                    Response::Interfaces { id, interfaces }
                        if id == interfaces_id && interfaces == manifest.interfaces => {}
                    _ => {
                        let _ = child.kill().await;
                        return Err(Error::new(
                            ErrorCode::ProtocolMismatch,
                            "Driver interface negotiation did not match the owner manifest",
                        ));
                    }
                }
            }

            let id = unique_id();
            let response =
                request(&mut io, &Request::Capabilities { id: id.clone() }, timeout).await?;
            let capabilities = match response {
                Response::Capabilities {
                    id: response_id,
                    capabilities,
                    digest,
                } if response_id == id && digest == capabilities_digest(&capabilities)? => {
                    capabilities
                }
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver capability attestation mismatch",
                    ));
                }
            };
            if capabilities.is_empty() || capabilities.len() > 2048 {
                let _ = child.kill().await;
                return Err(Error::invalid(
                    "Driver returned an invalid capability count",
                ));
            }
            let mut provided = Vec::with_capacity(capabilities.len());
            let mut digests = BTreeMap::new();
            for capability in capabilities {
                capability.validate_for(&identity)?;
                let digest = descriptor_digest(&capability.descriptor)?;
                if digests
                    .insert(capability.descriptor.name.clone(), digest)
                    .is_some()
                {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Driver returned duplicate capability names",
                    ));
                }
                provided.push(ProvidedCapability {
                    descriptor: capability.descriptor,
                    aliases: capability.aliases,
                    tags: capability.tags,
                    object_types: capability.object_types,
                });
            }

            let health_id = unique_id();
            match request(
                &mut io,
                &Request::Health {
                    id: health_id.clone(),
                },
                timeout,
            )
            .await?
            {
                Response::Healthy { id, .. } if id == health_id => {}
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver health handshake failed",
                    ));
                }
            }

            let workspace_mounts = owner_workspace_mounts::owner_workspace_mount_bindings(
                &manifest,
                &spec,
                None,
                child.workspace_mount_bindings(),
            );
            let closed = CancellationToken::new();
            let terminate = CancellationToken::new();
            let interfaces = if manifest.protocol >= 2 {
                provider_interfaces(manifest.interfaces)
            } else {
                ProviderInterfaces {
                    health: manifest.interfaces.health,
                    ..Default::default()
                }
            };
            let owner_operations = Arc::new(operation_permits::OwnerOperations::default());
            let (protocol_io, signals) = if manifest.protocol >= 2 {
                let (signals, _) = broadcast::channel(128);
                let Io { input, output } = io;
                let io = V2Io::new(input);
                spawn_v2_reader(
                    output,
                    io.clone(),
                    signals.clone(),
                    V2ReaderProtocol {
                        interfaces: manifest.interfaces,
                        version: manifest.protocol,
                    },
                    tool_broker,
                    stdin_custody
                        .as_ref()
                        .map(|custody| custody.bind(identity.clone(), process_id)),
                    owner_operations.clone(),
                    closed.clone(),
                    terminate.clone(),
                );
                (ProtocolIo::V2(io), Some(signals))
            } else {
                (ProtocolIo::V1(Mutex::new(io)), None)
            };
            let monitor_closed = closed.clone();
            let monitor_terminate = terminate.clone();
            let monitor_staged = staged.clone();
            let monitor_loopback = loopback.clone();
            let monitor_owner_operations = owner_operations.clone();
            let strict_owner_lifecycle = manifest.protocol >= 9;
            tokio::spawn(async move {
                if strict_owner_lifecycle {
                    observe_owned_process_exit(
                        &mut child,
                        &monitor_terminate,
                        &monitor_owner_operations,
                    )
                    .await;
                } else {
                    tokio::select! {
                        _ = monitor_terminate.cancelled() => {
                            let _ = child.kill().await;
                        }
                        _ = child.wait() => {}
                    }
                }
                if let Some(proxy) = monitor_loopback {
                    proxy.shutdown();
                }
                monitor_closed.cancel();
                drop(monitor_staged);
            });

            let sealed_tools = Arc::new(sealed_tools);
            let profile_observation = prepared_profile
                .map(|profile| profile.retain(staged.clone(), sealed_tools.clone()));
            Ok(Arc::new(Self {
                profile_observation,
                workspace_mounts,
                identity,
                manifest,
                capabilities: StdRwLock::new(provided),
                descriptor_digests: StdRwLock::new(digests),
                io: protocol_io,
                signals,
                interfaces,
                closed,
                terminate,
                process_id,
                cpu_accounting,
                operation_cpu_gate: Mutex::new(()),
                _owner_operations: owner_operations,
                _staged: staged,
                _loopback: loopback,
                _tools: sealed_tools,
            }))
        }
        #[cfg(unix)]
        {
            semwright_protocol::private_directory(state)?;
            let identity = manifest.identity()?;
            let bytes = verify_owned_executable(&manifest.executable, &manifest.sha256)?;
            let staged_path = state.join(format!("driver-{}", unique_id()));
            let staged = Arc::new(StagedFile(staged_path.clone()));
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staged_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            file.set_permissions(std::fs::Permissions::from_mode(0o500))?;
            drop(file);

            let sealed_tools = manifest
                .tools
                .iter()
                .map(|tool| {
                    let grant = roots
                        .iter()
                        .find(|grant| grant.name == tool.root)
                        .ok_or_else(|| {
                            Error::new(ErrorCode::PolicyDenied, "Driver tool grant disappeared")
                        })?;
                    seal_verified_tool(&grant.path, &tool.sha256, &tool.name)
                })
                .collect::<Result<Vec<_>>>()?;
            #[cfg(target_os = "linux")]
            let voice_profile_scripts = voice_profile_scripts::VoiceProfileMount::prepare(
                &manifest,
                roots,
                state,
                retained_manifest.is_some(),
            )
            .await?;
            #[cfg(target_os = "linux")]
            let voice_resources = voice_profile_scripts.identity();
            #[cfg(not(target_os = "linux"))]
            let voice_resources = None;
            let prepared_profile = retained_manifest
                .map(|input| {
                    profile_observation::prepare_profile_observation(
                        input,
                        &manifest,
                        &identity,
                        &bytes,
                        &sealed_tools,
                        voice_resources,
                    )
                })
                .transpose()?;
            #[cfg(target_os = "linux")]
            let broker_tools = if manifest.protocol >= 5 && manifest.interfaces.host_tools {
                manifest
                    .tools
                    .iter()
                    .zip(sealed_tools.iter())
                    .map(|(tool, sealed)| {
                        if tool.name != sealed.name {
                            return Err(Error::new(
                                ErrorCode::Internal,
                                "Linux sealed-tool staging order diverged from manifest",
                            ));
                        }
                        let grant = roots
                            .iter()
                            .find(|grant| grant.name == tool.root)
                            .ok_or_else(|| {
                                Error::new(
                                    ErrorCode::PolicyDenied,
                                    "Driver tool grant disappeared before Linux Host staging",
                                )
                            })?;
                        stage_linux_broker_tool(
                            &grant.path,
                            &tool.sha256,
                            &tool.name,
                            state,
                            sealed.duplicate_data_file_inheritable()?,
                        )
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                Vec::new()
            };
            let loopback = match manifest.loopback_port {
                Some(port) => Some(loopback::start(state, port).await?),
                None => None,
            };
            let driver_visible_tools: &[SealedTool] =
                if manifest.protocol >= 5 && manifest.interfaces.host_tools {
                    &[]
                } else {
                    &sealed_tools
                };
            let spec = sandbox_spec(
                &manifest,
                &staged_path,
                helper,
                roots,
                loopback.as_deref().map(loopback::LoopbackProxy::directory),
                driver_visible_tools,
            )?;
            #[cfg(target_os = "linux")]
            let tool_broker: Option<Arc<dyn HostToolExecutor>> =
                if manifest.protocol >= 5 && manifest.interfaces.host_tools {
                    Some(Arc::new(LinuxHostToolBroker::new(
                        &spec,
                        &broker_tools,
                        &manifest.tools,
                        &manifest.system_config,
                        manifest.resources.operation_cpu_seconds,
                        manifest.nvidia_gpu && allow_nvidia_gpu,
                        voice_profile_scripts,
                    )?))
                } else {
                    None
                };
            #[cfg(not(target_os = "linux"))]
            let tool_broker: Option<Arc<dyn HostToolExecutor>> = None;
            let mut child = match startup_stderr.as_ref() {
                Some(custody) => semwright_platform_services::sandbox_spawn_with_stderr_observer(
                    &spec,
                    Some(custody.observer()?),
                )?,
                None => semwright_platform_services::sandbox_spawn(&spec)?,
            };
            let process_id = child
                .id()
                .ok_or_else(|| Error::new(ErrorCode::Internal, "Driver child has no PID"))?;
            let cpu_accounting = child.cpu_accounting();
            #[cfg(target_os = "windows")]
            if manifest.resources.operation_cpu_seconds != 0 && cpu_accounting.is_none() {
                let _ = child.kill().await;
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Windows Driver Host requires Job CPU accounting for per-operation budgets",
                ));
            }
            let input = child.take_stdin()?;
            let output = child.take_stdout()?;
            let mut io = Io { input, output };
            let timeout = Duration::from_millis(manifest.request_timeout_ms.min(30_000));
            let hello = match request(
                &mut io,
                &Request::Hello {
                    protocol: manifest.protocol,
                    provider: identity.clone(),
                    executable_sha256: manifest.sha256.to_ascii_lowercase(),
                },
                timeout,
            )
            .await
            {
                Ok(response) => response,
                Err(error) => {
                    let exit_code =
                        match tokio::time::timeout(Duration::from_secs(2), child.wait_exit_code())
                            .await
                        {
                            Ok(Ok(code)) => code,
                            _ => {
                                let _ = child.kill().await;
                                None
                            }
                        };
                    let message = match exit_code {
                        Some(code) => format!(
                            "Driver exited before protocol Hello completed (exit={:#010x})",
                            code as u32
                        ),
                        None => {
                            "Driver transport failed before protocol Hello completed".to_owned()
                        }
                    };
                    return Err(Error::new(error.code, message));
                }
            };
            match hello {
                Response::Ready {
                    protocol,
                    id,
                    version,
                } if protocol == manifest.protocol
                    && id == manifest.id
                    && version == manifest.version => {}
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver handshake did not attest the expected identity/version",
                    ));
                }
            }

            if manifest.protocol >= 2 {
                let interfaces_id = unique_id();
                match request(
                    &mut io,
                    &Request::Interfaces {
                        id: interfaces_id.clone(),
                    },
                    timeout,
                )
                .await?
                {
                    Response::Interfaces { id, interfaces }
                        if id == interfaces_id && interfaces == manifest.interfaces => {}
                    _ => {
                        let _ = child.kill().await;
                        return Err(Error::new(
                            ErrorCode::ProtocolMismatch,
                            "Driver interface negotiation did not match the owner manifest",
                        ));
                    }
                }
            }

            let id = unique_id();
            let response =
                request(&mut io, &Request::Capabilities { id: id.clone() }, timeout).await?;
            let capabilities = match response {
                Response::Capabilities {
                    id: response_id,
                    capabilities,
                    digest,
                } if response_id == id && digest == capabilities_digest(&capabilities)? => {
                    capabilities
                }
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver capability attestation mismatch",
                    ));
                }
            };
            if capabilities.is_empty() || capabilities.len() > 2048 {
                let _ = child.kill().await;
                return Err(Error::invalid(
                    "Driver returned an invalid capability count",
                ));
            }
            let mut provided = Vec::with_capacity(capabilities.len());
            let mut digests = BTreeMap::new();
            for capability in capabilities {
                capability.validate_for(&identity)?;
                let digest = descriptor_digest(&capability.descriptor)?;
                if digests
                    .insert(capability.descriptor.name.clone(), digest)
                    .is_some()
                {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "Driver returned duplicate capability names",
                    ));
                }
                provided.push(ProvidedCapability {
                    descriptor: capability.descriptor,
                    aliases: capability.aliases,
                    tags: capability.tags,
                    object_types: capability.object_types,
                });
            }

            let health_id = unique_id();
            match request(
                &mut io,
                &Request::Health {
                    id: health_id.clone(),
                },
                timeout,
            )
            .await?
            {
                Response::Healthy { id, .. } if id == health_id => {}
                _ => {
                    let _ = child.kill().await;
                    return Err(Error::new(
                        ErrorCode::ProtocolMismatch,
                        "Driver health handshake failed",
                    ));
                }
            }

            let workspace_mounts = owner_workspace_mounts::owner_workspace_mount_bindings(
                &manifest,
                &spec,
                loopback
                    .as_deref()
                    .map(|proxy| (loopback::MOUNT_NAME, proxy.directory())),
                child.workspace_mount_bindings(),
            );
            let closed = CancellationToken::new();
            let terminate = CancellationToken::new();
            let interfaces = if manifest.protocol >= 2 {
                provider_interfaces(manifest.interfaces)
            } else {
                ProviderInterfaces {
                    health: manifest.interfaces.health,
                    ..Default::default()
                }
            };
            let owner_operations = Arc::new(operation_permits::OwnerOperations::default());
            let (protocol_io, signals) = if manifest.protocol >= 2 {
                let (signals, _) = broadcast::channel(128);
                let Io { input, output } = io;
                let io = V2Io::new(input);
                spawn_v2_reader(
                    output,
                    io.clone(),
                    signals.clone(),
                    V2ReaderProtocol {
                        interfaces: manifest.interfaces,
                        version: manifest.protocol,
                    },
                    tool_broker,
                    stdin_custody
                        .as_ref()
                        .map(|custody| custody.bind(identity.clone(), process_id)),
                    owner_operations.clone(),
                    closed.clone(),
                    terminate.clone(),
                );
                (ProtocolIo::V2(io), Some(signals))
            } else {
                (ProtocolIo::V1(Mutex::new(io)), None)
            };
            let monitor_closed = closed.clone();
            let monitor_terminate = terminate.clone();
            let monitor_staged = staged.clone();
            let monitor_loopback = loopback.clone();
            let monitor_owner_operations = owner_operations.clone();
            let strict_owner_lifecycle = manifest.protocol >= 9;
            tokio::spawn(async move {
                if strict_owner_lifecycle {
                    observe_owned_process_exit(
                        &mut child,
                        &monitor_terminate,
                        &monitor_owner_operations,
                    )
                    .await;
                } else {
                    tokio::select! {
                        _ = monitor_terminate.cancelled() => {
                            let _ = child.kill().await;
                        }
                        _ = child.wait() => {}
                    }
                }
                if let Some(proxy) = monitor_loopback {
                    proxy.shutdown();
                }
                monitor_closed.cancel();
                drop(monitor_staged);
            });

            let sealed_tools = Arc::new(sealed_tools);
            let profile_observation = prepared_profile
                .map(|profile| profile.retain(staged.clone(), sealed_tools.clone()));
            Ok(Arc::new(Self {
                profile_observation,
                workspace_mounts,
                identity,
                manifest,
                capabilities: StdRwLock::new(provided),
                descriptor_digests: StdRwLock::new(digests),
                io: protocol_io,
                signals,
                interfaces,
                closed,
                terminate,
                process_id,
                cpu_accounting,
                operation_cpu_gate: Mutex::new(()),
                _owner_operations: owner_operations,
                _staged: staged,
                _loopback: loopback,
                _tools: sealed_tools,
            }))
        }
    }

    /// Whether an application process stays open for this user session.
    pub fn has_open_application(&self, session: &str) -> bool {
        match &self.io {
            ProtocolIo::V1(_) => false,
            ProtocolIo::V2(io) => io.tool_sessions.has_user(session),
        }
    }

    /// A user session is over: stop the application processes that only it was using.
    pub fn end_user_session(&self, session: &str) {
        if let ProtocolIo::V2(io) = &self.io {
            io.tool_sessions.end_user(session);
        }
    }

    /// The person stopped all work, but this user session goes on: its application processes stay
    /// open, except one that is still working when its time to finish is over. Cancel its commands
    /// first.
    pub fn stop_user_session(&self, session: &str) {
        if let ProtocolIo::V2(io) = &self.io {
            io.tool_sessions.stop_user(session);
        }
    }

    /// The same for application processes whose user sessions are already over and that are still
    /// working before they end.
    pub fn stop_ending_applications(&self) {
        if let ProtocolIo::V2(io) = &self.io {
            io.tool_sessions.stop_ending();
        }
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The same immutable Host capture retained by this concrete provider instance.
    /// Ordinary constructors deliberately provide no source provenance.
    pub fn profile_observation(&self) -> Option<Arc<HostProfileObservation>> {
        self.profile_observation.clone()
    }

    /// Produced only by this instance's platform child after the real driver handshake.
    /// The error is retained when a platform cannot attest mounts; no path fallback is used.
    pub fn workspace_mount_bindings(
        &self,
    ) -> Result<Vec<Arc<dyn semwright_platform_api::launch::WorkspaceMountBinding>>> {
        self.workspace_mounts.clone()
    }

    async fn exchange(
        &self,
        request_value: Request,
        id: &str,
        timeout: Duration,
    ) -> Result<Response> {
        match &self.io {
            ProtocolIo::V1(io) => {
                let mut io = io.lock().await;
                request(&mut io, &request_value, timeout).await
            }
            ProtocolIo::V2(io) => io.request(&request_value, id, timeout).await,
        }
    }

    fn decode_capabilities(
        &self,
        response: Response,
        id: &str,
    ) -> Result<(Vec<ProvidedCapability>, BTreeMap<String, String>)> {
        let capabilities = match response {
            Response::Capabilities {
                id: response_id,
                capabilities,
                digest,
            } if response_id == id && digest == capabilities_digest(&capabilities)? => capabilities,
            Response::Failure {
                id: response_id,
                error,
            } if response_id == id => {
                return Err(Error::new(
                    error.code,
                    "Driver capability refresh failed; child details were redacted",
                ));
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Driver capability response did not match its request",
                ));
            }
        };
        if capabilities.is_empty() || capabilities.len() > 2048 {
            return Err(Error::invalid(
                "Driver returned an invalid capability count",
            ));
        }
        let mut provided = Vec::with_capacity(capabilities.len());
        let mut digests = BTreeMap::new();
        for capability in capabilities {
            capability.validate_for(&self.identity)?;
            let digest = descriptor_digest(&capability.descriptor)?;
            if digests
                .insert(capability.descriptor.name.clone(), digest)
                .is_some()
            {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    "Driver returned duplicate capability names",
                ));
            }
            provided.push(ProvidedCapability {
                descriptor: capability.descriptor,
                aliases: capability.aliases,
                tags: capability.tags,
                object_types: capability.object_types,
            });
        }
        Ok((provided, digests))
    }

    async fn refresh_capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        let id = unique_id();
        let response = self
            .exchange(
                Request::Capabilities { id: id.clone() },
                &id,
                Duration::from_millis(self.manifest.request_timeout_ms.min(10_000)),
            )
            .await?;
        let (provided, digests) = self.decode_capabilities(response, &id)?;
        *self
            .capabilities
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Driver capability cache poisoned"))? =
            provided.clone();
        *self
            .descriptor_digests
            .write()
            .map_err(|_| Error::new(ErrorCode::Internal, "Driver digest cache poisoned"))? =
            digests;
        Ok(provided)
    }

    /// Asserts only the Host-sealed executable set and its matching mux child.
    /// The digest does not attest transitive libraries or the complete runtime mount.
    pub async fn execute_observed_native_mux(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
        owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
    ) -> Result<(Value, Option<String>)> {
        let observation = (self.identity.id == "driver:mlt-video"
            && descriptor.name == native_mux::COMMAND)
            .then(|| descriptor_digest(descriptor))
            .transpose()?
            .map(|digest| Arc::new(native_mux::Observation::new(&digest, args)));
        let output = self
            .execute_owned(context, descriptor, args, owner_scope, observation.clone())
            .await?;
        let digest = observation
            .filter(|observation| observation.matches_result(&output))
            .and_then(|_| self.native_mux_tool_digest());
        Ok((output, digest))
    }

    fn native_mux_tool_digest(&self) -> Option<String> {
        #[cfg(any(unix, target_os = "windows"))]
        {
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            digest.update(b"semwright.host-mlt-sealed-tools/1\0");
            digest.update(hex::decode(&self.manifest.sha256).ok()?);
            for name in native_mux::TOOLS {
                let tool = self._tools.iter().find(|tool| tool.name == name)?;
                digest.update(name.as_bytes());
                digest.update(b"\0");
                digest.update(hex::decode(&tool.sha256).ok()?);
            }
            Some(hex::encode(digest.finalize()))
        }
        #[cfg(not(any(unix, target_os = "windows")))]
        None
    }

    async fn execute_owned(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
        owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
        native_mux: Option<Arc<native_mux::Observation>>,
    ) -> Result<Value> {
        if owner_scope.is_some()
            && (self.manifest.protocol < 9
                || !self.interfaces.native_refs
                || !operation_permits::valid_id(&context.request_id)
                || context.session.is_empty())
        {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This invocation cannot transport an owner operation scope",
            ));
        }
        if self.closed.is_cancelled() {
            return Err(Error::unavailable("Driver process is disconnected"));
        }
        let expected = self
            .descriptor_digests
            .read()
            .map_err(|_| Error::new(ErrorCode::Internal, "Driver digest cache poisoned"))?
            .get(&descriptor.name)
            .cloned()
            .ok_or_else(|| {
                Error::new(ErrorCode::NotFound, "Driver capability is not registered")
            })?;
        let actual = descriptor_digest(descriptor)?;
        if actual != expected {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Pinned driver capability descriptor changed",
            ));
        }
        // CPU accounting is process-boundary-wide (Job Object on Windows and
        // process-tree accounting on Linux), not request-tagged. Serialize only Drivers that
        // opt into a per-operation budget so concurrent requests cannot charge each other.
        let _operation_cpu_guard = if self.manifest.resources.operation_cpu_seconds != 0 {
            Some(tokio::select! {
                guard = self.operation_cpu_gate.lock() => guard,
                _ = context.cancellation.cancelled() => {
                    return Err(Error::new(
                        ErrorCode::Cancelled,
                        "Driver execution cancelled while waiting for its CPU-budget turn",
                    ));
                }
            })
        } else {
            None
        };
        let id = if context.request_id.is_empty() {
            unique_id()
        } else {
            context.request_id.clone()
        };
        let timeout =
            Duration::from_millis(descriptor.timeout_ms.min(self.manifest.request_timeout_ms));
        let mut child_args = args.clone();
        let native_target = if self.interfaces.native_refs {
            child_args
                .as_object_mut()
                .and_then(|object| object.remove("_target"))
                .map(serde_json::from_value::<NativeTarget>)
                .transpose()?
        } else {
            None
        };
        if owner_scope.is_some() && native_target.is_none() {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Owner operation scope requires the admitted native target",
            ));
        }
        let voice_alignment = if descriptor.name == voice_alignment::COMMAND {
            if self.identity.id != "driver:audio-analysis"
                || !cfg!(target_os = "linux")
                || self.manifest.protocol < 7
                || !self.manifest.interfaces.host_tools
                || context.session.is_empty()
            {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Voice alignment requires the admitted Linux Host runtime",
                ));
            }
            self.profile_observation
                .as_ref()
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Unsupported,
                        "Voice alignment requires a retained runtime profile",
                    )
                })?
                .require_execution_readiness()?;
            Some(Arc::new(
                voice_alignment::Observation::new(&child_args).ok_or_else(|| {
                    Error::invalid("Voice alignment request cannot be bound to its Host tool")
                })?,
            ))
        } else {
            None
        };
        let request_context = (self.manifest.protocol >= 3).then(|| DriverRequestContext {
            session: context.session.clone(),
            native_target,
        });
        let execute = Request::Execute {
            id: id.clone(),
            command: descriptor.name.clone(),
            descriptor_sha256: actual,
            args: child_args,
            context: request_context,
        };

        // The outer error means that the driver is broken and has to stop. The inner one ends this
        // request only: the driver answered, and other sessions keep their applications.
        let response_future = async {
            match &self.io {
                ProtocolIo::V1(io) => {
                    let mut io = io.lock().await;
                    tokio::select! {
                        biased;
                        _ = context.cancellation.cancelled() => {
                            self.terminate.cancel();
                            Err(Error::new(
                                ErrorCode::Cancelled,
                                "Driver v1 execution cancelled by terminating its isolated process",
                            ).uncertain())
                        }
                        response = request(&mut io, &execute, timeout) => response.map(Ok)
                    }
                }
                ProtocolIo::V2(io) => {
                    let mut receiver = io
                        .begin_observed(
                            &execute,
                            &id,
                            context.cancellation.clone(),
                            owner_scope,
                            native_mux,
                            voice_alignment.clone(),
                        )
                        .await?;
                    let answered = |answer: std::result::Result<Response, _>| {
                        answer.map(Ok).map_err(|_: oneshot::error::RecvError| {
                            Error::unavailable("Driver response channel closed")
                        })
                    };
                    let stopped = tokio::select! {
                        answer = &mut receiver => return answered(answer),
                        _ = tokio::time::sleep(timeout) => {
                            Error::new(ErrorCode::Timeout, "Driver execution timed out")
                        }
                        _ = context.cancellation.cancelled() => {
                            Error::new(ErrorCode::Cancelled, "Driver execution cancelled")
                        }
                    };
                    if !self.interfaces.cooperative_cancellation {
                        if stopped.code == ErrorCode::Timeout {
                            io.cancel_pending(&id).await;
                            return Err(stopped);
                        }
                        self.terminate.cancel();
                        return Err(Error::new(
                            ErrorCode::Cancelled,
                            "Driver execution cancelled; child has no cooperative cancellation contract",
                        ).uncertain());
                    }
                    // The request stays pending until the driver answers it. An answer to a request
                    // that is not pending counts as a broken driver, and stopping that would close
                    // the applications of every session.
                    let cancel_id = unique_id();
                    let ack = io
                        .request(
                            &Request::Cancel {
                                id: cancel_id.clone(),
                                target: id.clone(),
                            },
                            &cancel_id,
                            Duration::from_secs(2),
                        )
                        .await?;
                    match ack {
                        Response::Cancelled {
                            id: response_id,
                            target,
                            ..
                        } if response_id == cancel_id && target == id => {}
                        _ => {
                            self.terminate.cancel();
                            return Err(Error::new(
                                ErrorCode::ProtocolMismatch,
                                "Driver cancellation acknowledgement mismatch",
                            )
                            .uncertain());
                        }
                    }
                    match tokio::time::timeout(Duration::from_secs(3), &mut receiver).await {
                        Ok(Ok(Response::Failure { .. })) if stopped.code == ErrorCode::Timeout => {
                            Ok(Err(stopped))
                        }
                        Ok(answer) => answered(answer),
                        Err(_) => {
                            self.terminate.cancel();
                            Err(Error::new(
                                ErrorCode::Cancelled,
                                "Driver accepted cancellation but did not terminate the request",
                            )
                            .uncertain())
                        }
                    }
                }
            }
        };
        tokio::pin!(response_future);
        let cpu_watch = wait_for_operation_cpu_budget(
            self.process_id,
            self.cpu_accounting.clone(),
            self.manifest.resources.operation_cpu_seconds,
        );
        tokio::pin!(cpu_watch);
        let response = tokio::select! {
            biased;
            budget = &mut cpu_watch => {
                if let ProtocolIo::V2(io) = &self.io {
                    io.cancel_pending(&id).await;
                }
                self.terminate.cancel();
                let terminated = tokio::time::timeout(
                    Duration::from_secs(2),
                    self.closed.cancelled(),
                )
                .await
                .is_ok();
                match budget {
                    Ok(()) if terminated => {
                        return Err(Error::new(
                            ErrorCode::ResourceExhausted,
                            "Driver exceeded its per-operation CPU budget",
                        ).uncertain());
                    }
                    Ok(()) => {
                        return Err(Error::new(
                            ErrorCode::ResourceExhausted,
                            "Driver exceeded its per-operation CPU budget and termination did not complete",
                        ).uncertain());
                    }
                    Err(error) => return Err(error.uncertain()),
                }
            }
            response = &mut response_future => response,
        };

        match response {
            Ok(Err(stopped)) => Err(stopped.uncertain()),
            Ok(Ok(response)) => {
                let nothing_done = matches!(
                    &response,
                    Response::Failure { error, .. } if error.outcome_known
                );
                let value = match Self::execution_result(response, &id) {
                    Ok(value) => value,
                    Err(error) => {
                        let refusal = match &self.io {
                            ProtocolIo::V2(io) => {
                                io.tool_sessions.take_refusal(&id, error.code, nothing_done)
                            }
                            ProtocolIo::V1(_) => None,
                        };
                        return Err(refusal.unwrap_or(error));
                    }
                };
                if voice_alignment
                    .as_ref()
                    .is_some_and(|trace| !trace.matches_result(&value))
                {
                    return Err(Error::new(
                        ErrorCode::BackendFailed,
                        "Voice alignment result does not match its original Host child",
                    )
                    .uncertain());
                }
                Ok(value)
            }
            Err(error) => {
                self.terminate.cancel();
                Err(error.uncertain())
            }
        }
    }
    fn execution_result(response: Response, id: &str) -> Result<Value> {
        match response {
            Response::Result {
                id: response_id,
                value,
            } if response_id == id => Ok(value),
            Response::Failure {
                id: response_id,
                error,
            } if response_id == id => {
                // Live driver test suites can opt in to see the driver's own class and
                // message before redaction. Product builds never enable this feature.
                #[cfg(feature = "tool-failure-diagnostics")]
                eprintln!(
                    "driver failure before redaction: code={:?} message={}",
                    error.code, error.message
                );
                // A typed refusal happens before the driver changes anything, so its outcome is
                // known. The message is rebuilt here from bounded names or a fixed reason; the
                // driver's own text still does not cross.
                if error.outcome_known
                    && let Some(mut refusal) = error
                        .file_refusal
                        .map(|reason| reason.into_error())
                        .or_else(|| error.shared_data.and_then(|detail| detail.into_error()))
                        .or_else(|| error.scene_refusal.and_then(|detail| detail.into_error()))
                    && refusal.code == error.code
                {
                    refusal.shared_data = None;
                    refusal.file_refusal = None;
                    refusal.scene_refusal = None;
                    return Err(refusal);
                }
                // Retain existing text redaction. Only a fixed typed, bounded
                // compatibility field crosses this boundary; it grants no authority.
                // The wording depends only on the error code, never on what the driver wrote.
                let message = if error.code == ErrorCode::StaleReference {
                    "Something this call refers to is out of date. Look it up again and use the new reference; the driver's own text was redacted"
                } else {
                    "Driver reported an error; untrusted payload was redacted"
                };
                let mut public = Error::new(error.code, message).uncertain();
                public.native_diagnostic = error.native_diagnostic.filter(|d| d.is_valid());
                Err(public)
            }
            _ => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Driver returned an unexpected execution response",
            )
            .uncertain()),
        }
    }
}

#[async_trait]
impl Provider for DriverProvider {
    fn identity(&self) -> &ProviderIdentity {
        &self.identity
    }
    fn supports(&self, command: &str) -> bool {
        self.descriptor_digests
            .read()
            .map(|digests| digests.contains_key(command))
            .unwrap_or(false)
    }
    async fn capabilities(&self) -> Result<Vec<ProvidedCapability>> {
        if self.interfaces.dynamic_capabilities {
            self.refresh_capabilities().await
        } else {
            self.capabilities
                .read()
                .map(|capabilities| capabilities.clone())
                .map_err(|_| Error::new(ErrorCode::Internal, "Driver capability cache poisoned"))
        }
    }
    async fn probe(&self) -> Vec<Feature> {
        let capabilities = self
            .capabilities
            .read()
            .map(|capabilities| capabilities.clone())
            .unwrap_or_default();
        capabilities
            .iter()
            .map(|capability| Feature {
                backend: self.identity.id.clone(),
                capability: capability.descriptor.name.clone(),
                status: if self.closed.is_cancelled() {
                    CapabilityStatus::Unavailable
                } else {
                    CapabilityStatus::Supported
                },
                reason: if self.closed.is_cancelled() {
                    "Driver process disconnected".into()
                } else {
                    "Pinned sandboxed driver is connected".into()
                },
                remediation: if self.closed.is_cancelled() {
                    "Restart the owner-configured driver".into()
                } else {
                    String::new()
                },
            })
            .collect()
    }
    fn operation_feature(&self, command: &str) -> Option<String> {
        self.supports(command).then(|| command.to_owned())
    }
    fn interfaces(&self) -> ProviderInterfaces {
        self.interfaces
    }
    fn events(&self) -> Option<broadcast::Receiver<ProviderSignal>> {
        self.signals.as_ref().map(broadcast::Sender::subscribe)
    }
    fn closed(&self) -> Option<CancellationToken> {
        Some(self.closed.clone())
    }
    fn supports_owner_operation_permits(&self) -> bool {
        self.manifest.protocol >= 9
    }
    async fn pairing_decision(
        &self,
        id: &str,
        answer: semwright_types::PairingAnswer,
    ) -> Result<()> {
        if self.closed.is_cancelled() {
            return Err(Error::unavailable("Driver process is disconnected"));
        }
        let ProtocolIo::V2(io) = &self.io else {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver protocol v1 cannot receive pairing decisions",
            ));
        };
        if self.manifest.protocol < 9 || !self.manifest.interfaces.pairing {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate plugin pairing",
            ));
        }
        answer.validate()?;
        let decision = Request::PairingDecision {
            id: id.to_owned(),
            answer,
        };
        let mut input = io.input.lock().await;
        write_frame(&mut *input, &decision).await
    }
    async fn execute(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
    ) -> Result<Value> {
        self.execute_owned(context, descriptor, args, None, None)
            .await
    }
    async fn execute_with_owner_scope(
        &self,
        context: &Context,
        descriptor: &CommandDescriptor,
        args: &Value,
        owner_scope: Option<Arc<dyn OwnerOperationAuthority>>,
    ) -> Result<Value> {
        self.execute_owned(context, descriptor, args, owner_scope, None)
            .await
    }
    fn emits_native_refs(&self) -> bool {
        self.interfaces.native_refs
    }
    async fn validate(&self, target: &NativeTarget) -> Result<()> {
        if !self.interfaces.native_refs || self.manifest.protocol < 3 {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "Driver did not negotiate native reference validation",
            ));
        }
        let id = unique_id();
        let timeout = Duration::from_millis(self.manifest.request_timeout_ms.min(5_000));
        let request = Request::Validate {
            id: id.clone(),
            target: target.clone(),
        };
        let response = match &self.io {
            ProtocolIo::V1(_) => {
                return Err(Error::new(
                    ErrorCode::Unsupported,
                    "Driver protocol v1 cannot validate native references",
                ));
            }
            ProtocolIo::V2(io) => io.request(&request, &id, timeout).await?,
        };
        match response {
            Response::Validated { id: response_id } if response_id == id => Ok(()),
            Response::Failure {
                id: response_id,
                error,
            } if response_id == id => Err(Error::new(
                error.code,
                "Driver rejected native reference; child details were redacted",
            )),
            _ => Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Driver native-reference validation response mismatch",
            )),
        }
    }
    async fn shutdown(&self) -> Result<()> {
        if self.manifest.protocol >= 9 {
            let ProtocolIo::V2(io) = &self.io else {
                return Err(Error::new(
                    ErrorCode::ProtocolMismatch,
                    "Owned driver shutdown requires protocol v2 transport",
                )
                .uncertain());
            };
            return shutdown_owned_driver(
                io,
                &self._owner_operations,
                &self.closed,
                &self.terminate,
            )
            .await;
        }
        if self.closed.is_cancelled() {
            return Ok(());
        }
        let id = unique_id();
        let response = self
            .exchange(
                Request::Shutdown { id: id.clone() },
                &id,
                Duration::from_secs(3),
            )
            .await?;
        if !matches!(response, Response::Shutdown { id: response_id } if response_id == id) {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Driver shutdown acknowledgement mismatch",
            ));
        }
        if tokio::time::timeout(Duration::from_secs(3), self.closed.cancelled())
            .await
            .is_err()
        {
            self.terminate.cancel();
            tokio::time::timeout(Duration::from_secs(2), self.closed.cancelled())
                .await
                .map_err(|_| Error::new(ErrorCode::Timeout, "Driver could not be terminated"))?;
            return Err(Error::new(
                ErrorCode::Timeout,
                "Driver did not exit after shutdown acknowledgement",
            ));
        }
        Ok(())
    }
}

impl Drop for DriverProvider {
    fn drop(&mut self) {
        self.terminate.cancel();
    }
}

#[derive(Debug, Serialize)]
pub struct ConformanceReport {
    pub provider: String,
    pub namespace: String,
    pub version: String,
    pub capabilities: usize,
    pub sandboxed: bool,
    pub persistent_process: bool,
    pub health: bool,
    pub executed_read_only: bool,
    pub shutdown: bool,
}

/// Connect, and when the driver does not start, add the last thing it wrote to standard error.
/// Only the owner runs this check, so the reason never reaches an agent.
async fn connect_with_reason(
    manifest: Manifest,
    state: &Path,
    helper: &Path,
    roots: &[FilesystemGrant],
    allow_network: bool,
) -> Result<Arc<DriverProvider>> {
    let original: Arc<[u8]> = serde_json::to_vec(&manifest)?.into();
    let output = DriverStartupStderrCustody::for_manifest(&manifest)?;
    let connected = DriverProvider::connect_with_gpu_and_retained_manifest_observed(
        (manifest, original),
        state,
        helper,
        roots,
        allow_network,
        false,
        (None, output.clone()),
    )
    .await;
    let mut error = match connected {
        Ok(provider) => return Ok(provider),
        Err(error) => error,
    };
    for _ in 0..20 {
        if output.drain_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if let Some(reason) = last_line(output.snapshot().prefix()) {
        error.message = format!("{}: {reason}", error.message);
    }
    Err(error)
}

/// The last line of a program's output, short and without control characters.
fn last_line(output: &[u8]) -> Option<String> {
    let output = String::from_utf8_lossy(output);
    let line = output.lines().rfind(|line| !line.trim().is_empty())?;
    Some(
        line.trim()
            .chars()
            .filter(|character| !character.is_control())
            .take(300)
            .collect(),
    )
}

pub async fn conformance(
    manifest: Manifest,
    state: &Path,
    helper: &Path,
    roots: &[FilesystemGrant],
    allow_network: bool,
) -> Result<ConformanceReport> {
    let provider = connect_with_reason(manifest, state, helper, roots, allow_network).await?;
    let capabilities = Provider::capabilities(provider.as_ref()).await?;
    let provider_id = provider.identity.id.clone();
    let namespace = provider.identity.namespace.clone();
    let version = provider.identity.version.clone();
    let safe = capabilities.iter().find(|capability| {
        capability.descriptor.risk == semwright_types::Risk::ReadOnly
            && capability.descriptor.dry_run
            && capability
                .descriptor
                .input_schema
                .get("type")
                .and_then(Value::as_str)
                == Some("object")
            && capability
                .descriptor
                .input_schema
                .get("required")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
    });
    let executed_read_only = if let Some(capability) = safe {
        let context = Context {
            session: "driver-conformance".into(),
            request_id: semwright_types::unique_id(),
            cancellation: CancellationToken::new(),
        };
        Provider::execute(
            provider.as_ref(),
            &context,
            &capability.descriptor,
            &json!({}),
        )
        .await?;
        true
    } else {
        false
    };
    Provider::shutdown(provider.as_ref()).await?;
    Ok(ConformanceReport {
        provider: provider_id,
        namespace,
        version,
        capabilities: capabilities.len(),
        sandboxed: true,
        persistent_process: true,
        health: true,
        executed_read_only,
        shutdown: true,
    })
}

#[cfg(test)]
mod last_line_tests {
    use super::last_line;

    #[test]
    fn the_reason_is_the_last_line_without_control_characters() {
        let output = b"starting\nstopped: \x1b[31mAccess denied\r\n \n";
        assert_eq!(last_line(output).unwrap(), "stopped: [31mAccess denied");
        assert_eq!(last_line(&[b'x'; 900]).unwrap().len(), 300);
        assert_eq!(last_line(b"\n \n"), None);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod owned_shutdown_tests {
    use super::*;
    use std::process::Stdio;

    // Real child/process and the production Host transport; this intentionally
    // makes no claim about a sandbox, SDK negotiation or an application Store.
    const CHILD: &str = r#"
import json, os, signal, struct, sys, time
mode = sys.argv[1]
if mode.startswith("before-ack-"):
    sys.exit(int(mode.rsplit("-", 1)[1]))
header = sys.stdin.buffer.read(4)
assert len(header) == 4
size = struct.unpack(">I", header)[0]
assert 0 < size < 4096
request = json.loads(sys.stdin.buffer.read(size))
assert request["type"] == "shutdown"
reply = {"type": "shutdown", "id": "wrong-id" if mode == "wrong-ack" else request["id"]}
raw = json.dumps(reply).encode()
sys.stdout.buffer.write(struct.pack(">I", len(raw)) + raw)
sys.stdout.buffer.flush()
if mode == "truncated-header":
    sys.stdout.buffer.write(b"\x00")
elif mode == "truncated-body":
    sys.stdout.buffer.write(struct.pack(">I", 20) + b"{")
elif mode == "malformed-body":
    sys.stdout.buffer.write(struct.pack(">I", 1) + b"{")
sys.stdout.buffer.flush()
if mode == "signal":
    os.kill(os.getpid(), signal.SIGTERM)
if mode == "stall":
    time.sleep(30)
sys.exit(23 if mode == "nonzero" else 0)
"#;

    struct ChildFixture {
        io: V2Io,
        owner: Arc<operation_permits::OwnerOperations>,
        closed: CancellationToken,
        terminate: CancellationToken,
        monitor: tokio::task::JoinHandle<()>,
    }

    impl ChildFixture {
        fn spawn(mode: &str) -> Self {
            let child = Command::new("/usr/bin/python3")
                .args(["-c", CHILD, mode])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .expect("real bounded shutdown child");
            let mut child = SandboxProcess::from_tokio_child(child).unwrap();
            let io = V2Io::new(child.take_stdin().unwrap());
            let output = child.take_stdout().unwrap();
            let owner = Arc::new(operation_permits::OwnerOperations::default());
            let closed = CancellationToken::new();
            let terminate = CancellationToken::new();
            let (signals, _) = broadcast::channel(8);
            spawn_v2_reader(
                output,
                io.clone(),
                signals,
                V2ReaderProtocol {
                    interfaces: DriverInterfaces::default(),
                    version: 9,
                },
                None,
                None,
                owner.clone(),
                closed.clone(),
                terminate.clone(),
            );
            let monitor_owner = owner.clone();
            let monitor_closed = closed.clone();
            let monitor_terminate = terminate.clone();
            let monitor = tokio::spawn(async move {
                observe_owned_process_exit(&mut child, &monitor_terminate, &monitor_owner).await;
                monitor_closed.cancel();
            });
            Self {
                io,
                owner,
                closed,
                terminate,
                monitor,
            }
        }

        async fn shutdown(&self) -> Result<()> {
            tokio::time::timeout(
                Duration::from_secs(9),
                shutdown_owned_driver(&self.io, &self.owner, &self.closed, &self.terminate),
            )
            .await
            .expect("bounded production shutdown")
        }

        async fn reaped(&mut self) {
            tokio::time::timeout(Duration::from_secs(5), &mut self.monitor)
                .await
                .expect("bounded child monitor")
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), self.owner.wait_physical_exit())
                .await
                .expect("actual child exit retained independently of graceful outcome");
        }
    }

    impl Drop for ChildFixture {
        fn drop(&mut self) {
            self.terminate.cancel();
        }
    }

    #[tokio::test]
    async fn real_child_ack_eof_zero_exit_is_graceful() {
        let mut child = ChildFixture::spawn("zero");
        child.shutdown().await.unwrap();
        assert!(child.owner.shutdown_acknowledged().unwrap());
        assert!(
            !child.terminate.is_cancelled(),
            "clean EOF must not force a kill"
        );
        child.reaped().await;
    }

    #[tokio::test]
    async fn real_child_exit_without_ack_is_not_graceful() {
        for mode in ["before-ack-0", "before-ack-23"] {
            let mut child = ChildFixture::spawn(mode);
            child.reaped().await;
            let error = child.shutdown().await.unwrap_err();
            assert!(!error.outcome_known, "{mode}: {error:?}");
            assert!(!child.owner.shutdown_acknowledged().unwrap());
        }
    }

    #[tokio::test]
    async fn real_child_nonzero_or_signal_after_ack_is_not_graceful() {
        for mode in ["nonzero", "signal"] {
            let mut child = ChildFixture::spawn(mode);
            let error = child.shutdown().await.unwrap_err();
            assert!(!error.outcome_known, "{mode}: {error:?}");
            assert!(child.owner.shutdown_acknowledged().unwrap(), "{mode}");
            child.reaped().await;
        }
    }

    #[tokio::test]
    async fn real_child_wrong_ack_or_truncated_frame_is_not_graceful() {
        for mode in [
            "wrong-ack",
            "truncated-header",
            "truncated-body",
            "malformed-body",
        ] {
            let mut child = ChildFixture::spawn(mode);
            let error = child.shutdown().await.unwrap_err();
            assert!(!error.outcome_known, "{mode}: {error:?}");
            assert_eq!(
                child.owner.shutdown_acknowledged().unwrap(),
                mode != "wrong-ack"
            );
            child.reaped().await;
        }
    }

    #[tokio::test]
    async fn real_child_ack_without_exit_requires_emergency_cleanup() {
        let mut child = ChildFixture::spawn("stall");
        let error = child.shutdown().await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        assert!(!error.outcome_known);
        assert!(child.owner.shutdown_acknowledged().unwrap());
        assert!(child.terminate.is_cancelled());
        child.reaped().await;
        let after_cleanup = child.shutdown().await.unwrap_err();
        assert!(
            !after_cleanup.outcome_known,
            "cleanup cannot upgrade the failed shutdown"
        );
    }
}

#[cfg(test)]
mod host_tool_protocol_tests {
    use super::*;

    fn pending_entry(allows_host_tools: bool) -> PendingResponse {
        let (sender, _receiver) = oneshot::channel();
        PendingResponse {
            sender,
            expects_shutdown: false,
            allows_host_tools,
            owner_scope: None,
            session: allows_host_tools.then(|| "session-a".into()),
            caller: CancellationToken::new(),
            cancellation: CancellationToken::new(),
            charged_tool_cpu_seconds: Arc::new(Mutex::new(0)),
            native_mux: None,
            voice_alignment: None,
        }
    }

    #[test]
    fn host_tool_parent_must_be_execute_and_ids_must_not_collide() {
        let mut pending = BTreeMap::new();
        pending.insert("execute-parent".into(), pending_entry(true));
        pending.insert("health-parent".into(), pending_entry(false));

        let execute_parent = host_tool_parent(&pending, "tool-1", "execute-parent")
            .expect("an active Execute request may own a Host-mediated tool call");
        assert_eq!(execute_parent.2.as_deref(), Some("session-a"));
        assert!(
            host_tool_parent(&pending, "tool-2", "health-parent").is_none(),
            "non-Execute requests may not gain Host-tool authority"
        );
        assert!(
            host_tool_parent(&pending, "execute-parent", "execute-parent").is_none(),
            "tool IDs may not collide with pending protocol request IDs"
        );
        assert!(
            host_tool_parent(&pending, "tool-3", "missing-parent").is_none(),
            "tool calls may not outlive or invent their parent request"
        );
    }

    #[test]
    fn host_tool_calls_are_unique_parent_scoped_and_bounded() {
        let mut calls = BTreeSet::new();
        let mut parents = BTreeSet::new();
        for index in 0..MAX_HOST_TOOL_CALLS {
            assert!(register_host_tool_call(
                &mut calls,
                &mut parents,
                &format!("tool-{index}"),
                &format!("parent-{index}"),
            ));
        }
        assert!(!register_host_tool_call(
            &mut calls,
            &mut parents,
            "tool-overflow",
            "parent-overflow",
        ));
        calls.remove("tool-0");
        parents.remove("parent-0");
        assert!(!register_host_tool_call(
            &mut calls,
            &mut parents,
            "tool-1",
            "parent-replacement",
        ));
        assert!(!register_host_tool_call(
            &mut calls,
            &mut parents,
            "tool-replacement",
            "parent-1",
        ));
        assert!(register_host_tool_call(
            &mut calls,
            &mut parents,
            "tool-replacement",
            "parent-replacement",
        ));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn manifest() -> Manifest {
        Manifest {
            manifest_version: 1,
            protocol: 1,
            id: "fixture".into(),
            version: "1".into(),
            publisher: "tests".into(),
            executable: "/tmp/fixture".into(),
            sha256: "a".repeat(64),
            application: semwright_driver_sdk::ApplicationMatch {
                desktop_id: Some("org.example.Fixture".into()),
                ..Default::default()
            },
            transport: semwright_driver_sdk::Transport::StdioV1,
            mounts: vec![],
            system_config: vec![],
            secrets: vec![],
            tools: vec![],
            network: false,
            nvidia_gpu: false,
            loopback_port: None,
            resources: semwright_driver_sdk::DriverResources::default(),
            request_timeout_ms: 1000,
            interfaces: semwright_driver_sdk::DriverInterfaces::default(),
        }
    }

    #[test]
    fn driver_failures_are_redacted_except_a_typed_refusal() {
        let failure = |error: Error| {
            DriverProvider::execution_result(
                Response::Failure {
                    id: "1".into(),
                    error,
                },
                "1",
            )
            .unwrap_err()
        };
        let refusal = semwright_types::SharedDataRefusal {
            rna_type: "Material".into(),
            name: "Wood".into(),
            objects: vec!["Chair.001".into(), "Chair.002".into()],
            count: 2,
            complete: true,
            hint: semwright_types::SharedDataHint::Copy,
        };

        // The message is rebuilt from the typed detail, not copied from the driver.
        let mut sent = refusal.clone().into_error().unwrap();
        let expected = sent.message.clone();
        sent.message = "driver text".into();
        sent.candidates = vec!["driver candidate".into()];
        let public = failure(sent.clone());
        assert_eq!(public.code, ErrorCode::Conflict);
        assert_eq!(public.message, expected);
        assert_eq!(public.candidates, ["Chair.001", "Chair.002"]);
        assert!(public.outcome_known);
        assert!(public.shared_data.is_none());

        // A refused save says why, also without the driver's text.
        let reason = semwright_types::FileRefusal::ChangedOnDisk;
        let mut sent_file = reason.into_error();
        sent_file.message = "driver text".into();
        let public = failure(sent_file.clone());
        assert_eq!(public.code, ErrorCode::Conflict);
        assert_eq!(public.message, reason.into_error().message);
        assert!(public.outcome_known);
        assert!(public.file_refusal.is_none());
        let mut file_other_code = sent_file.clone();
        file_other_code.code = ErrorCode::BackendFailed;
        let scene = semwright_types::SceneRefusal {
            reason: semwright_types::SceneRefusalReason::InheritedNode,
            subject: "Body/Lamp".into(),
            file: Some("res://car.tscn".into()),
            names: vec![],
            count: 0,
        };
        let mut sent_scene = scene.into_error().unwrap();
        let expected = sent_scene.message.clone();
        sent_scene.message = "driver text".into();
        let public = failure(sent_scene.clone());
        assert_eq!(public.code, ErrorCode::PermissionDenied);
        assert_eq!(public.message, expected);
        assert!(public.outcome_known);
        assert!(public.scene_refusal.is_none());
        let mut scene_other_code = sent_scene.clone();
        scene_other_code.code = ErrorCode::BackendFailed;
        let mut scene_out_of_bounds = sent_scene.clone();
        scene_out_of_bounds.scene_refusal.as_mut().unwrap().file = None;

        // Everything else stays redacted with an uncertain outcome.
        let mut other_code = sent.clone();
        other_code.code = ErrorCode::BackendFailed;
        let mut out_of_bounds = sent.clone();
        out_of_bounds.shared_data.as_mut().unwrap().count = 5000;
        for error in [
            Error::new(ErrorCode::Conflict, "driver text"),
            other_code,
            out_of_bounds,
            sent.uncertain(),
            file_other_code,
            sent_file.uncertain(),
            scene_other_code,
            scene_out_of_bounds,
            sent_scene.uncertain(),
        ] {
            let public = failure(error);
            assert_eq!(
                public.message,
                "Driver reported an error; untrusted payload was redacted"
            );
            assert!(public.candidates.is_empty());
            assert!(!public.outcome_known);
            assert!(public.shared_data.is_none());
            assert!(public.scene_refusal.is_none());
        }

        // An out-of-date reference says what to do next, still without the driver's text.
        let public = failure(Error::new(ErrorCode::StaleReference, "driver text"));
        assert_eq!(public.code, ErrorCode::StaleReference);
        assert!(public.message.contains("Look it up again"));
        assert!(!public.message.contains("driver text"));
        assert!(!public.outcome_known);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_host_tool_cpu_limit_respects_sandbox_floor_without_changing_wall_deadline() {
        assert_eq!(linux_host_tool_cpu_limit(Duration::from_millis(1)), 5);
        assert_eq!(linux_host_tool_cpu_limit(Duration::from_secs(2)), 5);
        assert_eq!(linux_host_tool_cpu_limit(Duration::from_millis(5_001)), 6);
    }

    #[test]
    fn nvidia_gpu_owner_gate_and_application_only_handoff_are_independent() {
        let mut candidate = manifest();
        assert!(validate_nvidia_gpu_permission(&candidate, false).is_ok());
        candidate.nvidia_gpu = true;
        assert_eq!(
            validate_nvidia_gpu_permission(&candidate, false)
                .unwrap_err()
                .code,
            ErrorCode::PolicyDenied
        );
        #[cfg(target_os = "linux")]
        assert!(validate_nvidia_gpu_permission(&candidate, true).is_ok());
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            validate_nvidia_gpu_permission(&candidate, true)
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
        #[cfg(unix)]
        {
            let spec = sandbox_spec(
                &candidate,
                Path::new("/tmp/driver"),
                Path::new("/tmp/helper"),
                &[],
                None,
                &[],
            )
            .unwrap();
            assert!(
                !spec.nvidia_gpu,
                "Rust driver must never inherit application GPU authority"
            );
            assert!(
                !spec
                    .environment
                    .iter()
                    .any(|(name, _)| name == "SEMWRIGHT_NVIDIA_GPU")
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn nvidia_native_tool_resources_preserve_driver_and_other_caps() {
        let mut candidate = manifest();
        candidate.resources.address_space_bytes = 4_294_967_296;
        candidate.resources.cpu_seconds = 300;
        candidate.resources.open_files = 256;
        candidate.resources.processes = 128;
        let mut spec = sandbox_spec(
            &candidate,
            Path::new("/tmp/driver"),
            Path::new("/tmp/helper"),
            &[],
            None,
            &[],
        )
        .unwrap();
        let baseline = spec.clone();
        let mut resources = candidate.resources.clone();
        resources.address_space_bytes = 8_589_934_592;
        let contract = DriverToolMount {
            root: "blender-session-runner".into(),
            name: "blender-session-runner".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: true,
            resources: Some(resources),
            windows_lpac: Vec::new(),
        };
        assert!(apply_linux_gpu_tool_resources(&mut spec, &contract).is_err());
        assert_eq!(
            spec.limits.as_ref().unwrap().address_space_bytes,
            4_294_967_296
        );
        spec.nvidia_gpu = true;
        apply_linux_gpu_tool_resources(&mut spec, &contract).unwrap();
        let limits = spec.limits.as_ref().unwrap();
        let original = baseline.limits.as_ref().unwrap();
        assert_eq!(limits.address_space_bytes, 8_589_934_592);
        assert_eq!(original.address_space_bytes, 4_294_967_296);
        assert_eq!(limits.cpu_seconds, 300);
        assert_eq!(limits.open_files, original.open_files);
        assert_eq!(limits.processes, original.processes);
        assert_eq!(limits.file_size_bytes, original.file_size_bytes);
        let mut session = baseline.clone();
        session.nvidia_gpu = true;
        apply_linux_session_limits(&mut session, &contract).unwrap();
        let session = session.limits.unwrap();
        assert_eq!(session.address_space_bytes, 8_589_934_592);
        assert_eq!(session.cpu_seconds, tool_sessions::CPU_SECONDS);
        for change in 0..4 {
            let mut denied = contract.clone();
            match change {
                0 => denied.resources.as_mut().unwrap().cpu_seconds += 1,
                1 => denied.name = "mlt-render".into(),
                2 => denied.resources.as_mut().unwrap().address_space_bytes += 1,
                _ => denied.resources.as_mut().unwrap().processes += 1,
            }
            let mut child = baseline.clone();
            child.nvidia_gpu = true;
            assert!(apply_linux_gpu_tool_resources(&mut child, &denied).is_err());
            assert_eq!(
                child.limits.as_ref().unwrap().address_space_bytes,
                4_294_967_296
            );
        }
        let mut ordinary = contract.clone();
        ordinary.nvidia_gpu = false;
        ordinary.resources = None;
        let mut child = baseline.clone();
        apply_linux_gpu_tool_resources(&mut child, &ordinary).unwrap();
        assert_eq!(
            child.limits.as_ref().unwrap().address_space_bytes,
            4_294_967_296
        );
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn tool_workload_reserves_more_without_writing_more() {
        let driver = ResourceLimits {
            open_files: 256,
            processes: 128,
            cpu_seconds: 300,
            address_space_bytes: 4_294_967_296,
            file_size_bytes: 1_073_741_824,
            writable_memory_bytes: None,
        };
        let mut contract = DriverToolMount {
            root: "browser-runner".into(),
            name: "browser-runner".into(),
            sha256: "a".repeat(64),
            mounts: vec![],
            system_config: vec![],
            dependencies: vec![],
            nvidia_gpu: false,
            resources: Some(semwright_driver_sdk::DriverResources {
                open_files: 256,
                processes: 128,
                cpu_seconds: 7_200,
                operation_cpu_seconds: 0,
                address_space_bytes: 274_877_906_944,
                file_size_bytes: 8_589_934_592,
            }),
            windows_lpac: Vec::new(),
        };
        let mut limits = driver.clone();
        apply_tool_workload(Some(&mut limits), &contract).unwrap();
        assert_eq!(limits.writable_memory_bytes, Some(4_294_967_296));
        assert_eq!(limits.address_space_bytes, 274_877_906_944);
        assert_eq!(limits.file_size_bytes, 8_589_934_592);
        assert_eq!(tool_cpu_seconds(&limits, 600), 7_200);
        assert_eq!(tool_cpu_seconds(&driver, 60), 60);
        // A session has more processor time than this workload asks for.
        let mut session = driver.clone();
        apply_session_limits(Some(&mut session), &contract).unwrap();
        assert_eq!(session.cpu_seconds, tool_sessions::CPU_SECONDS);
        assert_eq!(session.address_space_bytes, 274_877_906_944);
        assert_eq!(session.writable_memory_bytes, Some(4_294_967_296));

        contract.resources.as_mut().unwrap().processes += 1;
        assert!(apply_tool_workload(Some(&mut driver.clone()), &contract).is_err());
        assert!(apply_tool_workload(None, &contract).is_err());
        contract.resources = None;
        let mut limits = driver.clone();
        apply_tool_workload(Some(&mut limits), &contract).unwrap();
        assert_eq!(limits.writable_memory_bytes, None);
        assert_eq!(limits.address_space_bytes, driver.address_space_bytes);
    }

    #[test]
    fn owner_network_consent_and_interface_negotiation_fail_closed() {
        let mut network = manifest();
        network.network = true;
        assert!(matches!(
            validate_owner_permissions(&network, &[], false),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));
        assert!(validate_owner_permissions(&network, &[], true).is_ok());

        let mut dynamic = manifest();
        dynamic.interfaces.dynamic_capabilities = true;
        assert!(matches!(
            validate_owner_permissions(&dynamic, &[], false),
            Err(error) if error.code == ErrorCode::Unsupported
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_tool_memfd_is_write_sealed() {
        let source = Path::new("/usr/bin/true");
        let digest = hex::encode(Sha256::digest(std::fs::read(source).unwrap()));
        let tool = seal_verified_tool(source, &digest, "probe").unwrap();
        let fd = tool._file.as_raw_fd();
        let data_fd = tool.data_file.as_raw_fd();
        // SAFETY: F_GETFD reads scalar flags from the live sealed memfd descriptor.
        let owner_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(owner_flags >= 0);
        assert_ne!(owner_flags & libc::FD_CLOEXEC, 0);
        let owner_metadata = tool._file.metadata().unwrap();
        let data_metadata = tool.data_file.metadata().unwrap();
        assert_eq!(owner_metadata.dev(), data_metadata.dev());
        assert_eq!(owner_metadata.ino(), data_metadata.ino());
        assert_eq!(data_metadata.permissions().mode() & 0o777, 0o500);
        // SAFETY: F_GETFD reads scalar descriptor flags from the live read-only descriptor.
        let data_fd_flags = unsafe { libc::fcntl(data_fd, libc::F_GETFD) };
        // SAFETY: F_GETFL reads scalar file status flags from the live read-only descriptor.
        let data_status_flags = unsafe { libc::fcntl(data_fd, libc::F_GETFL) };
        assert!(data_fd_flags >= 0);
        assert!(data_status_flags >= 0);
        assert_eq!(data_fd_flags & libc::FD_CLOEXEC, 0);
        assert_eq!(data_status_flags & libc::O_ACCMODE, libc::O_RDONLY);
        let required =
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
        // SAFETY: fd is a live memfd retained by tool.
        let actual = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
        assert_eq!(actual & required, required);

        let byte = b"x";
        // SAFETY: pwrite reads one byte from a live static buffer and targets the live memfd.
        let written = unsafe { libc::pwrite(fd, byte.as_ptr().cast(), 1, 0) };
        assert_eq!(written, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dependency_reopen_has_an_independent_zero_offset() {
        let source = Path::new("/usr/bin/true");
        let digest = hex::encode(Sha256::digest(std::fs::read(source).unwrap()));
        let tool = seal_verified_tool(source, &digest, "dependency").unwrap();

        let mut first = fresh_linux_dependency_file(&tool.data_file).unwrap();
        let mut second = fresh_linux_dependency_file(&tool.data_file).unwrap();

        let mut consumed = Vec::new();
        std::io::Read::read_to_end(&mut first, &mut consumed).unwrap();
        assert!(!consumed.is_empty());

        let mut magic = [0u8; 4];
        std::io::Read::read_exact(&mut second, &mut magic).unwrap();
        assert_eq!(&magic, b"\x7fELF");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn operation_cpu_watchdog_counts_busy_descendants_from_worker_threads() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut child = std::process::Command::new("/usr/bin/yes")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            ready_tx.send(child.id()).unwrap();
            let _ = stop_rx.recv_timeout(Duration::from_secs(5));
            let _ = child.kill();
            let _ = child.wait();
        });

        let child_pid = ready_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("worker-thread child did not start");
        let root = std::process::id();
        assert!(
            process_children(root).unwrap().contains(&child_pid),
            "child spawned by a secondary thread must remain visible to CPU accounting"
        );

        tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_operation_cpu_budget(root, None, 1),
        )
        .await
        .expect("CPU watchdog did not fire")
        .expect("CPU accounting failed");

        let _ = stop_tx.send(());
        worker.join().unwrap();
    }

    #[test]
    fn system_config_requires_an_explicit_readable_owner_grant() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let mut candidate = manifest();
        candidate.system_config = vec![semwright_driver_sdk::SystemConfigMount {
            root: "app-config".into(),
            destination: "/etc/example-app".into(),
        }];

        assert!(matches!(
            validate_owner_permissions(&candidate, &[], false),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let unreadable = FilesystemGrant {
            name: "app-config".into(),
            path: canonical.clone(),
            read: false,
            write: false,
        };
        assert!(matches!(
            validate_owner_permissions(&candidate, &[unreadable], false),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let readable = FilesystemGrant {
            name: "app-config".into(),
            path: canonical,
            read: true,
            write: false,
        };
        validate_owner_permissions(&candidate, &[readable], false).unwrap();
    }

    #[test]
    fn secret_mount_requires_private_small_regular_owner_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let secret_path = dir.path().join("pairing");
        std::fs::write(&secret_path, b"0123456789abcdef").unwrap();
        std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let secret_path = std::fs::canonicalize(secret_path).unwrap();

        let mut candidate = manifest();
        candidate.secrets = vec![semwright_driver_sdk::DriverSecretMount {
            root: "pairing-secret".into(),
            name: "pairing".into(),
        }];

        assert!(matches!(
            validate_owner_permissions(&candidate, &[], false),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let unreadable = FilesystemGrant {
            name: "pairing-secret".into(),
            path: secret_path.clone(),
            read: false,
            write: false,
        };
        assert!(matches!(
            validate_owner_permissions(&candidate, &[unreadable], false),
            Err(error) if error.code == ErrorCode::PolicyDenied
        ));

        let readable = FilesystemGrant {
            name: "pairing-secret".into(),
            path: secret_path.clone(),
            read: true,
            write: false,
        };
        validate_owner_permissions(&candidate, std::slice::from_ref(&readable), false).unwrap();

        std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            validate_owner_permissions(&candidate, &[readable], false),
            Err(error) if error.code == ErrorCode::PermissionDenied
        ));
    }

    #[test]
    fn sandbox_includes_read_only_system_alternatives_when_available() {
        if !Path::new("/etc/alternatives").is_dir() || !Path::new("/usr/bin/bwrap").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("driver");
        let helper = dir.path().join("sandbox");
        std::fs::write(&staged, b"driver").unwrap();
        std::fs::write(&helper, b"helper").unwrap();

        let command = sandbox_command(&manifest(), &staged, &helper, &[], None, &[]).unwrap();
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(3).any(|window| {
                window
                    == [
                        "--ro-bind".to_owned(),
                        "/etc/alternatives".to_owned(),
                        "/etc/alternatives".to_owned(),
                    ]
            }),
            "sandbox must preserve read-only update-alternatives symlink resolution"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sealed_tools_are_materialized_as_private_files_not_deleted_bind_data() {
        if !Path::new("/usr/bin/bwrap").is_file() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("driver");
        let helper = dir.path().join("sandbox");
        std::fs::write(&staged, b"driver").unwrap();
        std::fs::write(&helper, b"helper").unwrap();

        let source = Path::new("/usr/bin/true");
        let digest = hex::encode(Sha256::digest(std::fs::read(source).unwrap()));
        let tool = seal_verified_tool(source, &digest, "probe").unwrap();
        let command = sandbox_command(&manifest(), &staged, &helper, &[], None, &[tool]).unwrap();
        let args = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert!(
            args.windows(5).any(|window| {
                window[0] == "--perms"
                    && window[1] == "0500"
                    && window[2] == "--file"
                    && window[4] == "/plugin/tools/probe"
            }),
            "sealed tool must be copied from the sealed Host fd into the private sandbox root"
        );
        assert!(
            !args.iter().any(|arg| arg == "--ro-bind-data"),
            "deleted backing bind-data must not be used for executable sealed tools"
        );
    }

    #[test]
    fn writable_or_wrong_digest_executable_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("driver");
        let body = b"ELFfixture";
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert!(verify_owned_executable(&path, &hex::encode(Sha256::digest(body))).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(verify_owned_executable(&path, &"0".repeat(64)).is_err());
    }
}

#[cfg(test)]
mod owner_operation_pending_tests {
    use super::*;
    struct NoGrant;
    impl OwnerOperationAuthority for NoGrant {
        fn acquire(&self) -> Result<Box<dyn semwright_backend_api::provider::OwnerOperationLease>> {
            Err(Error::new(
                ErrorCode::Unsupported,
                "test authority does not grant",
            ))
        }
    }
    #[tokio::test]
    async fn duplicate_pending_request_keeps_original_owner_and_receiver() {
        let (writer, _reader) = tokio::io::duplex(8192);
        let input: SandboxStdin = Box::new(writer);
        let input = Arc::new(Mutex::new(input));
        let io = V2Io {
            tool_sessions: tool_sessions::Sessions::new(input.clone()),
            input,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
        };
        let id = "0123456789abcdef0123456789abcdef";
        let owner: Arc<dyn OwnerOperationAuthority> = Arc::new(NoGrant);
        let request = Request::Execute {
            id: id.into(),
            command: "fixture.apply".into(),
            descriptor_sha256: "0".repeat(64),
            args: serde_json::json!({}),
            context: Some(DriverRequestContext {
                session: "fedcba9876543210fedcba9876543210".into(),
                native_target: None,
            }),
        };
        let mut first = io
            .begin_with_owner_scope(&request, id, Some(owner.clone()))
            .await
            .unwrap();
        let duplicate = io
            .begin_with_owner_scope(&request, id, Some(Arc::new(NoGrant)))
            .await;
        assert!(matches!(duplicate, Err(ref e) if e.code == ErrorCode::Conflict));
        assert!(matches!(
            first.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        {
            let pending = io.pending.lock().await;
            let original = pending.get(id).unwrap();
            assert!(original.allows_host_tools);
            assert!(Arc::ptr_eq(original.owner_scope.as_ref().unwrap(), &owner));
        }
        io.cancel_pending(id).await;
        assert!(first.await.is_err());
    }
}

#[cfg(test)]
mod pending_request_custody_regression_tests {
    use super::*;
    #[tokio::test]
    async fn duplicate_pending_request_keeps_original_receiver() {
        let (writer, _reader) = tokio::io::duplex(8192);
        let input: SandboxStdin = Box::new(writer);
        let input = Arc::new(Mutex::new(input));
        let io = V2Io {
            tool_sessions: tool_sessions::Sessions::new(input.clone()),
            input,
            pending: Arc::new(Mutex::new(BTreeMap::new())),
        };
        let id = "0123456789abcdef0123456789abcdef";
        let request = Request::Execute {
            id: id.into(),
            command: "fixture.apply".into(),
            descriptor_sha256: "0".repeat(64),
            args: serde_json::json!({}),
            context: Some(DriverRequestContext {
                session: "fedcba9876543210fedcba9876543210".into(),
                native_target: None,
            }),
        };
        let mut first = io.begin(&request, id).await.unwrap();
        let duplicate = io.begin(&request, id).await;
        assert!(matches!(duplicate, Err(ref error) if error.code == ErrorCode::Conflict));
        match first.try_recv() {
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                panic!("duplicate admission closed the original response channel");
            }
            Ok(_) => panic!("a response appeared without any peer response"),
        }
        io.cancel_pending(id).await;
        assert!(first.await.is_err());
    }
}
