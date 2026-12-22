use semwright_types::{Error, ErrorCode, Result};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Security::{GetTokenInformation, RevertToSelf, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::{
        Pipes::{
            GetNamedPipeClientProcessId, GetNamedPipeClientSessionId, ImpersonateNamedPipeClient,
        },
        Threading::{GetCurrentProcessId, GetCurrentThread, OpenThreadToken},
    },
};

fn token_sid_bytes(token: HANDLE) -> Result<Vec<u8>> {
    let mut required = 0u32;
    // SAFETY: first call intentionally provides no buffer to obtain required size.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut required) };
    if required == 0 || required > 64 * 1024 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows token user SID unavailable",
        ));
    }
    let mut storage = vec![0u8; required as usize];
    // SAFETY: buffer is exactly the size requested by GetTokenInformation.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(storage.as_mut_ptr().cast()),
            required,
            &mut required,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Windows token user SID query failed",
        )
    })?;
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    let user = unsafe { &*(storage.as_ptr().cast::<TOKEN_USER>()) };
    let sid = user.User.Sid;
    if sid.is_invalid() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows peer SID is invalid",
        ));
    }
    // Copy the self-relative SID bytes while the TOKEN_USER backing buffer is alive.
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    let length = unsafe { windows::Win32::Security::GetLengthSid(sid) } as usize;
    if length == 0 || length > 4096 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows SID length invalid",
        ));
    }
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    Ok(unsafe { std::slice::from_raw_parts(sid.0.cast::<u8>(), length) }.to_vec())
}

struct RevertGuard;
impl Drop for RevertGuard {
    fn drop(&mut self) {
        // SAFETY: this guard exists only after successful named-pipe impersonation.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

/// Authenticate a connected named-pipe client from the kernel identity, never client JSON.
/// `owner_sid` must be the host user's SID bytes captured from its access token.
pub fn authenticate_same_user(
    pipe: HANDLE,
    owner_sid: &[u8],
    expected_session: u32,
) -> Result<u32> {
    let mut pid = 0u32;
    let mut session = 0u32;
    // SAFETY: caller passes a live connected named-pipe server handle; outputs are stack u32s.
    unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe client PID unavailable",
        )
    })?;
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    unsafe { GetNamedPipeClientSessionId(pipe, &mut session) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe client session unavailable",
        )
    })?;
    if pid == 0 || session != expected_session {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe client is outside the intended user session",
        ));
    }
    // SAFETY: impersonation is scoped by RevertGuard and is always reverted on every return path.
    unsafe { ImpersonateNamedPipeClient(pipe) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe impersonation failed",
        )
    })?;
    let _revert = RevertGuard;
    let mut token = HANDLE::default();
    // SAFETY: current thread is impersonating; TOKEN_QUERY is the only requested access.
    unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) }.map_err(
        |_| {
            Error::new(
                ErrorCode::PermissionDenied,
                "Named Pipe client token unavailable",
            )
        },
    )?;
    let peer_sid = token_sid_bytes(token);
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    unsafe {
        let _ = CloseHandle(token);
    }
    if peer_sid? != owner_sid {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe client SID does not match host owner",
        ));
    }
    Ok(pid)
}

/// A diagnostic helper only. It does not authenticate a peer.
pub fn host_process_id() -> u32 {
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    unsafe { GetCurrentProcessId() }
}

use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            SE_KERNEL_OBJECT, SetSecurityInfo,
        },
        Security::{
            ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR,
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
            PIPE_WAIT,
        },
    },
    core::{BOOL, HSTRING},
};

struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);
impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: SDDL conversion allocates the returned security descriptor with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

pub struct OwnedPipe(HANDLE);
impl Drop for OwnedPipe {
    fn drop(&mut self) {
        // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
impl OwnedPipe {
    pub fn handle(&self) -> HANDLE {
        self.0
    }
}

/// Create the first local broker pipe instance with an explicit protected DACL.
/// Only LocalSystem and the exact current-user SID receive generic-all; remote clients are rejected.
pub fn create_owner_only_server(name: &str) -> Result<OwnedPipe> {
    if name.is_empty() || name.len() > 240 || name.contains(['/', ':']) {
        return Err(Error::invalid("Invalid local Named Pipe name"));
    }
    let sid = crate::identity::current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: input HSTRING remains live and output pointer is owned until LocalFree.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &sddl,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe security descriptor creation failed",
        )
    })?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.0,
        bInheritHandle: Default::default(),
    };
    let full = HSTRING::from(format!(r"\\.\pipe\semwright-{name}"));
    // SAFETY: explicit non-inheritable security attributes remain live for the create call only.
    let handle = unsafe {
        CreateNamedPipeW(
            &full,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            16,
            1024 * 1024,
            1024 * 1024,
            5_000,
            Some(&attrs),
        )
    };
    if handle.is_invalid() {
        return Err(Error::new(
            ErrorCode::BackendFailed,
            "Owner-only Named Pipe creation failed",
        ));
    }
    Ok(OwnedPipe(handle))
}

use std::{
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    },
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, PipeMode, ServerOptions,
};

fn validate_kind(kind: &str) -> Result<()> {
    if kind.is_empty()
        || kind.len() > 32
        || !kind.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(Error::invalid("Invalid Windows pipe kind"));
    }
    Ok(())
}

pub fn pipe_path(kind: &str) -> Result<PathBuf> {
    validate_kind(kind)?;
    let sid = crate::identity::current_user_sid()?.replace('-', "_");
    Ok(PathBuf::from(format!(r"\\.\pipe\semwright-{sid}-{kind}")))
}

pub fn create_tokio_server(path: &Path, first_instance: bool) -> Result<NamedPipeServer> {
    let spelling = path.as_os_str().to_string_lossy();
    if !spelling.starts_with(r"\\.\pipe\semwright-") || spelling.len() > 256 {
        return Err(Error::invalid("Invalid Semwright Named Pipe path"));
    }
    let sid = crate::identity::current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: input is NUL-terminated and the API writes one LocalAlloc-owned descriptor pointer.
    if unsafe {
        windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            windows_sys::Win32::Security::Authorization::SDDL_REVISION_1,
            &mut raw,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe security descriptor creation failed",
        ));
    }
    struct LocalDescriptor(*mut std::ffi::c_void);
    impl Drop for LocalDescriptor {
        fn drop(&mut self) {
            // SAFETY: the descriptor was allocated by ConvertStringSecurityDescriptor...
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.0);
            }
        }
    }
    let descriptor = LocalDescriptor(raw);
    let mut attrs = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .pipe_mode(PipeMode::Byte)
        .reject_remote_clients(true)
        .max_instances(64)
        .first_pipe_instance(first_instance);
    // SAFETY: attrs and its security descriptor remain live for the synchronous CreateNamedPipe call.
    let server = unsafe {
        options.create_with_security_attributes_raw(
            path.as_os_str(),
            (&mut attrs as *mut windows_sys::Win32::Security::SECURITY_ATTRIBUTES).cast(),
        )
    }?;
    Ok(server)
}

pub fn reserve_appcontainer_loopback_server(path: &Path) -> Result<NamedPipeServer> {
    let spelling = path.as_os_str().to_string_lossy();
    if !spelling.starts_with(r"\\.\pipe\semwright-loopback-") || spelling.len() > 256 {
        return Err(Error::invalid(
            "Invalid Semwright AppContainer loopback pipe path",
        ));
    }
    let owner_sid = crate::identity::current_user_sid()?;
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;SY)(A;;GA;;;{owner_sid})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: input is NUL-terminated and the API writes one LocalAlloc-owned descriptor pointer.
    if unsafe {
        windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            windows_sys::Win32::Security::Authorization::SDDL_REVISION_1,
            &mut raw,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Reserved loopback pipe security descriptor creation failed",
        ));
    }
    struct LocalDescriptor(*mut std::ffi::c_void);
    impl Drop for LocalDescriptor {
        fn drop(&mut self) {
            // SAFETY: descriptor was allocated by ConvertStringSecurityDescriptor...
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.0);
            }
        }
    }
    let descriptor = LocalDescriptor(raw);
    let attrs = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let open_mode = windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX
        | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE
        | windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED
        | windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
    let pipe_mode = windows_sys::Win32::System::Pipes::PIPE_TYPE_BYTE
        | windows_sys::Win32::System::Pipes::PIPE_READMODE_BYTE
        | windows_sys::Win32::System::Pipes::PIPE_WAIT
        | windows_sys::Win32::System::Pipes::PIPE_REJECT_REMOTE_CLIENTS;
    // SAFETY: the NUL-terminated name and explicit owner/SYSTEM descriptor remain live for
    // CreateNamedPipeW. WRITE_DAC is requested only on this pre-spawn reservation so the Host
    // can replace its DACL with the exact kernel-observed AppContainer SID after spawn.
    let handle = unsafe {
        windows_sys::Win32::System::Pipes::CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            pipe_mode,
            16,
            64 * 1024,
            64 * 1024,
            5_000,
            &attrs,
        )
    };
    if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: CreateNamedPipeW returned one live, overlapped pipe HANDLE. Ownership transfers
    // exactly once into Tokio, which closes it on drop.
    unsafe { NamedPipeServer::from_raw_handle(handle as _) }.map_err(Into::into)
}

pub fn authorize_appcontainer_loopback_server(
    pipe: &NamedPipeServer,
    expected_pid: u32,
) -> Result<()> {
    let owner_sid = crate::identity::current_user_sid()?;
    let appcontainer_sid = crate::identity::process_appcontainer_sid(expected_pid)?;
    let sddl = HSTRING::from(format!(
        "D:P(A;;GA;;;SY)(A;;GA;;;{owner_sid})(A;;GA;;;{appcontainer_sid})"
    ));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: sddl remains live and the API returns one LocalAlloc-owned descriptor.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &sddl,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe AppContainer DACL creation failed",
        )
    })?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let mut present = BOOL(0);
    let mut defaulted = BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: descriptor is a valid self-relative descriptor and outputs are writable.
    unsafe { GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) }
        .map_err(|_| {
            Error::new(
                ErrorCode::PermissionDenied,
                "Loopback pipe AppContainer DACL lookup failed",
            )
        })?;
    if !present.as_bool() || dacl.is_null() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe AppContainer DACL is missing",
        ));
    }
    let raw = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    // SAFETY: raw is the live reserved named-pipe handle and dacl belongs to descriptor,
    // which remains live for the synchronous SetSecurityInfo call.
    let status = unsafe {
        SetSecurityInfo(
            raw,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        )
    };
    if status.0 != 0 {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe AppContainer DACL could not be applied",
        ));
    }
    Ok(())
}

pub fn create_appcontainer_loopback_server(
    path: &Path,
    expected_pid: u32,
    first_instance: bool,
) -> Result<NamedPipeServer> {
    let spelling = path.as_os_str().to_string_lossy();
    if !spelling.starts_with(r"\\.\pipe\semwright-loopback-") || spelling.len() > 256 {
        return Err(Error::invalid(
            "Invalid Semwright AppContainer loopback pipe path",
        ));
    }
    let owner_sid = crate::identity::current_user_sid()?;
    let appcontainer_sid = crate::identity::process_appcontainer_sid(expected_pid)?;
    let sddl: Vec<u16> =
        format!("D:P(A;;GA;;;SY)(A;;GA;;;{owner_sid})(A;;GA;;;{appcontainer_sid})")
            .encode_utf16()
            .chain(Some(0))
            .collect();
    let mut raw = std::ptr::null_mut();
    // SAFETY: input is NUL-terminated and the API writes one LocalAlloc-owned descriptor pointer.
    if unsafe {
        windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            windows_sys::Win32::Security::Authorization::SDDL_REVISION_1,
            &mut raw,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "AppContainer loopback pipe security descriptor creation failed",
        ));
    }
    struct LocalDescriptor(*mut std::ffi::c_void);
    impl Drop for LocalDescriptor {
        fn drop(&mut self) {
            // SAFETY: descriptor was allocated by ConvertStringSecurityDescriptor...
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.0);
            }
        }
    }
    let descriptor = LocalDescriptor(raw);
    let mut attrs = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut options = ServerOptions::new();
    options
        .pipe_mode(PipeMode::Byte)
        .reject_remote_clients(true)
        .max_instances(16)
        .first_pipe_instance(first_instance);
    // SAFETY: attrs and its security descriptor remain live for the synchronous create call.
    let server = unsafe {
        options.create_with_security_attributes_raw(
            path.as_os_str(),
            (&mut attrs as *mut windows_sys::Win32::Security::SECURITY_ATTRIBUTES).cast(),
        )
    }?;
    Ok(server)
}

pub fn validate_appcontainer_loopback_peer(
    pipe: &NamedPipeServer,
    expected_pid: u32,
) -> Result<()> {
    let raw = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    let mut pid = 0u32;
    let mut session = 0u32;
    // SAFETY: raw is a connected server pipe handle and outputs are live stack storage.
    unsafe { GetNamedPipeClientProcessId(raw, &mut pid) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe client PID unavailable",
        )
    })?;
    // SAFETY: raw is a connected server pipe handle and outputs are live stack storage.
    unsafe { GetNamedPipeClientSessionId(raw, &mut session) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe client session unavailable",
        )
    })?;
    if pid != expected_pid || session != crate::identity::current_session_id()? {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe client is not the expected sandbox child",
        ));
    }
    if crate::identity::process_user_sid_bytes(pid)? != crate::identity::current_user_sid_bytes()? {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Loopback pipe client user SID does not match the host owner",
        ));
    }
    // Re-read package identity after connection to defend against stale/reused process identity.
    let _ = crate::identity::process_appcontainer_sid(pid)?;
    Ok(())
}

pub fn open_tokio_client(path: &Path) -> Result<NamedPipeClient> {
    let spelling = path.as_os_str().to_string_lossy();
    if !spelling.starts_with(r"\\.\pipe\semwright-") || spelling.len() > 256 {
        return Err(Error::invalid("Invalid Semwright Named Pipe path"));
    }
    ClientOptions::new().open(path).map_err(Into::into)
}

pub fn validate_tokio_server_peer(pipe: &NamedPipeServer) -> Result<u32> {
    let owner = crate::identity::current_user_sid_bytes()?;
    let session = crate::identity::current_session_id()?;
    let raw = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    authenticate_same_user(raw, &owner, session)
}

pub fn validate_tokio_client_peer(pipe: &NamedPipeClient) -> Result<u32> {
    use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId};
    let raw = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle());
    let mut pid = 0u32;
    let mut session = 0u32;
    // SAFETY: raw is a connected client pipe handle; outputs are live stack storage.
    unsafe { GetNamedPipeServerProcessId(raw, &mut pid) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe server PID unavailable",
        )
    })?;
    // SAFETY: the named-pipe/token handle and SID/session storage are live for this synchronous Win32 call; impersonation is scoped by the revert guard where applicable.
    unsafe { GetNamedPipeServerSessionId(raw, &mut session) }.map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe server session unavailable",
        )
    })?;
    if pid == 0 || session != crate::identity::current_session_id()? {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe server is outside the intended user session",
        ));
    }
    if crate::identity::process_user_sid_bytes(pid)? != crate::identity::current_user_sid_bytes()? {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe server SID does not match current user",
        ));
    }
    Ok(pid)
}

const BROKER_HANDLE_ENV: &str = "SEMWRIGHT_BROKER_PROCESS_HANDLE";
static LAUNCHER_AUTHORITY: OnceLock<Option<Result<OwnedHandle>>> = OnceLock::new();
static SPAWNED_BROKER: Mutex<Option<OwnedHandle>> = Mutex::new(None);

/// Duplicate a process handle so later closure of the source, or environment
/// changes, cannot retarget the retained broker authority.
fn retain_process_handle(source: HANDLE) -> Result<OwnedHandle> {
    use windows::Win32::{
        Foundation::{DUPLICATE_HANDLE_OPTIONS, DuplicateHandle},
        Storage::FileSystem::SYNCHRONIZE,
        System::Threading::{GetCurrentProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    let mut duplicate = HANDLE::default();
    // SAFETY: GetCurrentProcess returns a pseudo-handle requiring no cleanup.
    let current = unsafe { GetCurrentProcess() };
    // SAFETY: current is a valid pseudo-handle; the source value is checked by
    // DuplicateHandle, and duplicate is writable output owned by this process.
    unsafe {
        DuplicateHandle(
            current,
            source,
            current,
            &mut duplicate,
            PROCESS_QUERY_LIMITED_INFORMATION.0 | SYNCHRONIZE.0,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Broker process authority could not be retained",
        )
    })?;
    // SAFETY: DuplicateHandle returned an owned, non-inheritable handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate.0) })
}

/// Authority handed over by a trusted launcher, if one was supplied. A present but
/// unusable value fails closed instead of falling back to the weaker check.
/// A handle value, or `None` for text that is not one (including text that is not Unicode).
/// Zero and the pseudo-handles for the current process and thread are never a broker.
fn broker_handle_value(text: &std::ffi::OsStr) -> Option<usize> {
    text.to_str()
        .and_then(|text| usize::from_str_radix(text, 16).ok())
        .filter(|value| *value != 0 && *value != usize::MAX && *value != usize::MAX - 1)
}

fn launcher_authority() -> Option<Result<&'static OwnedHandle>> {
    let state = LAUNCHER_AUTHORITY.get_or_init(|| {
        // Present but unreadable is invalid, not absent: only a missing variable may fall back
        // to the same-user check.
        let text = std::env::var_os(BROKER_HANDLE_ENV)?;
        let parsed = broker_handle_value(&text);
        Some(match parsed {
            Some(value) => retain_process_handle(HANDLE(value as *mut std::ffi::c_void)),
            None => Err(Error::new(
                ErrorCode::PermissionDenied,
                "Broker process handle is invalid",
            )),
        })
    });
    state.as_ref().map(|result| match result {
        Ok(handle) => Ok(handle),
        Err(error) => Err(error.clone()),
    })
}

/// Record the broker process this process just spawned, so later connections are
/// bound to that exact process while it lives.
pub fn retain_spawned_broker(process: RawHandle) -> Result<()> {
    let handle = retain_process_handle(HANDLE(process))?;
    live_broker_pid(&handle)?;
    let mut spawned = SPAWNED_BROKER.lock().map_err(|_| {
        Error::new(
            ErrorCode::BackendFailed,
            "Broker process authority state is unavailable",
        )
    })?;
    // A second autostart can spawn a broker that exits at once because the first still
    // serves the pipe. Keep the binding to the live broker instead of that process.
    if spawned
        .as_ref()
        .is_some_and(|retained| live_broker_pid(retained).is_ok())
    {
        return Ok(());
    }
    *spawned = Some(handle);
    Ok(())
}

fn require_retained_broker(pipe: &NamedPipeClient, authority: &OwnedHandle) -> Result<()> {
    let expected = live_broker_pid(authority)?;
    let peer = validate_tokio_client_peer(pipe)?;
    if peer != expected || live_broker_pid(authority)? != expected {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Named Pipe server is not the retained broker process",
        ));
    }
    Ok(())
}

fn live_broker_pid(authority: &OwnedHandle) -> Result<u32> {
    use windows::Win32::{
        Foundation::WAIT_TIMEOUT,
        System::Threading::{GetProcessId, WaitForSingleObject},
    };
    let handle = HANDLE(authority.as_raw_handle());
    // SAFETY: authority owns a live duplicated handle for this synchronous query.
    let pid = unsafe { GetProcessId(handle) };
    // SAFETY: authority owns a live duplicated handle with SYNCHRONIZE access.
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    if pid == 0 || wait != WAIT_TIMEOUT {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Broker process authority is invalid or no longer live",
        ));
    }
    Ok(pid)
}

/// Validate the broker behind a connected pipe.
///
/// A process handle from a trusted launcher, or from the broker this process
/// spawned, binds the connection to that exact process. Without either, the
/// server must run as the same user in the same session, which is the baseline
/// check. None of these establish the launcher's trust or protect against
/// process compromise.
pub fn validate_tokio_broker_peer(pipe: &NamedPipeClient) -> Result<()> {
    if let Some(authority) = launcher_authority() {
        return require_retained_broker(pipe, authority?);
    }
    let mut spawned = SPAWNED_BROKER.lock().map_err(|_| {
        Error::new(
            ErrorCode::BackendFailed,
            "Broker process authority state is unavailable",
        )
    })?;
    if let Some(authority) = spawned.as_ref() {
        if live_broker_pid(authority).is_ok() {
            return require_retained_broker(pipe, authority);
        }
        // The spawned broker has exited; its handle can no longer name the live
        // broker, so later connections use the baseline check.
        *spawned = None;
    }
    validate_tokio_client_peer(pipe).map(|_| ())
}

#[cfg(test)]
mod broker_authority_tests {
    use super::*;
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};

    #[test]
    fn broker_handle_text_that_is_not_unicode_is_not_a_handle() {
        let lone_surrogate = std::ffi::OsString::from_wide(&[0xD800]);
        assert_eq!(broker_handle_value(&lone_surrogate), None);
        assert_eq!(broker_handle_value(std::ffi::OsStr::new("0")), None);
        assert_eq!(
            broker_handle_value(std::ffi::OsStr::new("1a4")),
            Some(0x1a4)
        );
    }

    fn idle_process() -> std::process::Child {
        std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 60 127.0.0.1 >NUL"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    fn retained_pid() -> Option<u32> {
        SPAWNED_BROKER
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|handle| live_broker_pid(handle).ok())
    }

    #[test]
    fn a_live_retained_broker_is_not_replaced_by_a_later_spawn() {
        let mut first = idle_process();
        let mut second = idle_process();
        retain_spawned_broker(first.as_raw_handle()).unwrap();
        retain_spawned_broker(second.as_raw_handle()).unwrap();
        assert_eq!(retained_pid(), Some(first.id()));
        first.kill().unwrap();
        first.wait().unwrap();
        retain_spawned_broker(second.as_raw_handle()).unwrap();
        assert_eq!(retained_pid(), Some(second.id()));
        second.kill().unwrap();
        second.wait().unwrap();
    }
}
