#[cfg(target_arch = "aarch64")]
use crate::pe::IMAGE_FILE_MACHINE_AMD64;
use crate::{
    identity::{current_user_sid_bytes, sid_string},
    job::ProcessJob,
    pe::{
        PeArchitecture, architecture_file, require_native_architecture,
        require_sealed_tool_architecture,
    },
};
use async_trait::async_trait;
use semwright_platform_api::launch::{
    ExecutableVerifier, MaterializedMount, MaterializedTool, Mount, MountClass,
    SANDBOX_HOST_TOOL_CHILD_ENV, SANDBOX_HOST_TOOL_CWD_ENV, SANDBOX_HOST_TOOL_TYPED_ARGS_ENV,
    SANDBOX_MOUNTS_ENV, SANDBOX_TOOLS_ENV, SandboxChildControl, SandboxCpuAccounting,
    SandboxLauncher, SandboxProcess, SandboxSpec, SandboxStderrObserver, SandboxStderrTerminal,
    SealedToolSource, WindowsLpacCapability, WorkspaceMountBinding, decode_materialized_mounts,
    decode_materialized_tools, encode_materialized_mounts, encode_materialized_tools,
    resolve_host_tool_args,
};
use semwright_types::{Error, ErrorCode, Result, unique_id};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::File,
    io::Read,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path},
    sync::Arc,
};
use tokio::{fs::File as TokioFile, process::Command};
#[cfg(target_arch = "aarch64")]
use windows::Win32::System::Threading::{GetMachineTypeAttributes, UserEnabled};
use windows::Win32::{
    Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_ALL, GENERIC_READ,
        GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, HWND, LocalFree,
        TRUST_E_EXPLICIT_DISTRUST, TRUST_E_NOSIGNATURE, WAIT_OBJECT_0,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACCESS_DENIED_ACE, ACE_HEADER, ACE_REVISION, ACL, ACL_SIZE_INFORMATION,
        AclSizeInformation, AddAccessAllowedAceEx, AddAce,
        Authorization::{
            ConvertSidToStringSidW, DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS,
            GetNamedSecurityInfoW, GetSecurityInfo, NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS,
            SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
            TRUSTEE_IS_USER, TRUSTEE_W,
        },
        CONTAINER_INHERIT_ACE, CopySid, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
        DeriveCapabilitySidsFromName, EqualSid, FreeSid, GetAce, GetAclInformation, GetLengthSid,
        GetSecurityDescriptorControl, INHERIT_ONLY_ACE, INHERITED_ACE, InitializeAcl,
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile, GetAppContainerFolderPath,
        },
        LookupAccountSidW, NO_INHERITANCE, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
        SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
        SID_NAME_USE, SUB_CONTAINERS_AND_OBJECTS_INHERIT, WinBuiltinAdministratorsSid,
        WinCapabilityInternetClientSid, WinCreatorOwnerRightsSid, WinLocalSystemSid,
        WinTrust::{
            WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
            WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE,
            WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
            WinVerifyTrust,
        },
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_APPEND_DATA,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES,
        FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, GetFileInformationByHandle,
        OPEN_EXISTING, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        Com::CoTaskMemFree,
        Memory::{LPTR, LocalAlloc},
        Pipes::CreatePipe,
        SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE,
            ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_ALLOWED_OBJECT_ACE_TYPE,
            ACCESS_DENIED_ACE_TYPE, ACCESS_DENIED_CALLBACK_ACE_TYPE,
            ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_DENIED_OBJECT_ACE_TYPE,
            SE_GROUP_ENABLED,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
            DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
            GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            PROCESS_INFORMATION, ResumeThread, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES,
            STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
        WindowsProgramming::PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT,
    },
};
use windows::core::{BOOL, PCWSTR, PWSTR};

mod workspace_mount_binding;
use workspace_mount_binding::WindowsWorkspaceMountState;

const MAX_EXECUTABLE: u64 = 64 * 1024 * 1024;
// Secondary runtime tools (for example a pinned Node.js) are larger than driver
// executables; keep the same budget as the Linux and macOS Hosts.
const MAX_SEALED_TOOL_EXECUTABLE: u64 = 256 * 1024 * 1024;
const MAX_APPLICATION_EXECUTABLE: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AuthenticodeStatus {
    Trusted,
    Unsigned,
    ExplicitlyDistrusted,
    Untrusted(i32),
}

fn require_authenticode_policy(status: AuthenticodeStatus) -> Result<()> {
    match status {
        AuthenticodeStatus::Trusted | AuthenticodeStatus::Unsigned => Ok(()),
        AuthenticodeStatus::ExplicitlyDistrusted => Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows explicitly distrusts this executable signature or publisher",
        )),
        AuthenticodeStatus::Untrusted(code) => Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("Windows executable Authenticode verification failed ({code:#x})"),
        )),
    }
}

fn authenticode_status(file: &File, path: &Path) -> Result<AuthenticodeStatus> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if wide.len() > 32_768 {
        return Err(Error::invalid(
            "Windows executable path exceeds Authenticode budget",
        ));
    }
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut trust = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: all WINTRUST structures and the UTF-16 path remain live for the synchronous call.
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut policy,
            (&mut trust as *mut WINTRUST_DATA).cast(),
        )
    };
    trust.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closes state created by the immediately preceding verification call.
    let _ = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut policy,
            (&mut trust as *mut WINTRUST_DATA).cast(),
        )
    };
    Ok(if status == 0 {
        AuthenticodeStatus::Trusted
    } else if status == TRUST_E_EXPLICIT_DISTRUST.0 {
        AuthenticodeStatus::ExplicitlyDistrusted
    } else if status == TRUST_E_NOSIGNATURE.0 {
        AuthenticodeStatus::Unsigned
    } else {
        AuthenticodeStatus::Untrusted(status)
    })
}

fn info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut out = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the std File owns this live HANDLE and `out` is writable.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut out) }.map_err(
        |_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Windows file identity query failed",
            )
        },
    )?;
    Ok(out)
}

type FileIdentity = (u32, u32, u32);

fn file_identity(metadata: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
    (
        metadata.dwVolumeSerialNumber,
        metadata.nFileIndexHigh,
        metadata.nFileIndexLow,
    )
}

fn path_info_no_reparse(path: &Path) -> Result<BY_HANDLE_FILE_INFORMATION> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0);
    let file = options.open(path)?;
    info(&file)
}

fn require_single_link_regular(metadata: &BY_HANDLE_FILE_INFORMATION) -> Result<()> {
    if metadata.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || metadata.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
        || metadata.nNumberOfLinks != 1
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Windows sandbox mount files must be regular, non-reparse and single-linked",
        ));
    }
    Ok(())
}

fn same_identity(a: &BY_HANDLE_FILE_INFORMATION, b: &BY_HANDLE_FILE_INFORMATION) -> bool {
    a.dwVolumeSerialNumber == b.dwVolumeSerialNumber
        && a.nFileIndexHigh == b.nFileIndexHigh
        && a.nFileIndexLow == b.nFileIndexLow
}

struct SecurityDescriptor(PSECURITY_DESCRIPTOR);
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: GetSecurityInfo allocates this descriptor with LocalAlloc.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

fn well_known_sid(kind: windows::Win32::Security::WELL_KNOWN_SID_TYPE) -> Result<Vec<u8>> {
    let mut bytes = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = bytes.len() as u32;
    // SAFETY: writable buffer is SECURITY_MAX_SID_SIZE bytes; no domain SID is required.
    unsafe { CreateWellKnownSid(kind, None, Some(PSID(bytes.as_mut_ptr().cast())), &mut len) }
        .map_err(|_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Well-known Windows SID lookup failed",
            )
        })?;
    if len == 0 || len as usize > bytes.len() {
        return Err(Error::new(
            ErrorCode::BackendFailed,
            "Well-known Windows SID size was invalid",
        ));
    }
    bytes.truncate(len as usize);
    Ok(bytes)
}

fn free_derived_sid_array(array: *mut PSID, count: u32) {
    if array.is_null() {
        return;
    }
    // Capability derivation is expected to return a tiny list. Bound traversal defensively;
    // leaking an impossible oversized OS allocation is preferable to trusting an absurd count.
    let bounded = count.min(64) as usize;
    // SAFETY: DeriveCapabilitySidsFromName returns at least count LocalAlloc-owned SID
    // pointers followed by a LocalAlloc-owned pointer array on success.
    unsafe {
        for sid in std::slice::from_raw_parts(array, bounded) {
            if !sid.is_invalid() {
                let _ = LocalFree(Some(HLOCAL(sid.0)));
            }
        }
        let _ = LocalFree(Some(HLOCAL(array.cast())));
    }
}

fn named_capability_sid(name: &str) -> Result<Vec<u8>> {
    let wide = wide_null(OsStr::new(name))?;
    let mut group_sids: *mut PSID = std::ptr::null_mut();
    let mut group_count = 0u32;
    let mut capability_sids: *mut PSID = std::ptr::null_mut();
    let mut capability_count = 0u32;
    // SAFETY: all out-pointers reference live locals and wide is NUL-terminated.
    let derived = unsafe {
        DeriveCapabilitySidsFromName(
            PCWSTR(wide.as_ptr()),
            &mut group_sids,
            &mut group_count,
            &mut capability_sids,
            &mut capability_count,
        )
    };
    let result = match derived {
        Ok(()) if capability_count == 1 && !capability_sids.is_null() => {
            // SAFETY: the API reported exactly one capability SID.
            copy_sid_bytes(unsafe { *capability_sids })
        }
        Ok(()) => Err(Error::new(
            ErrorCode::SandboxDenied,
            format!("Windows capability {name} did not resolve to exactly one SID"),
        )),
        Err(_) => Err(Error::new(
            ErrorCode::SandboxDenied,
            format!("Windows capability {name} could not be resolved"),
        )),
    };
    free_derived_sid_array(group_sids, group_count);
    free_derived_sid_array(capability_sids, capability_count);
    result
}

fn sid_matches(sid: PSID, expected: &[u8]) -> bool {
    if sid.is_invalid() || expected.is_empty() {
        return false;
    }
    // SAFETY: sid belongs to the live security descriptor; expected is stable for this call.
    unsafe { EqualSid(sid, PSID(expected.as_ptr().cast_mut().cast())).is_ok() }
}

/// The bytes of a SID that belongs to a live security descriptor.
fn sid_bytes<'a>(sid: PSID) -> &'a [u8] {
    if sid.is_invalid() {
        return &[];
    }
    // SAFETY: the caller keeps the descriptor that owns this SID alive while it uses the bytes,
    // and GetLengthSid returns the length of that SID.
    unsafe { std::slice::from_raw_parts(sid.0.cast::<u8>(), GetLengthSid(sid) as usize) }
}

/// Whether a SID is the one Windows gives to a single installed app package, as in
/// `S-1-15-3-` and the seven numbers of the package. Some desktop apps add it to `AppData`.
///
/// It never lets another account in. For a contained app Windows grants only what the user may
/// do as well, and a packaged app outside a container already runs as the user. SIDs that many
/// apps share, such as all packages or a named capability, have another shape and do not count.
/// Neither do `S-1-15-2-` package SIDs, which Semwright gives to the drivers it contains.
fn is_one_app_package(sid: &[u8]) -> bool {
    const REVISION_COUNT_AND_AUTHORITY: [u8; 8] = [1, 8, 0, 0, 0, 0, 0, 15];
    const CAPABILITY: [u8; 4] = 3u32.to_le_bytes();
    sid.len() == 8 + 8 * 4 && sid[..8] == REVISION_COUNT_AND_AUTHORITY && sid[8..12] == CAPABILITY
}

/// The account or app a SID stands for, for the owner to recognise it.
fn principal_name(sid: PSID) -> String {
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut kind = SID_NAME_USE::default();
    // SAFETY: the SID is alive and both buffers are writable for the lengths passed.
    let found = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        )
    };
    let text = |buffer: &[u16], len: u32| {
        String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())])
    };
    match found {
        Ok(()) if domain_len == 0 => text(&name, name_len),
        Ok(()) => format!("{}\\{}", text(&domain, domain_len), text(&name, name_len)),
        Err(_) => sid_string(sid).unwrap_or_else(|_| "unknown".into()),
    }
}

fn untrusted_acl_restricted_mask(private_data: bool, directory: bool) -> u32 {
    // FILE_GENERIC_WRITE also contains READ_CONTROL and SYNCHRONIZE, which
    // occur in ordinary read-only ACEs. Check its write-specific bits instead.
    let mutation = FILE_WRITE_DATA.0
        | FILE_APPEND_DATA.0
        | FILE_WRITE_EA.0
        | FILE_WRITE_ATTRIBUTES.0
        | DELETE.0
        | WRITE_DAC.0
        | WRITE_OWNER.0
        | GENERIC_WRITE.0
        | GENERIC_ALL.0;
    let confidential = FILE_READ_DATA.0 | FILE_GENERIC_READ.0 | GENERIC_READ.0 | GENERIC_ALL.0;
    let mut restricted = if private_data {
        mutation | confidential
    } else {
        mutation
    };
    if directory {
        restricted |= FILE_DELETE_CHILD.0;
    }
    restricted
}

/// What only the owner may do with a file or folder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerOnly {
    /// Read and change it.
    Access,
    /// Change it. Others may read it, and one installed app package may change it too: see
    /// `is_one_app_package`.
    Change,
}

fn verify_trusted_file_acl(
    file: &File,
    kind: &str,
    owner_only: OwnerOnly,
    directory: bool,
) -> Result<()> {
    let private_data = owner_only == OwnerOnly::Access;
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // Use the already-open handle so path replacement cannot race the ACL/content checks.
    // SAFETY: the open file owns a valid handle for this call; all output pointers reference
    // live local variables and the returned security descriptor is released by RAII below.
    let status = unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            Some(&mut descriptor),
        )
    };
    if status.0 != 0 || descriptor.is_invalid() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("Windows {kind} security descriptor could not be verified"),
        ));
    }
    let _descriptor = SecurityDescriptor(descriptor);
    if owner.is_invalid() || dacl.is_null() {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("Windows {kind} must have an explicit trusted owner and DACL"),
        ));
    }

    let current = current_user_sid_bytes()?;
    let system = well_known_sid(WinLocalSystemSid)?;
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    let trusted = [&current[..], &system[..], &admins[..]];
    if !trusted.iter().any(|expected| sid_matches(owner, expected)) {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            format!("Windows {kind} owner is not the current user, SYSTEM or Administrators"),
        ));
    }
    // OWNER RIGHTS denotes the independently verified owner, not an arbitrary group.
    let owner_rights = if directory || private_data {
        Some(well_known_sid(WinCreatorOwnerRightsSid)?)
    } else {
        None
    };

    let mut acl_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: the DACL points into the live security descriptor retained by the RAII guard,
    // and acl_info is a correctly sized writable output buffer for AclSizeInformation.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            format!("Windows {kind} DACL is invalid"),
        )
    })?;
    if acl_info.AceCount > 4_096 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            format!("Windows {kind} DACL exceeds verification budget"),
        ));
    }

    let restricted = untrusted_acl_restricted_mask(private_data, directory);

    for index in 0..acl_info.AceCount {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: the DACL is retained by the security-descriptor guard, index is bounded
        // by AceCount, and raw is a valid writable out-pointer for the ACE address.
        unsafe { GetAce(dacl, index, &mut raw) }.map_err(|_| {
            Error::new(
                ErrorCode::PermissionDenied,
                format!("Windows {kind} DACL entry could not be inspected"),
            )
        })?;
        if raw.is_null() {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                format!("Windows {kind} DACL contains a null ACE"),
            ));
        }
        // SAFETY: GetAce returned storage owned by the live DACL/security descriptor.
        let header = unsafe { &*(raw.cast::<ACE_HEADER>()) };
        if directory && !private_data && u32::from(header.AceFlags) & INHERIT_ONLY_ACE.0 != 0 {
            continue;
        }
        let ace_type = header.AceType as u32;
        if matches!(
            ace_type,
            ACCESS_ALLOWED_ACE_TYPE
                | ACCESS_ALLOWED_OBJECT_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
        ) {
            if usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    format!("Windows {kind} DACL contains a malformed allow ACE"),
                ));
            }
            // Every allow ACE layout starts with ACE_HEADER followed by the access mask.
            // SAFETY: the common prefix size was checked above.
            let ace = unsafe { &*(raw.cast::<ACCESS_ALLOWED_ACE>()) };
            if ace.Mask & restricted == 0 {
                continue;
            }
            if ace_type != ACCESS_ALLOWED_ACE_TYPE {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    format!("Complex Windows {kind} restricted ACEs are fail-closed"),
                ));
            }
            let sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
            let trusted_owner_rights = owner_rights
                .as_ref()
                .is_some_and(|expected| sid_matches(sid, expected));
            let accepted_app =
                owner_only == OwnerOnly::Change && is_one_app_package(sid_bytes(sid));
            if !trusted.iter().any(|expected| sid_matches(sid, expected))
                && !trusted_owner_rights
                && !accepted_app
            {
                let mut message = format!(
                    "Windows {kind} DACL grants restricted rights to an untrusted principal"
                );
                if directory {
                    message.push_str(&format!(" ({})", principal_name(sid)));
                }
                return Err(Error::new(ErrorCode::PermissionDenied, message));
            }
            continue;
        }
        match ace_type {
            ACCESS_DENIED_ACE_TYPE
            | ACCESS_DENIED_OBJECT_ACE_TYPE
            | ACCESS_DENIED_CALLBACK_ACE_TYPE
            | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => {}
            _ => {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    format!("Unknown Windows {kind} DACL ACE type is fail-closed"),
                ));
            }
        }
    }
    Ok(())
}

fn verify_materialized_sealed_tool(path: &Path, digest: &str) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::invalid(
            "Materialized Windows sealed tool path must be absolute",
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let mut file = options.open(path)?;
    let before = info(&file)?;
    if before.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || before.nNumberOfLinks != 1
        || before.nFileSizeHigh != 0
        || before.nFileSizeLow as u64 > MAX_SEALED_TOOL_EXECUTABLE
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe materialized Windows sealed tool type, link count or size",
        ));
    }
    let mut bytes = Vec::with_capacity(before.nFileSizeLow as usize);
    file.by_ref()
        .take(MAX_SEALED_TOOL_EXECUTABLE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SEALED_TOOL_EXECUTABLE {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Materialized Windows sealed tool exceeds size budget",
        ));
    }
    let after = info(&file)?;
    if !same_identity(&before, &after)
        || before.nFileSizeHigh != after.nFileSizeHigh
        || before.nFileSizeLow != after.nFileSizeLow
        || before.ftLastWriteTime != after.ftLastWriteTime
    {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Materialized Windows sealed tool changed while being verified",
        ));
    }
    let expected = digest.trim().to_ascii_lowercase();
    if expected.len() != 64 || hex::encode(Sha256::digest(&bytes)) != expected {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Materialized Windows sealed tool digest mismatch",
        ));
    }
    require_sealed_tool_architecture(&bytes)?;
    require_authenticode_policy(authenticode_status(&file, path)?)?;
    Ok(())
}

/// Verify path, identity, ACL, link count and size without reading the contents, so
/// the size bound may exceed the in-memory read budget (for example a database).
pub fn verify_private_data_file(path: &Path, max_bytes: u64) -> Result<()> {
    read_verified_private_data_file(path, max_bytes, false, false).map(|_| ())
}

/// Verifies a private data file and returns its bytes, read through the same handle whose
/// owner, DACL, link count, size and identity were checked, so the path is opened only once.
pub fn read_private_data_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    read_verified_private_data_file(path, max_bytes, false, true)
}

fn read_verified_private_data_file(
    path: &Path,
    max_bytes: u64,
    allow_empty: bool,
    read_contents: bool,
) -> Result<Vec<u8>> {
    if (max_bytes == 0 && !allow_empty) || (read_contents && max_bytes > 16 * 1024 * 1024) {
        return Err(Error::invalid(
            "Windows private-file verification budget is invalid",
        ));
    }
    if !path.is_absolute() {
        return Err(Error::invalid(
            "Windows private data file path must be absolute",
        ));
    }
    let spelling = path.as_os_str().to_string_lossy().to_ascii_lowercase();
    if spelling.starts_with(r"\\") || spelling.starts_with(r"\\?\") || spelling.starts_with(r"\\.\")
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "UNC, extended and device private-data paths are not accepted",
        ));
    }

    let (validated_identity, is_directory) = match validate_mount_tree(path) {
        Ok(validated) => validated,
        Err(error) if error.code == ErrorCode::PolicyDenied => {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Unsafe Windows private data source path, type or link count",
            ));
        }
        Err(error) => return Err(error),
    };
    if is_directory {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows private data source must be a regular file",
        ));
    }

    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let mut file = options.open(path)?;
    let before = info(&file)?;
    if file_identity(&before) != validated_identity {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Windows private data source identity changed during validation",
        ));
    }
    verify_trusted_file_acl(&file, "private data file", OwnerOnly::Access, false)?;
    let size = (u64::from(before.nFileSizeHigh) << 32) | u64::from(before.nFileSizeLow);
    if before.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || before.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
        || before.nNumberOfLinks != 1
        || (size == 0 && !allow_empty)
        || size > max_bytes
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe Windows private data file type, link count or size",
        ));
    }
    if !read_contents {
        return Ok(Vec::new());
    }

    let mut bytes = Vec::with_capacity(size as usize);
    file.by_ref().take(max_bytes + 1).read_to_end(&mut bytes)?;
    if (bytes.is_empty() && !allow_empty) || bytes.len() as u64 > max_bytes {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows private data file exceeds verification budget",
        ));
    }
    let after = info(&file)?;
    if !same_identity(&before, &after)
        || before.nFileSizeHigh != after.nFileSizeHigh
        || before.nFileSizeLow != after.nFileSizeLow
        || before.ftLastWriteTime != after.ftLastWriteTime
    {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Windows private data file changed while it was being verified",
        ));
    }
    Ok(bytes)
}

/// Read owner-controlled data from the same handle whose identity and ACL were verified.
/// The selected parent and its ancestors remain retained for the duration of the read.
pub fn read_owner_private_data_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let parent = path
        .parent()
        .ok_or_else(|| Error::invalid("Owner data file requires a parent directory"))?;
    let _guard = retain_private_setup_directory(parent)?;
    read_verified_private_data_file(&path, max_bytes, true, true)
}

/// Say which folder a check refused and what to choose instead. This is for the owner's command
/// line and the daemon's start; a caller that answers a client must replace the message, because
/// it holds a local path.
fn refused_folder(reason: &str, folder: &Path) -> String {
    format!(
        "{reason}: \"{}\". Remove that access in the folder's Properties, under Security, or choose a folder that other accounts cannot read or change, such as a new one directly in your user folder",
        folder.display()
    )
}

/// Retain the selected setup directory and its ancestors while setup writes.
/// Existing ACLs are verified rather than modified.
pub struct PrivateSetupDirectory {
    _directories: Vec<File>,
}

pub fn retain_private_setup_directory(path: &Path) -> Result<PrivateSetupDirectory> {
    retain_setup_directory(path, OwnerOnly::Access)
}

/// How much `close_own_directory` goes through. Semwright's settings hold a few files.
const MAX_OWN_ENTRIES: usize = 1_024;
const MAX_OWN_DEPTH: usize = 8;

/// Close Semwright's own settings folder, and what is in it, to everyone but the owner.
///
/// It is created with the access of `AppData`, which other programs extend: a sandbox group that
/// may read, or an app package. Only what no other account could have changed is closed, so this
/// never makes someone else's settings look like the owner's. Never use it on a folder that the
/// owner selected.
///
/// Everything is checked before anything changes, and it changes through the handles that were
/// checked. The folder goes last, so a start that stops halfway is repeated by the next one.
pub(crate) fn close_own_directory(path: &Path) -> Result<()> {
    let is_closed = |folder: &File| {
        verify_trusted_file_acl(folder, "settings folder", OwnerOnly::Access, true).is_ok()
    };
    if is_closed(&open_folder(path, FILE_GENERIC_READ.0)?) {
        return Ok(());
    }
    let _above = retain_setup_directory(path, OwnerOnly::Change)?;
    let folder = open_folder(path, (FILE_GENERIC_READ | WRITE_DAC).0)?;
    if !check_own_entry(&folder)? {
        return Err(Error::invalid("The settings folder is not a folder"));
    }
    let mut entries = Vec::new();
    hold_own_entries(&folder, path, MAX_OWN_DEPTH, &mut entries)?;
    for (entry, directory) in &entries {
        crate::paths::close_to_others(entry, *directory)?;
    }
    crate::paths::close_to_others(&folder, true)
}

fn open_folder(path: &Path, access: u32) -> Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options
        .access_mode(access)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0);
    Ok(options.open(path)?)
}

/// Whether an entry of the settings folder is a folder. Fails if it is a link, or if another
/// account could have changed it.
fn check_own_entry(entry: &File) -> Result<bool> {
    let found = info(entry)?;
    let directory = found.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    if found.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (!directory && found.nNumberOfLinks != 1)
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "The settings folder holds a link, which cannot be closed to other accounts",
        ));
    }
    verify_trusted_file_acl(entry, "settings", OwnerOnly::Change, directory)?;
    Ok(directory)
}

/// Check what is inside `folder` and keep it open, each folder after its own entries.
///
/// `path` only gives the names. Each entry is opened from the handle of its folder, so a folder
/// that turns into a link meanwhile leads nowhere else.
fn hold_own_entries(
    folder: &File,
    path: &Path,
    depth: usize,
    held: &mut Vec<(File, bool)>,
) -> Result<()> {
    for entry in std::fs::read_dir(path)? {
        let path = entry?.path();
        if depth == 0 || held.len() == MAX_OWN_ENTRIES {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "The settings folder holds too much to close it to other accounts",
            ));
        }
        let (file, directory) =
            crate::filesystem::open_entry_for_acl(folder, path.file_name().unwrap_or_default())
                .and_then(|file| check_own_entry(&file).map(|directory| (file, directory)))
                .map_err(|mut error| {
                    error.message = format!("{}: \"{}\"", error.message, path.display());
                    error
                })?;
        if directory {
            hold_own_entries(&file, &path, depth - 1, held)?;
        }
        held.push((file, directory));
    }
    Ok(())
}

fn retain_setup_directory(path: &Path, selected: OwnerOnly) -> Result<PrivateSetupDirectory> {
    crate::paths::validate_private_data_directory(path)?;
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    let count = ancestors.len();
    let mut retained = Vec::with_capacity(count);
    for (index, ancestor) in ancestors.into_iter().enumerate() {
        let mut options = std::fs::OpenOptions::new();
        options
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0);
        let file = options.open(ancestor).map_err(|_| {
            Error::new(
                ErrorCode::PermissionDenied,
                refused_folder(
                    "Setup directory ancestry could not be safely retained",
                    ancestor,
                ),
            )
        })?;
        let metadata = info(&file)?;
        if metadata.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || metadata.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0
        {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                refused_folder(
                    "Setup directory ancestry must be non-reparse directories",
                    ancestor,
                ),
            ));
        }
        // The volume anchor is retained against deletion/rename; its owner and
        // DACL belong to the system rather than to the selected setup folder.
        if index != 0 {
            let owner_only = if index + 1 == count {
                selected
            } else {
                OwnerOnly::Change
            };
            verify_trusted_file_acl(&file, "setup directory", owner_only, true).map_err(
                |mut error| {
                    error.message = refused_folder(&error.message, ancestor);
                    error
                },
            )?;
        }
        retained.push(file);
    }
    Ok(PrivateSetupDirectory {
        _directories: retained,
    })
}

fn verify_windows_executable(
    path: &Path,
    digest: &str,
    sealed_tool: bool,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(Error::invalid(
            "Pinned Windows executable path must be absolute",
        ));
    }
    let spelling = path.as_os_str().to_string_lossy().to_ascii_lowercase();
    if spelling.starts_with(r"\\") || spelling.starts_with(r"\\?\") || spelling.starts_with(r"\\.\")
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "UNC, extended and device executable paths are not accepted",
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    let mut file = options.open(path)?;
    let before = info(&file)?;
    verify_trusted_file_acl(&file, "executable", OwnerOnly::Change, false)?;
    if before.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || before.nNumberOfLinks != 1
        || before.nFileSizeHigh != 0
        || before.nFileSizeLow as u64 > max_bytes
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Unsafe Windows executable type, link count or size",
        ));
    }
    let mut bytes = Vec::with_capacity(before.nFileSizeLow as usize);
    file.by_ref().take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows executable exceeds size budget",
        ));
    }
    let after = info(&file)?;
    if !same_identity(&before, &after)
        || before.nFileSizeHigh != after.nFileSizeHigh
        || before.nFileSizeLow != after.nFileSizeLow
        || before.ftLastWriteTime != after.ftLastWriteTime
    {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Windows executable changed while it was being verified",
        ));
    }
    let expected = digest.trim().to_ascii_lowercase();
    if expected.len() != 64 || hex::encode(Sha256::digest(&bytes)) != expected {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Executable digest mismatch",
        ));
    }
    if sealed_tool {
        require_sealed_tool_architecture(&bytes)?;
    } else {
        require_native_architecture(&bytes)?;
    }
    require_authenticode_policy(authenticode_status(&file, path)?)?;
    Ok(bytes)
}

pub fn verify_sealed_tool_executable(path: &Path, digest: &str) -> Result<Vec<u8>> {
    verify_windows_executable(path, digest, true, MAX_SEALED_TOOL_EXECUTABLE)
}

pub fn verify_application_executable(path: &Path, digest: &str) -> Result<()> {
    verify_windows_executable(path, digest, false, MAX_APPLICATION_EXECUTABLE).map(|_| ())
}

pub struct WindowsVerifier;
impl ExecutableVerifier for WindowsVerifier {
    fn verify(&self, path: &Path, digest: &str) -> Result<Vec<u8>> {
        verify_windows_executable(path, digest, false, MAX_EXECUTABLE)
    }
}

struct NativeHandle(HANDLE);
// SAFETY: kernel HANDLE values are process-wide. This wrapper owns one handle and closes it once.
unsafe impl Send for NativeHandle {}

impl NativeHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }

    fn into_owned_handle(mut self) -> OwnedHandle {
        let raw = self.0.0;
        self.0 = HANDLE::default();
        // SAFETY: ownership of this live HANDLE transfers to the standard owned guard.
        unsafe { OwnedHandle::from_raw_handle(raw) }
    }

    fn into_file(mut self) -> File {
        let raw = self.0.0;
        self.0 = HANDLE::default();
        // SAFETY: ownership of the live HANDLE moves from this guard to std::fs::File.
        unsafe { File::from_raw_handle(raw) }
    }
}

impl Drop for NativeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: this guard exclusively owns the HANDLE.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct ProcAttributes {
    _storage: Vec<usize>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl ProcAttributes {
    fn new(count: u32) -> Result<Self> {
        let mut bytes = 0usize;
        // SAFETY: a null attribute-list pointer is the documented sizing probe; bytes is a
        // valid writable SIZE_T out-parameter and no attribute storage is dereferenced.
        let _ = unsafe { InitializeProcThreadAttributeList(None, count, None, &mut bytes) };
        if bytes == 0 {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows process attribute sizing failed",
            ));
        }
        let word = std::mem::size_of::<usize>();
        let mut storage = vec![0usize; bytes.div_ceil(word)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        // SAFETY: storage is aligned, writable, and lives for the attribute-list lifetime.
        unsafe { InitializeProcThreadAttributeList(Some(list), count, None, &mut bytes) }.map_err(
            |_| {
                Error::new(
                    ErrorCode::SandboxDenied,
                    "Windows process attribute initialization failed",
                )
            },
        )?;
        Ok(Self {
            _storage: storage,
            list,
        })
    }

    fn set_value<T>(&mut self, attribute: u32, value: &T) -> Result<()> {
        // SAFETY: value remains live until CreateProcessW returns and its exact size is supplied.
        unsafe {
            UpdateProcThreadAttribute(
                LPPROC_THREAD_ATTRIBUTE_LIST(self.list.0),
                0,
                attribute as usize,
                Some((value as *const T).cast()),
                std::mem::size_of::<T>(),
                None,
                None,
            )
        }
        .map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows process attribute could not be applied",
            )
        })
    }

    fn set_slice<T>(&mut self, attribute: u32, values: &[T]) -> Result<()> {
        // SAFETY: values remains live until CreateProcessW returns and its byte length is exact.
        unsafe {
            UpdateProcThreadAttribute(
                LPPROC_THREAD_ATTRIBUTE_LIST(self.list.0),
                0,
                attribute as usize,
                Some(values.as_ptr().cast()),
                std::mem::size_of_val(values),
                None,
                None,
            )
        }
        .map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows process handle allowlist could not be applied",
            )
        })
    }
}

impl Drop for ProcAttributes {
    fn drop(&mut self) {
        if !self.list.is_invalid() {
            // SAFETY: the initialized list points into _storage, which is still live here.
            unsafe { DeleteProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST(self.list.0)) };
        }
    }
}

fn pwstr_to_string_bounded(value: PWSTR, max_units: usize) -> Result<String> {
    if value.0.is_null() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer returned a null path",
        ));
    }
    let mut len = 0usize;
    // SAFETY: caller supplies a Windows-owned NUL-terminated string. Reads are capped.
    unsafe {
        while len < max_units && *value.0.add(len) != 0 {
            len += 1;
        }
        if len == max_units {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Windows AppContainer path exceeds budget",
            ));
        }
        String::from_utf16(std::slice::from_raw_parts(value.0, len))
            .map_err(|_| Error::invalid("Windows AppContainer path is not valid UTF-16"))
    }
}

/// The user's Local folder above an AppContainer folder `<Local>\Packages\<moniker>\AC`;
/// any other shape is returned unchanged.
fn user_local_app_data(container_folder: &str) -> String {
    let folder = Path::new(container_folder);
    let local = folder
        .file_name()
        .filter(|name| name.eq_ignore_ascii_case("AC"))
        .and_then(|_| folder.parent())
        .and_then(Path::parent)
        .filter(|packages| {
            packages
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("Packages"))
        })
        .and_then(Path::parent);
    local.map_or_else(
        || container_folder.to_owned(),
        |local| local.to_string_lossy().into_owned(),
    )
}

fn appcontainer_folder(sid: PSID) -> Result<String> {
    let mut sid_text = PWSTR::null();
    // SAFETY: sid is returned by CreateAppContainerProfile and sid_text is a writable out-pointer.
    unsafe { ConvertSidToStringSidW(sid, &mut sid_text) }.map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer SID string conversion failed",
        )
    })?;
    // SAFETY: sid_text is a NUL-terminated string allocated by LocalAlloc.
    let folder = unsafe { GetAppContainerFolderPath(PCWSTR(sid_text.0)) };
    // SAFETY: ConvertSidToStringSidW allocated sid_text with LocalAlloc.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sid_text.0.cast())));
    }
    let folder = folder.map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer local profile path lookup failed",
        )
    })?;
    let result = pwstr_to_string_bounded(folder, 32_767);
    // SAFETY: GetAppContainerFolderPath returns memory that must be released with CoTaskMemFree.
    unsafe {
        CoTaskMemFree(Some(folder.0.cast()));
    }
    result
}

fn copy_sid_bytes(sid: PSID) -> Result<Vec<u8>> {
    if sid.is_invalid() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer SID is invalid",
        ));
    }
    // SAFETY: sid points to a live SID returned by the AppContainer APIs.
    let len = unsafe { GetLengthSid(sid) };
    if len == 0 || len > SECURITY_MAX_SID_SIZE {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer SID length is invalid",
        ));
    }
    let mut bytes = vec![0u8; len as usize];
    // SAFETY: destination is exactly len bytes and source remains live for the call.
    unsafe { CopySid(len, PSID(bytes.as_mut_ptr().cast()), sid) }.map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer SID copy failed",
        )
    })?;
    Ok(bytes)
}

struct LocalAcl(*mut ACL);
impl Drop for LocalAcl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this ACL comes from LocalAlloc, directly or through SetEntriesInAclW.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.cast())));
            }
        }
    }
}

fn named_dacl(path: &[u16]) -> Result<(*mut ACL, SecurityDescriptor)> {
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: path is NUL-terminated and all out-pointers reference live locals.
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
    };
    if status.0 != 0 || descriptor.is_invalid() || dacl.is_null() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount DACL could not be read",
        ));
    }
    Ok((dacl, SecurityDescriptor(descriptor)))
}

fn explicit_sid_grant(
    sid: PSID,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(sid.0.cast()),
        },
    }
}

fn protected_profile_acl_matches(
    path: &[u16],
    app_sid: PSID,
    permissions: u32,
    forbidden_permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<bool> {
    let (dacl, descriptor) = named_dacl(path)?;
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: descriptor is live for this call and both outputs are writable locals.
    unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) }.map_err(
        |_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows sealed-tool protected DACL state could not be read",
            )
        },
    )?;
    if control & SE_DACL_PROTECTED.0 == 0 {
        return Ok(false);
    }

    let current = current_user_sid_bytes()?;
    let system = well_known_sid(WinLocalSystemSid)?;
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    let mut acl_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl belongs to the live descriptor guard and acl_info is a sized output buffer.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool protected DACL is invalid",
        )
    })?;
    if acl_info.AceCount > 16 {
        return Ok(false);
    }

    let inheritance_mask = SUB_CONTAINERS_AND_OBJECTS_INHERIT.0;
    let mut app_seen = false;
    for index in 0..acl_info.AceCount {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index is bounded by AceCount and raw is a writable ACE out-pointer.
        unsafe { GetAce(dacl, index, &mut raw) }.map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows sealed-tool protected DACL entry could not be inspected",
            )
        })?;
        if raw.is_null() {
            return Ok(false);
        }
        // SAFETY: GetAce returned storage owned by the live DACL/security descriptor.
        let header = unsafe { &*(raw.cast::<ACE_HEADER>()) };
        if header.AceType as u32 != ACCESS_ALLOWED_ACE_TYPE
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            return Ok(false);
        }
        // SAFETY: a simple access-allowed ACE is at least ACCESS_ALLOWED_ACE bytes.
        let ace = unsafe { &*(raw.cast::<ACCESS_ALLOWED_ACE>()) };
        let sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
        // SAFETY: both SIDs are live for this comparison.
        if unsafe { EqualSid(sid, app_sid).is_ok() } {
            if ace.Mask & permissions != permissions
                || ace.Mask & forbidden_permissions != 0
                || u32::from(header.AceFlags) & inheritance_mask != inheritance.0
            {
                return Ok(false);
            }
            app_seen = true;
            continue;
        }
        if sid_matches(sid, &current) || sid_matches(sid, &system) || sid_matches(sid, &admins) {
            continue;
        }
        return Ok(false);
    }
    Ok(app_seen)
}

fn set_protected_profile_acl(
    path: &[u16],
    app_sid: PSID,
    permissions: u32,
    forbidden_permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<()> {
    let current = current_user_sid_bytes()?;
    let system = well_known_sid(WinLocalSystemSid)?;
    let admins = well_known_sid(WinBuiltinAdministratorsSid)?;
    let entries = [
        explicit_sid_grant(
            PSID(current.as_ptr().cast_mut().cast()),
            GENERIC_ALL.0,
            NO_INHERITANCE,
        ),
        explicit_sid_grant(
            PSID(system.as_ptr().cast_mut().cast()),
            GENERIC_ALL.0,
            NO_INHERITANCE,
        ),
        explicit_sid_grant(
            PSID(admins.as_ptr().cast_mut().cast()),
            GENERIC_ALL.0,
            NO_INHERITANCE,
        ),
        explicit_sid_grant(app_sid, permissions, inheritance),
    ];
    let mut updated: *mut ACL = std::ptr::null_mut();
    // SAFETY: all SID buffers and entries remain live through this synchronous call.
    let status = unsafe { SetEntriesInAclW(Some(&entries), None, &mut updated) };
    if status.0 != 0 || updated.is_null() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool protected DACL could not be constructed",
        ));
    }
    let updated = LocalAcl(updated);
    // SAFETY: path is NUL-terminated and updated contains a valid ACL allocated above.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(updated.0),
            None,
        )
    };
    if status.0 != 0 {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool protected DACL could not be applied",
        ));
    }
    if !protected_profile_acl_matches(
        path,
        app_sid,
        permissions,
        forbidden_permissions,
        inheritance,
    )? {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool protected DACL verification failed",
        ));
    }
    Ok(())
}

fn dacl_has_sid(path: &[u16], sid: PSID) -> Result<bool> {
    let (dacl, _descriptor) = named_dacl(path)?;
    let mut acl_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl belongs to the live descriptor guard and acl_info is a sized output buffer.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount DACL is invalid",
        )
    })?;
    if acl_info.AceCount > 4_096 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows sandbox mount DACL exceeds verification budget",
        ));
    }
    for index in 0..acl_info.AceCount {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index is bounded by AceCount and raw is a writable ACE out-pointer.
        unsafe { GetAce(dacl, index, &mut raw) }.map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL entry could not be inspected",
            )
        })?;
        if raw.is_null() {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL contains a null ACE",
            ));
        }
        // SAFETY: GetAce returned storage owned by the live DACL/security descriptor.
        let header = unsafe { &*(raw.cast::<ACE_HEADER>()) };
        let ace_sid = match u32::from(header.AceType) {
            ACCESS_ALLOWED_ACE_TYPE
                if usize::from(header.AceSize) >= std::mem::size_of::<ACCESS_ALLOWED_ACE>() =>
            {
                // SAFETY: this live simple ACE includes the ACCESS_ALLOWED_ACE fields.
                let ace = unsafe { &*(raw.cast::<ACCESS_ALLOWED_ACE>()) };
                PSID((&ace.SidStart as *const u32).cast_mut().cast())
            }
            ACCESS_DENIED_ACE_TYPE
                if usize::from(header.AceSize) >= std::mem::size_of::<ACCESS_DENIED_ACE>() =>
            {
                // SAFETY: this live simple ACE includes the ACCESS_DENIED_ACE fields.
                let ace = unsafe { &*(raw.cast::<ACCESS_DENIED_ACE>()) };
                PSID((&ace.SidStart as *const u32).cast_mut().cast())
            }
            _ => continue,
        };
        // SAFETY: both SIDs are live for this comparison.
        if unsafe { EqualSid(ace_sid, sid).is_ok() } {
            return Ok(true);
        }
    }
    Ok(false)
}

fn dacl_has_grant(
    path: &[u16],
    sid: PSID,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<bool> {
    let (dacl, _descriptor) = named_dacl(path)?;
    let mut acl_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl belongs to the live descriptor guard and acl_info is a sized output buffer.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount DACL is invalid",
        )
    })?;
    if acl_info.AceCount > 4_096 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows sandbox mount DACL exceeds verification budget",
        ));
    }
    let inheritance_mask = SUB_CONTAINERS_AND_OBJECTS_INHERIT.0;
    for index in 0..acl_info.AceCount {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index is bounded by AceCount and raw is a writable ACE out-pointer.
        unsafe { GetAce(dacl, index, &mut raw) }.map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL entry could not be inspected",
            )
        })?;
        if raw.is_null() {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL contains a null ACE",
            ));
        }
        // SAFETY: GetAce returned storage owned by the live DACL/security descriptor.
        let header = unsafe { &*(raw.cast::<ACE_HEADER>()) };
        if header.AceType as u32 != ACCESS_ALLOWED_ACE_TYPE
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>()
        {
            continue;
        }
        // SAFETY: a simple access-allowed ACE is at least ACCESS_ALLOWED_ACE bytes.
        let ace = unsafe { &*(raw.cast::<ACCESS_ALLOWED_ACE>()) };
        let ace_sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
        // SAFETY: both SIDs are live for this comparison.
        if unsafe { EqualSid(ace_sid, sid).is_ok() }
            && ace.Mask & permissions == permissions
            && u32::from(header.AceFlags) & inheritance_mask == inheritance.0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn dacl_has_deny(
    path: &[u16],
    sid: PSID,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<bool> {
    let (dacl, _descriptor) = named_dacl(path)?;
    let mut acl_info = ACL_SIZE_INFORMATION::default();
    // SAFETY: dacl belongs to the live descriptor guard and acl_info is a sized output buffer.
    unsafe {
        GetAclInformation(
            dacl,
            (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount DACL is invalid",
        )
    })?;
    if acl_info.AceCount > 4_096 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows sandbox mount DACL exceeds verification budget",
        ));
    }
    let inheritance_mask = SUB_CONTAINERS_AND_OBJECTS_INHERIT.0;
    for index in 0..acl_info.AceCount {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: index is bounded by AceCount and raw is a writable ACE out-pointer.
        unsafe { GetAce(dacl, index, &mut raw) }.map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL entry could not be inspected",
            )
        })?;
        if raw.is_null() {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount DACL contains a null ACE",
            ));
        }
        // SAFETY: GetAce returned storage owned by the live DACL/security descriptor.
        let header = unsafe { &*(raw.cast::<ACE_HEADER>()) };
        if header.AceType as u32 != ACCESS_DENIED_ACE_TYPE
            || usize::from(header.AceSize) < std::mem::size_of::<ACCESS_DENIED_ACE>()
        {
            continue;
        }
        // SAFETY: a simple access-denied ACE is at least ACCESS_DENIED_ACE bytes.
        let ace = unsafe { &*(raw.cast::<ACCESS_DENIED_ACE>()) };
        let ace_sid = PSID((&ace.SidStart as *const u32).cast_mut().cast());
        // SAFETY: both SIDs are live for this comparison.
        if unsafe { EqualSid(ace_sid, sid).is_ok() }
            && ace.Mask & permissions == permissions
            && u32::from(header.AceFlags) & inheritance_mask == inheritance.0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn revoke_mount_sid(path: &[u16], sid: PSID) -> Result<()> {
    let (dacl, _descriptor) = named_dacl(path)?;
    // REVOKE_ACCESS removes ALLOW, not DENY. Replace this SID's entries with a
    // zero-rights ALLOW in a private ACL, then remove that entry in another private
    // ACL. Apply only the final ACL, preserving other trustees and their flags.
    // No intermediate DACL without the original DENY is exposed on the object.
    let replaced = mount_acl_with_ace(dacl, sid, SET_ACCESS, 0, NO_INHERITANCE)?;
    let removed = mount_acl_with_ace(replaced.0, sid, REVOKE_ACCESS, 0, NO_INHERITANCE)?;
    apply_mount_acl(path, &removed)?;
    if dacl_has_sid(path, sid)? {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount SID revocation could not be proven",
        ));
    }
    Ok(())
}

fn set_mount_ace(
    path: &[u16],
    sid: PSID,
    access_mode: windows::Win32::Security::Authorization::ACCESS_MODE,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<()> {
    let (dacl, _descriptor) = named_dacl(path)?;
    let updated = mount_acl_with_ace(dacl, sid, access_mode, permissions, inheritance)?;
    apply_mount_acl(path, &updated)
}

fn mount_acl_with_ace(
    dacl: *mut ACL,
    sid: PSID,
    access_mode: windows::Win32::Security::Authorization::ACCESS_MODE,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<LocalAcl> {
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: permissions,
        grfAccessMode: access_mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(sid.0.cast()),
        },
    };
    let mut updated: *mut ACL = std::ptr::null_mut();
    // SAFETY: entry, dacl and updated out-pointer remain live for this synchronous call.
    let status =
        unsafe { SetEntriesInAclW(Some(std::slice::from_ref(&entry)), Some(dacl), &mut updated) };
    if status.0 != 0 || updated.is_null() {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount ACE could not be constructed",
        ));
    }
    Ok(LocalAcl(updated))
}

/// Whether a grant also lets its folders be entered. Windows needs the traverse right to make a
/// folder the current directory, and that bit means execute on a file, so it cannot be part of the
/// entry that files inherit.
fn grants_folder_traverse(
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> bool {
    inheritance == SUB_CONTAINERS_AND_OBJECTS_INHERIT && permissions & FILE_TRAVERSE.0 == 0
}

/// Allow the requested rights and, for a folder mount without execute, add a second entry that only
/// folders inherit and that holds only the traverse right.
fn set_mount_allow(
    path: &[u16],
    sid: PSID,
    permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
) -> Result<()> {
    let (dacl, _descriptor) = named_dacl(path)?;
    let mut updated = mount_acl_with_ace(dacl, sid, GRANT_ACCESS, permissions, inheritance)?;
    if grants_folder_traverse(permissions, inheritance) {
        updated = acl_with_folder_traverse(&updated, sid)?;
    }
    apply_mount_acl(path, &updated)
}

/// Copy `source` and add the traverse entry directly after the explicit allow entry of `sid`.
/// `SetEntriesInAclW` could fold both entries of one trustee into a single wider one.
fn acl_with_folder_traverse(source: &LocalAcl, sid: PSID) -> Result<LocalAcl> {
    let failed = || {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox folder traverse ACE could not be constructed",
        )
    };
    // SAFETY: source owns a valid ACL, sid is live, and every copied entry comes from GetAce on
    // that ACL. The new allocation is sized for all of them plus one simple allow entry, and
    // LocalAcl releases it on every path.
    unsafe {
        let mut info = ACL_SIZE_INFORMATION::default();
        GetAclInformation(
            source.0,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
        .map_err(|_| failed())?;
        let entry_bytes =
            std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart) as u32 + GetLengthSid(sid);
        let bytes = info
            .AclBytesInUse
            .checked_add(entry_bytes)
            .ok_or_else(failed)?;
        let revision = ACE_REVISION(u32::from((*source.0).AclRevision));
        let updated = LocalAcl(
            LocalAlloc(LPTR, bytes as usize)
                .map_err(|_| failed())?
                .0
                .cast::<ACL>(),
        );
        InitializeAcl(updated.0, bytes, revision).map_err(|_| failed())?;
        let mut added = false;
        for index in 0..info.AceCount {
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            GetAce(source.0, index, &mut raw).map_err(|_| failed())?;
            let header = &*raw.cast::<ACE_HEADER>();
            AddAce(
                updated.0,
                revision,
                u32::MAX,
                raw,
                u32::from(header.AceSize),
            )
            .map_err(|_| failed())?;
            if added
                || u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                || u32::from(header.AceFlags) & INHERITED_ACE.0 != 0
            {
                continue;
            }
            let entry = &*raw.cast::<ACCESS_ALLOWED_ACE>();
            let entry_sid = PSID((&entry.SidStart as *const u32).cast_mut().cast());
            if EqualSid(entry_sid, sid).is_ok() {
                AddAccessAllowedAceEx(
                    updated.0,
                    revision,
                    CONTAINER_INHERIT_ACE,
                    FILE_TRAVERSE.0,
                    sid,
                )
                .map_err(|_| failed())?;
                added = true;
            }
        }
        if added { Ok(updated) } else { Err(failed()) }
    }
}

fn apply_mount_acl(path: &[u16], updated: &LocalAcl) -> Result<()> {
    // SAFETY: path is NUL-terminated and updated owns a valid ACL.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(updated.0),
            None,
        )
    };
    if status.0 != 0 {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox mount ACE could not be applied",
        ));
    }
    Ok(())
}

const WINDOWS_MOUNT_MAX_ENTRIES: usize = 50_000;
const WINDOWS_MOUNT_MAX_DEPTH: usize = 128;

fn validate_mount_tree(root: &Path) -> Result<(FileIdentity, bool)> {
    if root
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Windows sandbox mount paths may not contain dot or parent components",
        ));
    }

    // Validate every existing ancestor by HANDLE so an intermediate junction/symlink cannot
    // redirect the mount outside the owner-granted tree. DOS/8.3 spellings are allowed when
    // they resolve through a non-reparse ancestor chain.
    for ancestor in root.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        let metadata = path_info_no_reparse(ancestor)?;
        if metadata.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Windows sandbox mount paths may not traverse reparse-point ancestors",
            ));
        }
    }

    let root_metadata = path_info_no_reparse(root)?;
    let identity = file_identity(&root_metadata);
    if root_metadata.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Windows sandbox mount roots may not be reparse points",
        ));
    }
    let root_is_dir = root_metadata.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    if !root_is_dir {
        require_single_link_regular(&root_metadata)?;
        return Ok((identity, false));
    }

    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut entries = 0usize;
    while let Some((directory, depth)) = pending.pop() {
        if depth > WINDOWS_MOUNT_MAX_DEPTH {
            return Err(Error::new(
                ErrorCode::ResourceExhausted,
                "Windows sandbox mount tree exceeds depth budget",
            ));
        }
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            entries = entries.saturating_add(1);
            if entries > WINDOWS_MOUNT_MAX_ENTRIES {
                return Err(Error::new(
                    ErrorCode::ResourceExhausted,
                    "Windows sandbox mount tree exceeds entry budget",
                ));
            }
            let path = entry.path();
            let metadata = path_info_no_reparse(&path)?;
            if metadata.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "Windows sandbox mount trees may not contain reparse points",
                ));
            }
            if metadata.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                pending.push((path, depth.saturating_add(1)));
            } else {
                require_single_link_regular(&metadata)?;
            }
        }
    }
    Ok((identity, true))
}

struct PreparedMountGrant {
    workspace_mount: Option<Mount>,
    path: Vec<u16>,
    identity: FileIdentity,
    materialized: MaterializedMount,
    permissions: u32,
    denied_permissions: u32,
    inheritance: windows::Win32::Security::ACE_FLAGS,
}

fn prepare_mount_grant(mount: &Mount) -> Result<PreparedMountGrant> {
    mount.validate()?;
    if mount.class == MountClass::Secret {
        verify_private_data_file(&mount.source, 4096)?;
    }
    if !mount.source.is_absolute() {
        return Err(Error::invalid(
            "Windows sandbox mount source must be absolute",
        ));
    }
    let spelling = mount.source.as_os_str().to_string_lossy();
    let lower = spelling.to_ascii_lowercase();
    if lower.starts_with(r"\\") || lower.starts_with(r"\\?\") || lower.starts_with(r"\\.\") {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "UNC, extended and device sandbox mount paths are not accepted",
        ));
    }
    if mount.source.components().count() <= 2 {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Windows sandbox mounts may not expose an entire volume root",
        ));
    }
    let (identity, is_directory) = validate_mount_tree(&mount.source)?;
    let materialized_path = mount
        .source
        .to_str()
        .ok_or_else(|| Error::invalid("Windows sandbox mount path must be Unicode"))?
        .to_owned();
    let mut permissions = FILE_GENERIC_READ.0;
    if mount.execute {
        permissions |= FILE_GENERIC_EXECUTE.0;
    }
    let mut denied_permissions = WRITE_DAC.0 | WRITE_OWNER.0;
    if !mount.read_only {
        permissions |= FILE_GENERIC_WRITE.0;
        if is_directory {
            permissions |= FILE_DELETE_CHILD.0;
        }
    } else {
        // A specific deny for the unique AppContainer SID prevents broad group ACEs
        // (for example an application-package group) from accidentally upgrading a
        // read-only grant into mutation authority.
        denied_permissions |= FILE_WRITE_DATA.0
            | FILE_APPEND_DATA.0
            | FILE_WRITE_EA.0
            | FILE_WRITE_ATTRIBUTES.0
            | FILE_DELETE_CHILD.0
            | DELETE.0;
    }
    Ok(PreparedMountGrant {
        workspace_mount: (mount.class == MountClass::Workspace).then(|| mount.clone()),
        path: wide_null(mount.source.as_os_str())?,
        identity,
        materialized: MaterializedMount {
            class: mount.class,
            logical_name: mount.logical_name.clone(),
            path: materialized_path,
            read_only: mount.read_only,
        },
        permissions,
        denied_permissions,
        inheritance: if is_directory {
            SUB_CONTAINERS_AND_OBJECTS_INHERIT
        } else {
            NO_INHERITANCE
        },
    })
}

fn prepare_tool_staging_traverse(staging_root: &Path) -> Result<PreparedMountGrant> {
    if !staging_root.is_absolute() {
        return Err(Error::invalid(
            "Windows sealed-tool staging root must be absolute",
        ));
    }
    let (identity, is_directory) = validate_mount_tree(staging_root)?;
    if !is_directory {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool staging root must be a directory",
        ));
    }
    let materialized_path = staging_root
        .to_str()
        .ok_or_else(|| Error::invalid("Windows sealed-tool staging root must be Unicode"))?
        .to_owned();
    Ok(PreparedMountGrant {
        workspace_mount: None,
        path: wide_null(staging_root.as_os_str())?,
        identity,
        materialized: MaterializedMount {
            class: MountClass::Workspace,
            logical_name: "__sealed-tool-staging__".into(),
            path: materialized_path,
            read_only: true,
        },
        // This is a dedicated per-profile directory containing only tools already named in
        // the host-controlled tool table. Windows image resolution may read/list this directory
        // on some hosts, so grant read + traverse while continuing to deny all mutation.
        permissions: FILE_GENERIC_READ.0 | FILE_GENERIC_EXECUTE.0,
        denied_permissions: FILE_WRITE_DATA.0
            | FILE_APPEND_DATA.0
            | FILE_WRITE_EA.0
            | FILE_WRITE_ATTRIBUTES.0
            | FILE_DELETE_CHILD.0
            | DELETE.0
            | WRITE_DAC.0
            | WRITE_OWNER.0,
        inheritance: NO_INHERITANCE,
    })
}

struct WindowsMountGrant {
    workspace_binding: Result<Option<Arc<WindowsWorkspaceMountState>>>,
    path: Vec<u16>,
    sid: Vec<u8>,
    active: bool,
    require_sid_absence_after_revoke: bool,
}

impl WindowsMountGrant {
    fn grant(prepared: &PreparedMountGrant, sid: PSID) -> Result<Self> {
        let sid_bytes = copy_sid_bytes(sid)?;
        let workspace_binding = WindowsWorkspaceMountState::prepare(prepared, &sid_bytes);
        let owned_sid = PSID(sid_bytes.as_ptr().cast_mut().cast());
        if dacl_has_sid(&prepared.path, owned_sid)? {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Fresh Windows AppContainer SID unexpectedly already has mount authority",
            ));
        }
        // Deny mutation rights for this exact AppContainer SID before granting the
        // requested authority. This keeps a broad allow ACE on a package/group from
        // silently widening a read-only mount. SetEntriesInAcl canonicalizes deny ACEs
        // ahead of allow ACEs in the DACL.
        if let Err(error) = set_mount_ace(
            &prepared.path,
            owned_sid,
            DENY_ACCESS,
            prepared.denied_permissions,
            prepared.inheritance,
        ) {
            let _ = revoke_mount_sid(&prepared.path, owned_sid);
            return Err(error);
        }
        if !dacl_has_deny(
            &prepared.path,
            owned_sid,
            prepared.denied_permissions,
            prepared.inheritance,
        )? {
            revoke_mount_sid(&prepared.path, owned_sid)?;
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount deny ACE verification failed",
            ));
        }
        if let Err(error) = set_mount_allow(
            &prepared.path,
            owned_sid,
            prepared.permissions,
            prepared.inheritance,
        ) {
            let _ = revoke_mount_sid(&prepared.path, owned_sid);
            return Err(error);
        }
        if !dacl_has_grant(
            &prepared.path,
            owned_sid,
            prepared.permissions,
            prepared.inheritance,
        )? || (grants_folder_traverse(prepared.permissions, prepared.inheritance)
            && !dacl_has_grant(
                &prepared.path,
                owned_sid,
                FILE_TRAVERSE.0,
                CONTAINER_INHERIT_ACE,
            )?)
            || !dacl_has_deny(
                &prepared.path,
                owned_sid,
                prepared.denied_permissions,
                prepared.inheritance,
            )?
        {
            revoke_mount_sid(&prepared.path, owned_sid)?;
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox mount allow/deny ACE verification failed",
            ));
        }
        // A capsule failure grants no owner authority but does not change ordinary launch.
        let workspace_binding = workspace_binding.and_then(|binding| {
            if let Some(state) = &binding {
                state.activate()?;
            }
            Ok(binding)
        });
        Ok(Self {
            workspace_binding,
            path: prepared.path.clone(),
            sid: sid_bytes,
            active: true,
            require_sid_absence_after_revoke: true,
        })
    }

    fn narrow_profile_authority(prepared: &PreparedMountGrant, sid: PSID) -> Result<Self> {
        let sid_bytes = copy_sid_bytes(sid)?;
        let owned_sid = PSID(sid_bytes.as_ptr().cast_mut().cast());
        // These objects are created inside the unique, disposable AppContainer profile.
        // Replace inherited profile ACLs entirely so broad package-group authority cannot
        // widen a sealed tool beyond the exact read/execute (or traverse) grant.
        set_protected_profile_acl(
            &prepared.path,
            owned_sid,
            prepared.permissions,
            prepared.denied_permissions,
            prepared.inheritance,
        )?;
        Ok(Self {
            workspace_binding: Ok(None),
            path: prepared.path.clone(),
            sid: sid_bytes,
            active: true,
            require_sid_absence_after_revoke: true,
        })
    }

    fn revoke(&mut self) -> Result<()> {
        if let Ok(Some(binding)) = &self.workspace_binding {
            binding.invalidate();
        }
        if !self.active {
            return Ok(());
        }
        let sid = PSID(self.sid.as_ptr().cast_mut().cast());
        if self.require_sid_absence_after_revoke {
            revoke_mount_sid(&self.path, sid)?;
        } else {
            // Profile-local objects inherit the AppContainer SID from the unique LPAC profile.
            // Remove only Semwright's explicit narrowing ACEs; inherited profile authority is
            // intentionally left for DeleteAppContainerProfile to dispose with the profile.
            set_mount_ace(&self.path, sid, REVOKE_ACCESS, 0, NO_INHERITANCE)?;
        }
        self.active = false;
        Ok(())
    }
}

impl Drop for WindowsMountGrant {
    fn drop(&mut self) {
        let _ = self.revoke();
    }
}

fn revoke_mount_grants(grants: &mut [WindowsMountGrant]) -> Result<()> {
    let mut first_error = None;
    for grant in grants.iter_mut().rev() {
        if let Err(error) = grant.revoke()
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    if let Some(error) = first_error {
        Err(error)
    } else {
        Ok(())
    }
}

fn prepare_windows_mounts(
    spec: &SandboxSpec,
    profile: &AppContainerProfile,
) -> Result<(Vec<WindowsMountGrant>, Option<String>)> {
    if spec.mounts.is_empty() {
        return Ok((Vec::new(), None));
    }
    if !matches!(
        spec.kind,
        semwright_platform_api::launch::SandboxKind::Driver
            | semwright_platform_api::launch::SandboxKind::Plugin
    ) {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows filesystem grants require Driver or Plugin SDK mount-table semantics",
        ));
    }
    if spec.kind == semwright_platform_api::launch::SandboxKind::Plugin
        && spec.mounts.iter().any(|mount| {
            mount.class != semwright_platform_api::launch::MountClass::Workspace || mount.execute
        })
    {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows Plugin mounts are workspace-only and non-executable",
        ));
    }
    let mut seen_sources = BTreeSet::new();
    let mut prepared = Vec::with_capacity(spec.mounts.len());
    let mut materialized = Vec::with_capacity(spec.mounts.len());
    for mount in &spec.mounts {
        let plan = prepare_mount_grant(mount)?;
        if !seen_sources.insert(plan.identity) {
            return Err(Error::invalid(
                "Windows sandbox mount sources must refer to unique filesystem objects",
            ));
        }
        materialized.push(plan.materialized.clone());
        prepared.push(plan);
    }
    let encoded = encode_materialized_mounts(&materialized)?;
    let mut grants = Vec::with_capacity(prepared.len());
    for plan in &prepared {
        match WindowsMountGrant::grant(plan, profile.sid) {
            Ok(grant) => grants.push(grant),
            Err(error) => {
                if revoke_mount_grants(&mut grants).is_err() {
                    return Err(Error::new(
                        ErrorCode::SandboxDenied,
                        "Windows sandbox mount transaction failed and prior grants could not be fully revoked",
                    ));
                }
                return Err(error);
            }
        }
    }
    Ok((grants, Some(encoded)))
}

fn prepare_windows_tools(
    spec: &SandboxSpec,
    profile: &AppContainerProfile,
) -> Result<(Vec<WindowsMountGrant>, Option<String>)> {
    if spec.sealed_tools.is_empty() {
        return Ok((Vec::new(), None));
    }
    if spec.kind != semwright_platform_api::launch::SandboxKind::Driver {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed tools are currently limited to Driver children",
        ));
    }
    let staging_root = spec.staged_executable.parent().ok_or_else(|| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows Driver staging root is unavailable",
        )
    })?;
    let profile_tool_root = Path::new(&profile.local_app_data).join("SemwrightTools");
    std::fs::create_dir(&profile_tool_root).map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sealed-tool profile directory could not be created",
        )
    })?;
    let profile_traverse = prepare_tool_staging_traverse(&profile_tool_root)?;
    let mut identities = BTreeSet::new();
    let mut prepared = Vec::with_capacity(spec.sealed_tools.len());
    let mut materialized = Vec::with_capacity(spec.sealed_tools.len());
    for tool in &spec.sealed_tools {
        let (path, sha256) = match &tool.source {
            SealedToolSource::VerifiedFile { path, sha256 } => (path, sha256),
            SealedToolSource::UnixFd(_) => {
                return Err(Error::new(
                    ErrorCode::SandboxDenied,
                    "Windows sealed tools require Host-staged verified files",
                ));
            }
        };
        if path.parent() != Some(staging_root) {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sealed tools must come from the private Driver staging root",
            ));
        }

        // Re-attest the Host-staged sealed-tool source, copy only verified bytes into
        // the unique AppContainer profile, sync them, and then re-attest the exact executable
        // that the LPAC child will receive. Sealed-tool verification deliberately permits the
        // supported x64-on-ARM64 compatibility case; primary driver processes remain native-only.
        let bytes = verify_sealed_tool_executable(path, sha256)?;
        let materialized_path = profile_tool_root.join(format!("{}.exe", tool.name));
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&materialized_path)
            .map_err(|_| {
                Error::new(
                    ErrorCode::SandboxDenied,
                    "Windows sealed-tool profile copy could not be created",
                )
            })?;
        std::io::Write::write_all(&mut output, &bytes)?;
        output.sync_all()?;
        drop(output);
        verify_materialized_sealed_tool(&materialized_path, sha256)?;

        let plan = prepare_mount_grant(&Mount {
            source: materialized_path,
            class: MountClass::Workspace,
            logical_name: tool.name.clone(),
            read_only: true,
            execute: true,
        })?;
        if !identities.insert(plan.identity) {
            return Err(Error::invalid(
                "Windows sealed tools must refer to unique materialized executables",
            ));
        }
        materialized.push(MaterializedTool {
            name: tool.name.clone(),
            path: plan.materialized.path.clone(),
        });
        prepared.push(plan);
    }

    let encoded = encode_materialized_tools(&materialized)?;
    let mut grants = Vec::with_capacity(prepared.len() + 1);
    grants.push(WindowsMountGrant::narrow_profile_authority(
        &profile_traverse,
        profile.sid,
    )?);
    for plan in &prepared {
        match WindowsMountGrant::narrow_profile_authority(plan, profile.sid) {
            Ok(grant) => grants.push(grant),
            Err(error) => {
                if revoke_mount_grants(&mut grants).is_err() {
                    return Err(Error::new(
                        ErrorCode::SandboxDenied,
                        "Windows sealed-tool transaction failed and prior grants could not be fully revoked",
                    ));
                }
                return Err(error);
            }
        }
    }
    Ok((grants, Some(encoded)))
}

struct AppContainerProfile {
    name: Vec<u16>,
    sid: PSID,
    local_app_data: String,
    delete_on_drop: bool,
}

impl AppContainerProfile {
    fn create(capabilities: &[SID_AND_ATTRIBUTES]) -> Result<Self> {
        let suffix: String = unique_id()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(32)
            .collect();
        let name = format!("Semwright.Sandbox.{suffix}");
        let wide = wide_null(OsStr::new(&name))?;
        // SAFETY: all strings are stable NUL-terminated buffers and every capability SID
        // remains live for the duration of this synchronous profile-creation call.
        let sid = unsafe {
            CreateAppContainerProfile(
                PCWSTR(wide.as_ptr()),
                PCWSTR(wide.as_ptr()),
                PCWSTR(wide.as_ptr()),
                (!capabilities.is_empty()).then_some(capabilities),
            )
        }
        .map_err(|_| {
            Error::new(
                ErrorCode::SandboxDenied,
                "Windows AppContainer profile creation failed",
            )
        })?;
        let local_app_data = match appcontainer_folder(sid) {
            Ok(path) => path,
            Err(error) => {
                // SAFETY: cleanup for resources created immediately above before ownership
                // transfers into AppContainerProfile.
                unsafe {
                    let _ = FreeSid(sid);
                    let _ = DeleteAppContainerProfile(PCWSTR(wide.as_ptr()));
                }
                return Err(error);
            }
        };
        Ok(Self {
            name: wide,
            sid,
            local_app_data,
            delete_on_drop: true,
        })
    }

    fn transfer_name(mut self) -> Vec<u16> {
        self.delete_on_drop = false;
        self.name.clone()
    }
}

impl Drop for AppContainerProfile {
    fn drop(&mut self) {
        if !self.sid.is_invalid() {
            // SAFETY: CreateAppContainerProfile allocated this SID for the caller.
            unsafe {
                let _ = FreeSid(self.sid);
            }
        }
        if self.delete_on_drop {
            // SAFETY: name is a stable NUL-terminated profile name.
            unsafe {
                let _ = DeleteAppContainerProfile(PCWSTR(self.name.as_ptr()));
            }
        }
    }
}

fn wide_null(value: &OsStr) -> Result<Vec<u16>> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.is_empty() || wide.len() >= 32_767 || wide.contains(&0) {
        return Err(Error::invalid(
            "Windows sandbox string is empty, oversized or contains NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

fn push_quoted_arg(out: &mut Vec<u16>, arg: &OsStr) {
    let units: Vec<u16> = arg.encode_wide().collect();
    let quote = units.is_empty()
        || units
            .iter()
            .any(|unit| matches!(*unit, 9 | 10 | 13 | 32 | 34));
    if !quote {
        out.extend(units);
        return;
    }
    out.push(34);
    let mut slashes = 0usize;
    for unit in units {
        if unit == 92 {
            slashes += 1;
            continue;
        }
        if unit == 34 {
            for _ in 0..(slashes * 2 + 1) {
                out.push(92);
            }
            out.push(34);
        } else {
            for _ in 0..slashes {
                out.push(92);
            }
            out.push(unit);
        }
        slashes = 0;
    }
    for _ in 0..(slashes * 2) {
        out.push(92);
    }
    out.push(34);
}

fn command_line(spec: &SandboxSpec, args: &[String]) -> Result<Vec<u16>> {
    let mut out = Vec::new();
    push_quoted_arg(&mut out, spec.staged_executable.as_os_str());
    for arg in args {
        out.push(32);
        push_quoted_arg(&mut out, OsStr::new(arg));
    }
    if out.len() >= 32_767 {
        return Err(Error::invalid(
            "Windows sandbox command line exceeds CreateProcess budget",
        ));
    }
    out.push(0);
    Ok(out)
}

const DRIVER_SANDBOX_MARKER_ENV: &str = "SEMWRIGHT_DRIVER_SANDBOX";
const DRIVER_SANDBOX_MARKER: &str = "windows-appcontainer-job-v1";

fn environment_block(
    spec: &SandboxSpec,
    profile: &AppContainerProfile,
    mount_table: Option<&str>,
    tool_table: Option<&str>,
) -> Result<Vec<u16>> {
    let mut entries = spec
        .environment
        .iter()
        .filter(|(name, _)| {
            name != SANDBOX_HOST_TOOL_CHILD_ENV
                && name != SANDBOX_HOST_TOOL_CWD_ENV
                && name != SANDBOX_HOST_TOOL_TYPED_ARGS_ENV
        })
        .cloned()
        .collect::<Vec<_>>();
    if entries.iter().any(|(name, _)| {
        name == SANDBOX_MOUNTS_ENV || name == SANDBOX_TOOLS_ENV || name == DRIVER_SANDBOX_MARKER_ENV
    }) {
        return Err(Error::invalid(
            "Sandbox mount/tool table environment is reserved to the platform host",
        ));
    }
    if let Some(table) = mount_table {
        entries.push((SANDBOX_MOUNTS_ENV.into(), table.to_owned()));
    }
    if let Some(table) = tool_table {
        entries.push((SANDBOX_TOOLS_ENV.into(), table.to_owned()));
    }
    // Platform-owned marker, set only after AppContainer/Job containment is prepared, so
    // runtimes that refuse to run unconfined can tell they are inside the Driver Host sandbox.
    entries.push((
        DRIVER_SANDBOX_MARKER_ENV.into(),
        DRIVER_SANDBOX_MARKER.into(),
    ));
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        entries.push((
            "SystemRoot".into(),
            system_root.to_string_lossy().into_owned(),
        ));
    }
    let temp = std::path::Path::new(&profile.local_app_data).join("Temp");
    std::fs::create_dir_all(&temp).map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer TEMP directory could not be prepared",
        )
    })?;
    // The AppContainer token has no user profile the child may query, so libuv's
    // home-directory lookup (GetUserProfileDirectoryW) fails. Give runtimes a private,
    // container-owned home and roaming folder instead of the user's real ones.
    let home = std::path::Path::new(&profile.local_app_data).join("Home");
    let roaming = home.join("AppData").join("Roaming");
    std::fs::create_dir_all(&roaming).map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows AppContainer home directory could not be prepared",
        )
    })?;
    // Windows rewrites TEMP/TMP for an AppContainer child as
    // %LOCALAPPDATA%\Packages\<moniker>\AC\Temp from this block's LOCALAPPDATA, so
    // LOCALAPPDATA must name the user's Local folder, not the container folder itself.
    entries.push((
        "LOCALAPPDATA".into(),
        user_local_app_data(&profile.local_app_data),
    ));
    entries.push(("USERPROFILE".into(), home.to_string_lossy().into_owned()));
    entries.push(("APPDATA".into(), roaming.to_string_lossy().into_owned()));
    entries.push(("TEMP".into(), temp.to_string_lossy().into_owned()));
    entries.push(("TMP".into(), temp.to_string_lossy().into_owned()));
    entries.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut out = Vec::new();
    for (name, value) in entries {
        let entry = format!("{name}={value}");
        if entry.contains('\0') {
            return Err(Error::invalid("Windows sandbox environment contains NUL"));
        }
        out.extend(entry.encode_utf16());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    if out.len() >= 32_767 {
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            "Windows sandbox environment exceeds CreateProcess budget",
        ));
    }
    Ok(out)
}

fn inheritable_pipe() -> Result<(NativeHandle, NativeHandle)> {
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL(1),
    };
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    // SAFETY: outputs are writable and attrs remains live for the synchronous call.
    unsafe { CreatePipe(&mut read, &mut write, Some(&attrs), 0) }.map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox stdio pipe creation failed",
        )
    })?;
    Ok((NativeHandle(read), NativeHandle(write)))
}

fn clear_inheritance(handle: HANDLE) -> Result<()> {
    // SAFETY: handle is live and owned by the parent; only its inheritance flag changes.
    unsafe {
        windows::Win32::Foundation::SetHandleInformation(
            handle,
            HANDLE_FLAG_INHERIT.0,
            HANDLE_FLAGS(0),
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows parent pipe inheritance hardening failed",
        )
    })
}

fn duplicate_owned_handle(handle: HANDLE) -> Result<NativeHandle> {
    // SAFETY: GetCurrentProcess returns a pseudo-handle for this process and needs no cleanup.
    let current = unsafe { GetCurrentProcess() };
    let mut duplicate = HANDLE::default();
    // SAFETY: source/target are the current process and duplicate receives a separately owned
    // process handle with the same access mask. No pseudo handle is passed as the source object.
    unsafe {
        DuplicateHandle(
            current,
            handle,
            current,
            &mut duplicate,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::BackendFailed,
            "Windows sandbox process handle duplication failed",
        )
    })?;
    Ok(NativeHandle(duplicate))
}

/// Drain one child's private stderr pipe on a dedicated thread, reporting bytes and
/// the terminal state to the selected observer. Nothing is logged or persisted here.
fn drain_stderr(file: std::fs::File, observer: Arc<dyn SandboxStderrObserver>) -> Result<()> {
    std::thread::Builder::new()
        .name("semwright-windows-stderr".into())
        .spawn(move || {
            use std::io::Read;
            let mut file = file;
            observer.started();
            let mut buffer = [0u8; 8192];
            loop {
                match file.read(&mut buffer) {
                    Ok(0) => {
                        observer.terminal(SandboxStderrTerminal::Eof);
                        break;
                    }
                    Ok(read) => observer.bytes(&buffer[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    // A closed write end surfaces as a broken pipe on Windows: that is EOF.
                    Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {
                        observer.terminal(SandboxStderrTerminal::Eof);
                        break;
                    }
                    Err(error) => {
                        observer.terminal(SandboxStderrTerminal::ReadFailed {
                            kind: error.kind(),
                            raw_os_error: error.raw_os_error(),
                        });
                        break;
                    }
                }
            }
        })
        .map(|_| ())
        .map_err(|_| {
            Error::new(
                ErrorCode::Unavailable,
                "Windows private stderr drain unavailable",
            )
        })
}

fn inherited_null() -> Result<NativeHandle> {
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL(1),
    };
    let name = wide_null(OsStr::new("NUL"))?;
    // SAFETY: name and attrs remain live for the synchronous open.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(&attrs),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|_| {
        Error::new(
            ErrorCode::SandboxDenied,
            "Windows NUL handle creation failed",
        )
    })?;
    Ok(NativeHandle(handle))
}

struct NativeSandboxChild {
    process: NativeHandle,
    _job: Arc<ProcessJob>,
    pid: u32,
    mount_grants: Vec<WindowsMountGrant>,
    profile_name: Option<Vec<u16>>,
    exited: bool,
    exit_code: Option<i32>,
}

impl NativeSandboxChild {
    fn cleanup_profile(&mut self) {
        if let Some(name) = self.profile_name.take() {
            // SAFETY: name is the NUL-terminated profile created for this child.
            unsafe {
                let _ = DeleteAppContainerProfile(PCWSTR(name.as_ptr()));
            }
        }
    }

    fn cleanup_authority(&mut self) -> Result<()> {
        let result = revoke_mount_grants(&mut self.mount_grants);
        self.mount_grants.clear();
        self.cleanup_profile();
        result
    }

    fn capture_exit_code(&mut self) -> Result<()> {
        let mut code = 0u32;
        // SAFETY: process is a live owned process HANDLE and code is a writable DWORD.
        unsafe { GetExitCodeProcess(self.process.raw(), &mut code) }.map_err(|_| {
            Error::new(
                ErrorCode::BackendFailed,
                "Windows sandbox exit code query failed",
            )
        })?;
        self.exit_code = Some(i32::from_ne_bytes(code.to_ne_bytes()));
        Ok(())
    }

    fn observed_exit(&mut self) -> Result<bool> {
        // SAFETY: process is a live owned process HANDLE.
        let wait = unsafe { WaitForSingleObject(self.process.raw(), 0) };
        if wait == WAIT_OBJECT_0 {
            self.capture_exit_code()?;
            self._job.terminate(0)?;
            self.exited = true;
            self.cleanup_authority()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

#[async_trait]
impl SandboxChildControl for NativeSandboxChild {
    fn id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn workspace_mount_bindings(&self) -> Result<Vec<Arc<dyn WorkspaceMountBinding>>> {
        if self.exited {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "Sandbox process has already exited",
            ));
        }
        workspace_mount_binding::capture_workspace_mount_bindings(
            &self.mount_grants,
            self.process.raw(),
        )
    }

    async fn kill(&mut self) -> Result<()> {
        if self.observed_exit()? {
            return Ok(());
        }
        self._job.terminate(1)?;
        self.wait().await
    }

    async fn wait(&mut self) -> Result<()> {
        if self.observed_exit()? {
            return Ok(());
        }
        let wait_handle = duplicate_owned_handle(self.process.raw())?;
        let wait = tokio::task::spawn_blocking(move || {
            // SAFETY: wait_handle exclusively owns a duplicate process HANDLE.
            unsafe { WaitForSingleObject(wait_handle.raw(), INFINITE) }
        })
        .await
        .map_err(|_| Error::new(ErrorCode::Internal, "Windows sandbox wait task failed"))?;
        if wait != WAIT_OBJECT_0 {
            return Err(Error::new(
                ErrorCode::BackendFailed,
                "Windows sandbox wait returned an unexpected status",
            ));
        }
        self.capture_exit_code()?;
        self._job.terminate(0)?;
        self.exited = true;
        self.cleanup_authority()
    }

    fn exit_code(&self) -> Option<i32> {
        self.exit_code
    }
}

impl Drop for NativeSandboxChild {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self._job.terminate(1);
            // SAFETY: best-effort wait on the owned root process after terminating the Job.
            unsafe {
                if WaitForSingleObject(self.process.raw(), 5_000) == WAIT_OBJECT_0 {
                    self.exited = true;
                }
            }
        }
        if self.exited {
            let _ = self.cleanup_authority();
        }
    }
}

#[cfg(target_arch = "aarch64")]
fn require_x64_user_mode_support() -> Result<()> {
    // SAFETY: this is a read-only capability query for a constant machine type and returns
    // a value by copy; no caller-owned pointers or handles are involved.
    let attributes =
        unsafe { GetMachineTypeAttributes(IMAGE_FILE_MACHINE_AMD64) }.map_err(|_| {
            Error::new(
                ErrorCode::Unsupported,
                "Windows x64 emulation capability query failed",
            )
        })?;
    if attributes.0 & UserEnabled.0 == 0 {
        return Err(Error::new(
            ErrorCode::Unsupported,
            "Windows host does not enable x64 user-mode execution",
        ));
    }
    Ok(())
}

#[cfg(not(target_arch = "aarch64"))]
fn require_x64_user_mode_support() -> Result<()> {
    Ok(())
}

fn host_tool_cross_arch(spec: &SandboxSpec) -> Result<bool> {
    let markers = spec
        .environment
        .iter()
        .filter(|(name, _)| name == SANDBOX_HOST_TOOL_CHILD_ENV)
        .collect::<Vec<_>>();
    if markers.is_empty() {
        return Ok(false);
    }
    let cwd_markers = spec
        .environment
        .iter()
        .filter(|(name, _)| name == SANDBOX_HOST_TOOL_CWD_ENV)
        .collect::<Vec<_>>();
    let typed_markers = spec
        .environment
        .iter()
        .filter(|(name, _)| name == SANDBOX_HOST_TOOL_TYPED_ARGS_ENV)
        .collect::<Vec<_>>();
    let environment_is_internal = spec.environment.iter().all(|(name, _)| {
        matches!(
            name.as_str(),
            SANDBOX_HOST_TOOL_CHILD_ENV
                | SANDBOX_HOST_TOOL_CWD_ENV
                | SANDBOX_HOST_TOOL_TYPED_ARGS_ENV
        )
    });
    if markers.len() != 1
        || markers[0].1 != "1"
        || cwd_markers.len() > 1
        || typed_markers.len() > 1
        || typed_markers.first().is_some_and(|marker| marker.1 != "1")
        || !environment_is_internal
        || spec.kind != semwright_platform_api::launch::SandboxKind::Driver
        || (!spec.sealed_tools.is_empty() && typed_markers.len() != 1)
        || spec.network
    {
        return Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows Host-tool marker is only valid for isolated Host-mediated tool children",
        ));
    }
    let architecture = architecture_file(&spec.staged_executable)?;
    let dependency_cross_arch = if std::env::consts::ARCH == "aarch64" {
        spec.sealed_tools
            .iter()
            .try_fold(false, |cross_arch, tool| {
                let path = match &tool.source {
                    SealedToolSource::VerifiedFile { path, .. } => path,
                    SealedToolSource::UnixFd(_) => {
                        return Err(Error::new(
                            ErrorCode::SandboxDenied,
                            "Windows typed tool dependencies require Host-staged files",
                        ));
                    }
                };
                Ok(cross_arch || architecture_file(path)? == PeArchitecture::Amd64)
            })?
    } else {
        false
    };
    match (std::env::consts::ARCH, architecture) {
        ("aarch64", PeArchitecture::Amd64) => {
            // Windows 11 ARM64 transparently emulates x64 user-mode binaries. Verify support
            // only in ARM64 builds so older x64 hosts never import this Windows 11 API.
            require_x64_user_mode_support()?;
            Ok(true)
        }
        ("aarch64", PeArchitecture::Arm64) => {
            if dependency_cross_arch {
                require_x64_user_mode_support()?;
            }
            Ok(dependency_cross_arch)
        }
        ("x86_64", PeArchitecture::Amd64) => Ok(false),
        _ => Err(Error::new(
            ErrorCode::Unsupported,
            "Windows sealed-tool architecture is not supported by this host",
        )),
    }
}

/// Windows arbitrary-child launch is platform-owned: an AppContainer identity and explicit
/// inherited-handle list are attached at creation, the process starts suspended, enters a
/// kill-on-close Job Object, and is resumed only after that boundary exists.
pub struct WindowsSandbox;
impl SandboxLauncher for WindowsSandbox {
    fn command(&self, spec: &SandboxSpec) -> Result<Command> {
        spec.validate()?;
        Err(Error::new(
            ErrorCode::SandboxDenied,
            "Windows sandbox creation is only available through platform-owned spawn",
        ))
    }

    fn spawn(&self, spec: &SandboxSpec) -> Result<SandboxProcess> {
        self.spawn_observed(spec, None)
    }

    fn spawn_with_stderr_observer(
        &self,
        spec: &SandboxSpec,
        observer: Option<Arc<dyn SandboxStderrObserver>>,
    ) -> Result<SandboxProcess> {
        self.spawn_observed(spec, observer)
    }

    fn available(&self, _helper: &Path) -> bool {
        true
    }

    fn mechanism(&self) -> &'static str {
        "windows-appcontainer-job-handle-list-v1"
    }

    fn diagnostics(&self, _helper: &Path) -> serde_json::Value {
        serde_json::json!({
            "available": true,
            "mechanism": self.mechanism(),
            "pre_first_instruction_containment": true,
            "filesystem_mounts": "driver_appcontainer_sid_acl_v1",
            "plugin_mcp_mounts": "fail_closed_pending_portable_mount_lookup",
            "network": "internetClient_capability_only_when_requested",
            "registry_read": "lpac_registryRead_for_network_or_declaring_host_tools",
            "com_activation": "lpac_lpacCom_for_declaring_host_tools",
            "window_creation": "lpac_lpacAppExperience_for_declaring_host_tools",
            "sealed_tools": "host_mediated_driver_protocol_v4_plus",
            "driver_child_process_creation": "denied",
            "driver_sandbox_marker": DRIVER_SANDBOX_MARKER,
            "resource_limits": ["processes", "cpu_seconds", "process_memory"],
        })
    }
}

impl WindowsSandbox {
    fn spawn_observed(
        &self,
        spec: &SandboxSpec,
        observer: Option<Arc<dyn SandboxStderrObserver>>,
    ) -> Result<SandboxProcess> {
        spec.validate()?;
        let cross_arch_host_tool = host_tool_cross_arch(spec)?;
        let typed_host_tool = spec
            .environment
            .iter()
            .any(|(name, value)| name == SANDBOX_HOST_TOOL_TYPED_ARGS_ENV && value == "1");
        if !spec.sealed_tools.is_empty() && !typed_host_tool {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows nested sealed-tool dependencies require a typed Host-tool child",
            ));
        }
        let network_sid = spec
            .network
            .then(|| well_known_sid(WinCapabilityInternetClientSid))
            .transpose()?;
        let mut capability_entries = Vec::with_capacity(4);
        if let Some(sid) = network_sid.as_ref() {
            capability_entries.push(SID_AND_ATTRIBUTES {
                Sid: PSID(sid.as_ptr().cast_mut().cast()),
                Attributes: SE_GROUP_ENABLED as u32,
            });
        }
        // Register internetClient on the unique AppContainer profile as well as on the
        // process token, matching Microsoft's AppContainer network-capability creation model.
        // The prior token-only path exposed the SID but did not yield real outbound connectivity.
        let profile = AppContainerProfile::create(&capability_entries)?;
        // LPAC strips the registry access that ordinary AppContainers inherit. Winsock
        // initialization depends on read-only system networking configuration, so grant the
        // documented LPAC registryRead capability when ambient network was explicitly
        // owner-authorized, and to a typed Host-tool child whose pinned manifest entry
        // declares it: runtime tools such as Node initialize Winsock at startup even when they
        // never open a socket, and abort without it. This remains process-scoped and does not
        // grant network, change filesystem mounts, loopback policy, or the AppContainer
        // profile's network capability declaration.
        // A declaration counts only together with the typed-args and Host-tool child markers,
        // which host_tool_cross_arch has already validated as an isolated, network-free child.
        let host_tool_child = spec
            .environment
            .iter()
            .any(|(name, value)| name == SANDBOX_HOST_TOOL_CHILD_ENV && value == "1");
        if !spec.windows_lpac.is_empty() && !(typed_host_tool && host_tool_child) {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows LPAC capabilities require a typed Host-tool child",
            ));
        }
        let declared = |capability| spec.windows_lpac.contains(&capability);
        let winsock_registry_read = spec.network || declared(WindowsLpacCapability::RegistryRead);
        let network_registry_sid = winsock_registry_read
            .then(|| named_capability_sid("registryRead"))
            .transpose()?;
        if let Some(sid) = network_registry_sid.as_ref() {
            capability_entries.push(SID_AND_ATTRIBUTES {
                Sid: PSID(sid.as_ptr().cast_mut().cast()),
                Attributes: SE_GROUP_ENABLED as u32,
            });
        }
        // LPAC also denies activation of the system COM servers that ordinary AppContainers
        // reach. A browser engine hosted by a typed Host tool (the Motion Canvas renderer)
        // activates them during startup and aborts with a release CHECK without them, in
        // single- and multi-process mode alike. The documented lpacCom capability restores
        // only that activation, and only for a tool that declares it: the child stays LPAC,
        // network-denied unless separately granted, and limited to its Host-selected mounts.
        let com_activation_sid = declared(WindowsLpacCapability::ComActivation)
            .then(|| named_capability_sid("lpacCom"))
            .transpose()?;
        if let Some(sid) = com_activation_sid.as_ref() {
            capability_entries.push(SID_AND_ATTRIBUTES {
                Sid: PSID(sid.as_ptr().cast_mut().cast()),
                Attributes: SE_GROUP_ENABLED as u32,
            });
        }
        // Windows ends an LPAC process that creates its first window without this capability
        // (exit code 0xc0000602). Only a tool that declares it opens a window, such as a game
        // engine recording a movie.
        let window_creation_sid = declared(WindowsLpacCapability::WindowCreation)
            .then(|| named_capability_sid("lpacAppExperience"))
            .transpose()?;
        if let Some(sid) = window_creation_sid.as_ref() {
            capability_entries.push(SID_AND_ATTRIBUTES {
                Sid: PSID(sid.as_ptr().cast_mut().cast()),
                Attributes: SE_GROUP_ENABLED as u32,
            });
        }
        let (mut mount_grants, mount_table) = prepare_windows_mounts(spec, &profile)?;
        let (tool_grants, tool_table) = prepare_windows_tools(spec, &profile)?;
        mount_grants.extend(tool_grants);
        let materialized_mounts = mount_table
            .as_deref()
            .map(decode_materialized_mounts)
            .transpose()?
            .unwrap_or_default();
        let materialized_tools = tool_table
            .as_deref()
            .map(decode_materialized_tools)
            .transpose()?
            .unwrap_or_default();
        let resolved_args = resolve_host_tool_args(
            &spec.args,
            &materialized_mounts,
            &materialized_tools,
            typed_host_tool,
        )?;
        let (child_stdin, parent_stdin) = inheritable_pipe()?;
        let (parent_stdout, child_stdout) = inheritable_pipe()?;
        clear_inheritance(parent_stdin.raw())?;
        clear_inheritance(parent_stdout.raw())?;
        // Selected stderr observation gets a private pipe; otherwise stderr stays NUL.
        let (parent_stderr, child_stderr) = if observer.is_some() {
            let (read, write) = inheritable_pipe()?;
            clear_inheritance(read.raw())?;
            (Some(read), write)
        } else {
            (None, inherited_null()?)
        };

        let handles = [child_stdin.raw(), child_stdout.raw(), child_stderr.raw()];
        let mut attributes = ProcAttributes::new(3)?;
        attributes.set_slice(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
        let all_application_packages_policy = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
        attributes.set_value(
            PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY,
            &all_application_packages_policy,
        )?;

        // Windows-on-ARM x64 emulation performs compatibility initialization that needs
        // read-only registry access. Keep this capability scoped to the cross-architecture
        // Host-tool case; it is added here only when the Winsock grant above did not apply.
        // It intentionally remains process-scoped rather than being registered on the profile;
        // this PR changes only ambient network authority.
        let emulation_registry_sid = (cross_arch_host_tool && !winsock_registry_read)
            .then(|| named_capability_sid("registryRead"))
            .transpose()?;
        if let Some(sid) = emulation_registry_sid.as_ref() {
            capability_entries.push(SID_AND_ATTRIBUTES {
                Sid: PSID(sid.as_ptr().cast_mut().cast()),
                Attributes: SE_GROUP_ENABLED as u32,
            });
        }
        let capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: profile.sid,
            Capabilities: if capability_entries.is_empty() {
                std::ptr::null_mut()
            } else {
                capability_entries.as_mut_ptr()
            },
            CapabilityCount: u32::try_from(capability_entries.len()).map_err(|_| {
                Error::new(
                    ErrorCode::ResourceExhausted,
                    "Windows sandbox capability count exceeds platform budget",
                )
            })?,
            ..Default::default()
        };
        attributes.set_value(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;

        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        // A driver that opens a window (a Blender or Godot editor) shows it behind the
        // person's current window instead of activating it.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
        startup.StartupInfo.wShowWindow = crate::app_launch::SHOW_WITHOUT_ACTIVATING;
        startup.StartupInfo.hStdInput = child_stdin.raw();
        startup.StartupInfo.hStdOutput = child_stdout.raw();
        startup.StartupInfo.hStdError = child_stderr.raw();
        startup.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(attributes.list.0);

        let limits = spec.limits.as_ref();
        let process_limit = limits
            .map(|limit| u32::try_from(limit.processes))
            .transpose()
            .map_err(|_| {
                Error::new(
                    ErrorCode::ResourceExhausted,
                    "Windows process limit exceeds Job budget",
                )
            })?
            .map(|limit| {
                if cross_arch_host_tool {
                    // x64-on-ARM64 emulation may require one runtime-support process. This
                    // extra Job slot is platform overhead, not delegated driver authority:
                    // the LPAC child remains network-denied and sees only Host-selected
                    // per-tool mounts; ordinary descendant spawn attempts must still fail.
                    limit.saturating_add(1)
                } else {
                    limit
                }
            });
        let memory_limit = limits
            // Job memory counts committed pages, so a reservation is never charged.
            .map(|limit| {
                usize::try_from(
                    limit
                        .writable_memory_bytes
                        .unwrap_or(limit.address_space_bytes),
                )
            })
            .transpose()
            .map_err(|_| {
                Error::new(
                    ErrorCode::ResourceExhausted,
                    "Windows memory limit exceeds Job budget",
                )
            })?;
        let cpu_seconds = limits.map(|limit| limit.cpu_seconds);
        let job = Arc::new(ProcessJob::new(process_limit, memory_limit, cpu_seconds)?);

        let application = wide_null(spec.staged_executable.as_os_str())?;
        let requested_directory = spec
            .environment
            .iter()
            .find(|(name, _)| name == SANDBOX_HOST_TOOL_CWD_ENV)
            .map(|(_, value)| value.as_str())
            .unwrap_or(&profile.local_app_data);
        let requested_directory_path = Path::new(requested_directory);
        if !requested_directory_path.is_absolute() || !requested_directory_path.is_dir() {
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox working directory must be an existing absolute directory",
            ));
        }
        let current_directory = wide_null(requested_directory_path.as_os_str())?;
        let mut command = command_line(spec, &resolved_args)?;
        let environment = environment_block(
            spec,
            &profile,
            mount_table.as_deref(),
            tool_table.as_deref(),
        )?;
        let mut process_info = PROCESS_INFORMATION::default();
        let flags = CREATE_SUSPENDED
            | EXTENDED_STARTUPINFO_PRESENT
            | CREATE_UNICODE_ENVIRONMENT
            | CREATE_NO_WINDOW;
        // SAFETY: all pointed-to buffers, handles, attributes and security capabilities remain
        // live through CreateProcessW. Inheritance is restricted by HANDLE_LIST.
        unsafe {
            windows::Win32::System::Threading::CreateProcessW(
                PCWSTR(application.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                flags,
                Some(environment.as_ptr().cast()),
                PCWSTR(current_directory.as_ptr()),
                (&startup as *const STARTUPINFOEXW).cast(),
                &mut process_info,
            )
        }
        .map_err(|error| {
            Error::new(
                ErrorCode::SandboxDenied,
                format!(
                    "Windows AppContainer process creation failed ({:#x})",
                    error.code().0
                ),
            )
        })?;

        let process = NativeHandle(process_info.hProcess);
        let thread = NativeHandle(process_info.hThread);
        if let Err(error) = job.assign_suspended_process(process.raw()) {
            // SAFETY: child is still suspended and must not survive a failed containment step.
            unsafe {
                let _ = TerminateProcess(process.raw(), 1);
            }
            return Err(error);
        }
        // SAFETY: containment is established; resuming now is the first point untrusted code runs.
        if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
            // SAFETY: resume failed while we still own the process.
            unsafe {
                let _ = TerminateProcess(process.raw(), 1);
            }
            return Err(Error::new(
                ErrorCode::SandboxDenied,
                "Windows sandbox child could not be resumed",
            ));
        }
        drop(thread);
        drop(child_stdin);
        drop(child_stdout);
        drop(child_stderr);
        drop(attributes);

        let stdin = Box::new(TokioFile::from_std(parent_stdin.into_file()));
        let stdout = Box::new(TokioFile::from_std(parent_stdout.into_file()));
        if let (Some(read), Some(observer)) = (parent_stderr, observer) {
            drain_stderr(read.into_file(), observer)?;
        }
        let profile_name = profile.transfer_name();
        let cpu_accounting: Arc<dyn SandboxCpuAccounting> = job.clone();
        Ok(SandboxProcess::from_parts_with_cpu_accounting(
            stdin,
            stdout,
            Box::new(NativeSandboxChild {
                process,
                _job: job,
                pid: process_info.dwProcessId,
                mount_grants,
                profile_name: Some(profile_name),
                exited: false,
                exit_code: None,
            }),
            cpu_accounting,
        ))
    }
}

#[cfg(test)]
mod verifier_tests {
    use super::*;

    #[test]
    fn container_local_app_data_names_the_user_local_folder() {
        assert_eq!(
            user_local_app_data(r"C:\Profiles\AppData\Local\Packages\semwright.sandbox.x\AC"),
            r"C:\Profiles\AppData\Local"
        );
        assert_eq!(user_local_app_data(r"D:\data\AC"), r"D:\data\AC");
        assert_eq!(
            user_local_app_data(r"D:\Packages\x\Other"),
            r"D:\Packages\x\Other"
        );
    }

    #[test]
    fn read_and_execute_grants_are_not_restricted_rights() {
        // The mask Windows writes for "RX" on Program Files (BUILTIN\Users, app packages).
        let read_execute = 0x0012_00a9;
        assert_eq!(
            read_execute & untrusted_acl_restricted_mask(false, false),
            0
        );
        // Read access to private data is still confidential.
        assert_ne!(read_execute & untrusted_acl_restricted_mask(true, false), 0);
        assert_ne!(
            FILE_GENERIC_WRITE.0 & untrusted_acl_restricted_mask(false, false),
            0
        );
    }

    #[test]
    fn read_only_ancestor_rights_do_not_grant_mutation() {
        let ancestor = untrusted_acl_restricted_mask(false, true);
        assert_eq!(ancestor & FILE_GENERIC_READ.0, 0);
        for right in [
            FILE_WRITE_DATA.0,
            FILE_APPEND_DATA.0,
            FILE_WRITE_EA.0,
            FILE_WRITE_ATTRIBUTES.0,
            FILE_DELETE_CHILD.0,
            DELETE.0,
            WRITE_DAC.0,
            WRITE_OWNER.0,
            GENERIC_WRITE.0,
            GENERIC_ALL.0,
        ] {
            assert_ne!(ancestor & right, 0, "mutation right {right:#x}");
        }
        let private = untrusted_acl_restricted_mask(true, true);
        assert_ne!(private & FILE_READ_DATA.0, 0);
        assert_ne!(private & GENERIC_READ.0, 0);
    }

    /// A folder with the given access list above a private one, as `AppData` is above the settings.
    fn private_folder_below(above: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("AppData");
        let private = parent.join("Semwright").join("config");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("daemon.toml"), b"max_sessions = 4\n").unwrap();
        let user = crate::identity::current_user_sid().unwrap();
        let own = format!("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;{user})");
        let shared = format!("{own}{above}");
        for (path, access) in [
            (parent.clone(), &shared),
            (parent.join("Semwright"), &shared),
            (private.clone(), &own),
            (private.join("daemon.toml"), &own),
        ] {
            crate::paths::set_fixture_acl(&path, access);
        }
        (temp, private)
    }

    const ONE_APP: &str =
        "S-1-15-3-1111111111-2222222222-3333333333-444444444-555555555-666666666-777777777";

    #[test]
    fn an_installed_app_with_access_to_the_folders_above_does_not_stop_semwright() {
        // What a packaged desktop app leaves on AppData: on the folder and on what is inside it.
        let (_temp, private) =
            private_folder_below(&format!("(A;;FA;;;{ONE_APP})(A;OICIIO;GA;;;{ONE_APP})"));
        retain_private_setup_directory(&private).unwrap();
        let settings = read_owner_private_data_file(&private.join("daemon.toml"), 4096).unwrap();
        assert_eq!(settings, b"max_sessions = 4\n");
    }

    #[test]
    fn anyone_else_who_can_change_a_folder_above_is_refused_by_name() {
        for principal in [
            "S-1-1-0",                       // everyone
            "S-1-5-32-545",                  // users of this computer
            "S-1-5-21-1-2-3-1001",           // another account
            "S-1-15-2-1",                    // every app package
            "S-1-15-2-2",                    // every restricted app package
            "S-1-15-3-1",                    // a capability many apps have
            "S-1-15-3-1024-1-2-3-4-5-6-7-8", // a named capability
            "S-1-15-2-1111111111-2222222222-3333333333-444444444-555555555-666666666-777777777",
        ] {
            let (temp, private) = private_folder_below(&format!("(A;;FA;;;{principal})"));
            let error = retain_private_setup_directory(&private)
                .err()
                .unwrap_or_else(|| panic!("{principal} was accepted above the settings"));
            assert_eq!(error.code, ErrorCode::PermissionDenied);
            let folder = temp.path().join("AppData").display().to_string();
            assert!(error.message.contains(&folder), "{}", error.message);
            assert!(
                error.message.contains("untrusted principal ("),
                "{}",
                error.message
            );
        }
    }

    #[test]
    fn no_app_may_reach_the_private_folder_or_the_settings() {
        for target in ["", "daemon.toml"] {
            for rights in ["FA", "FR"] {
                let (_temp, private) = private_folder_below("");
                let user = crate::identity::current_user_sid().unwrap();
                crate::paths::set_fixture_acl(
                    &private.join(target),
                    &format!("D:P(A;;GA;;;SY)(A;;GA;;;{user})(A;;{rights};;;{ONE_APP})"),
                );
                let error = read_owner_private_data_file(&private.join("daemon.toml"), 4096)
                    .expect_err("an app could reach the settings");
                assert_eq!(error.code, ErrorCode::PermissionDenied, "{target} {rights}");
            }
        }
    }

    /// Settings as an earlier version left them: open to whoever may use `AppData`.
    fn inherited_settings(inherited: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let (temp, config) = private_folder_below("");
        let drivers = config.join("drivers");
        std::fs::create_dir(&drivers).unwrap();
        std::fs::write(drivers.join("one.toml"), b"one").unwrap();
        let user = crate::identity::current_user_sid().unwrap();
        for path in [
            config.join("daemon.toml"),
            drivers.join("one.toml"),
            drivers,
            config.clone(),
        ] {
            crate::paths::set_fixture_acl(
                &path,
                &format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{user}){inherited}"),
            );
        }
        (temp, config)
    }

    #[test]
    fn settings_that_others_could_only_read_are_closed_and_then_used() {
        // A sandbox group that may read, and the app package that has full control of AppData.
        let (_temp, config) =
            inherited_settings(&format!("(A;;0x1200a9;;;S-1-5-32-545)(A;;FA;;;{ONE_APP})"));
        let settings = config.join("daemon.toml");
        let manifest = config.join("drivers").join("one.toml");
        assert!(read_owner_private_data_file(&settings, 4096).is_err());
        close_own_directory(&config).unwrap();
        assert_eq!(
            read_owner_private_data_file(&settings, 4096).unwrap(),
            b"max_sessions = 4\n"
        );
        assert_eq!(
            read_owner_private_data_file(&manifest, 4096).unwrap(),
            b"one"
        );
        std::fs::write(config.join("later.toml"), b"later").unwrap();
        read_owner_private_data_file(&config.join("later.toml"), 4096).unwrap();
        close_own_directory(&config).unwrap();
    }

    #[test]
    fn settings_that_another_account_could_change_are_never_taken_as_the_owners() {
        for target in ["", "daemon.toml", "drivers", r"drivers\one.toml"] {
            let (_temp, config) = inherited_settings("(A;;0x1200a9;;;S-1-5-32-545)");
            let user = crate::identity::current_user_sid().unwrap();
            crate::paths::set_fixture_acl(
                &config.join(target),
                &format!("D:P(A;;FA;;;SY)(A;;FA;;;{user})(A;;0x1301bf;;;S-1-5-32-545)"),
            );
            let before = access_lists(&config);
            let error = close_own_directory(&config)
                .err()
                .unwrap_or_else(|| panic!("{target:?} was taken as the owner's"));
            assert_eq!(error.code, ErrorCode::PermissionDenied);
            assert_eq!(access_lists(&config), before, "{target:?}");
            read_owner_private_data_file(&config.join("daemon.toml"), 4096)
                .expect_err("the settings were used");
        }
    }

    /// The access lists of a folder and everything in it.
    fn access_lists(folder: &Path) -> String {
        let output = std::process::Command::new("icacls")
            .arg(folder)
            .arg("/t")
            .output()
            .unwrap();
        assert!(output.status.success(), "the access lists were not read");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn a_link_in_the_settings_is_refused_and_nothing_changes_on_either_side() {
        let (temp, config) = inherited_settings("(A;;0x1200a9;;;S-1-5-32-545)");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("other.txt"), b"other").unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(config.join("linked"))
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "fixture junction creation failed");
        let before = (access_lists(&config), access_lists(&outside));
        let error = close_own_directory(&config).expect_err("the link was followed");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert_eq!((access_lists(&config), access_lists(&outside)), before);
    }

    #[test]
    fn a_folder_that_becomes_a_link_after_it_was_opened_leads_nowhere_else() {
        let (temp, config) = inherited_settings("(A;;0x1200a9;;;S-1-5-32-545)");
        let drivers = config.join("drivers");
        let folder = open_folder(&drivers, (FILE_GENERIC_READ | WRITE_DAC).0).unwrap();
        // The names come from another folder, as they would through a link.
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("other.txt"), b"other").unwrap();
        let mut held = Vec::new();
        hold_own_entries(&folder, &outside, MAX_OWN_DEPTH, &mut held)
            .expect_err("an entry of another folder was opened");
        assert!(held.is_empty());
    }

    #[test]
    fn settings_that_a_program_is_writing_are_closed_once_it_ends() {
        let (_temp, config) = inherited_settings("(A;;0x1200a9;;;S-1-5-32-545)");
        let before = access_lists(&config);
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(config.join("daemon.toml"))
            .unwrap();
        close_own_directory(&config).expect_err("closed around a writer");
        assert_eq!(access_lists(&config), before);
        drop(writer);
        close_own_directory(&config).unwrap();
        read_owner_private_data_file(&config.join("daemon.toml"), 4096).unwrap();
    }

    #[test]
    fn a_program_that_one_installed_app_could_change_runs_and_any_other_is_refused() {
        let source = std::env::current_exe().unwrap();
        let bytes = std::fs::read(&source).unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("driver.exe");
        std::fs::copy(&source, &path).unwrap();
        let user = crate::identity::current_user_sid().unwrap();
        let grant = |principal: &str| {
            crate::paths::set_fixture_acl(
                &path,
                &format!("D:P(A;;FA;;;SY)(A;;FA;;;{user})(A;;FA;;;{principal})"),
            );
        };
        grant(ONE_APP);
        assert_eq!(WindowsVerifier.verify(&path, &digest).unwrap(), bytes);
        // The app could change it, so what it holds is still compared with the pinned digest.
        assert!(WindowsVerifier.verify(&path, &"0".repeat(64)).is_err());
        for principal in ["S-1-1-0", "S-1-5-32-545", "S-1-15-2-1", "S-1-15-3-1"] {
            grant(principal);
            let error = WindowsVerifier
                .verify(&path, &digest)
                .err()
                .unwrap_or_else(|| panic!("{principal} could change the program"));
            assert_eq!(error.code, ErrorCode::PermissionDenied);
        }
    }

    #[test]
    fn hardened_staged_executable_passes_acl_digest_and_pe_verification() {
        let source = std::env::current_exe().expect("current test executable");
        let bytes = std::fs::read(&source).expect("read current test executable");
        let dir = tempfile::tempdir().expect("temporary staging directory");
        let path = dir.path().join("semwright-trust-fixture.exe");
        std::fs::copy(&source, &path).expect("copy native PE fixture");

        // GitHub-hosted build directories intentionally inherit broader ACLs than Semwright
        // permits for staged executable bytes. Model the production staging boundary instead
        // of weakening the verifier to accommodate the runner workspace.
        let user = std::env::var("USERNAME").expect("Windows USERNAME");
        let principal = match std::env::var("USERDOMAIN") {
            Ok(domain) if !domain.is_empty() => format!(r"{domain}\{user}"),
            _ => user,
        };
        let acl = std::process::Command::new("icacls")
            .arg(&path)
            .arg("/inheritance:r")
            .arg("/grant:r")
            .arg(format!("{principal}:(F)"))
            .status()
            .expect("run icacls for hardened fixture");
        assert!(
            acl.success(),
            "icacls must establish the staged fixture DACL"
        );

        let digest = hex::encode(Sha256::digest(&bytes));
        let verified = WindowsVerifier
            .verify(&path, &digest)
            .expect("hardened staged Windows executable should satisfy trust policy");
        assert_eq!(verified, bytes);
    }

    #[test]
    fn authenticode_policy_allows_unsigned_pinned_bytes_but_rejects_broken_signatures() {
        assert!(require_authenticode_policy(AuthenticodeStatus::Trusted).is_ok());
        assert!(require_authenticode_policy(AuthenticodeStatus::Unsigned).is_ok());
        assert!(require_authenticode_policy(AuthenticodeStatus::ExplicitlyDistrusted).is_err());
        assert!(require_authenticode_policy(AuthenticodeStatus::Untrusted(-1)).is_err());
    }

    #[test]
    fn well_known_trusted_sids_are_distinct_and_nonempty() {
        let system = well_known_sid(WinLocalSystemSid).expect("SYSTEM sid");
        let admins = well_known_sid(WinBuiltinAdministratorsSid).expect("Administrators sid");
        assert!(!system.is_empty());
        assert!(!admins.is_empty());
        assert_ne!(system, admins);
    }

    #[test]
    fn windows_mount_preflight_rejects_parent_aliases() {
        let directory = tempfile::tempdir().expect("workspace directory");
        let child = directory.path().join("child");
        std::fs::create_dir(&child).expect("child directory");
        let aliased = child.join("..").join("child");
        let mount = Mount {
            source: aliased,
            class: MountClass::Workspace,
            logical_name: "fixture-data".into(),
            read_only: true,
            execute: false,
        };
        assert!(
            matches!(prepare_mount_grant(&mount), Err(error) if error.code == ErrorCode::PolicyDenied),
            "non-canonical parent aliases must fail closed"
        );
    }

    #[test]
    fn windows_mount_preflight_rejects_hardlinked_files() {
        let directory = tempfile::tempdir().expect("workspace directory");
        let source = directory.path().join("source.txt");
        let alias = directory.path().join("alias.txt");
        std::fs::write(&source, b"hardlink").expect("source file");
        std::fs::hard_link(&source, &alias).expect("hard link");
        let mount = Mount {
            source,
            class: MountClass::Workspace,
            logical_name: "fixture-data".into(),
            read_only: true,
            execute: false,
        };
        assert!(
            matches!(prepare_mount_grant(&mount), Err(error) if error.code == ErrorCode::PolicyDenied),
            "hard-linked files must not become AppContainer mounts"
        );
    }

    #[test]
    fn appcontainer_workspace_ace_is_verified_and_revoked() {
        let profile = AppContainerProfile::create(&[]).expect("AppContainer profile");
        let directory = tempfile::tempdir().expect("workspace directory");
        let mount = Mount {
            source: directory.path().to_path_buf(),
            class: MountClass::Workspace,
            logical_name: "fixture-data".into(),
            read_only: true,
            execute: false,
        };
        let prepared = prepare_mount_grant(&mount).expect("prepare workspace grant");
        assert!(
            !dacl_has_sid(&prepared.path, profile.sid).expect("initial workspace DACL"),
            "fresh unique AppContainer SID must not already own workspace authority"
        );

        let mut grant =
            WindowsMountGrant::grant(&prepared, profile.sid).expect("grant workspace authority");
        assert!(
            dacl_has_grant(
                &prepared.path,
                profile.sid,
                prepared.permissions,
                prepared.inheritance,
            )
            .expect("verify workspace grant"),
            "workspace grant must carry the requested rights and inheritance"
        );
        assert!(
            dacl_has_grant(
                &prepared.path,
                profile.sid,
                FILE_TRAVERSE.0,
                CONTAINER_INHERIT_ACE,
            )
            .expect("verify folder traverse grant"),
            "folders in the workspace grant must allow entering them"
        );
        let inherited_folder = directory.path().join("inherited");
        std::fs::create_dir(&inherited_folder).expect("create inherited folder");
        let inherited_folder = wide_null(inherited_folder.as_os_str()).expect("wide folder path");
        assert!(
            dacl_has_grant(
                &inherited_folder,
                profile.sid,
                FILE_TRAVERSE.0,
                CONTAINER_INHERIT_ACE,
            )
            .expect("verify inherited folder traverse"),
            "folders created under the workspace grant must allow entering them"
        );

        let inherited_file = directory.path().join("inherited.txt");
        std::fs::write(&inherited_file, b"inheritance").expect("create inherited fixture");
        let inherited_path = wide_null(inherited_file.as_os_str()).expect("wide inherited path");
        assert!(
            dacl_has_sid(&inherited_path, profile.sid).expect("verify inherited workspace ACE"),
            "files created under the active workspace grant must inherit the AppContainer SID"
        );
        for inheritance in [
            NO_INHERITANCE,
            CONTAINER_INHERIT_ACE,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        ] {
            assert!(
                !dacl_has_grant(&inherited_path, profile.sid, FILE_TRAVERSE.0, inheritance)
                    .expect("verify inherited file rights"),
                "the folder traverse right must never reach a file, where it means execute"
            );
        }

        grant.revoke().expect("revoke workspace authority");
        assert!(
            !dacl_has_sid(&prepared.path, profile.sid).expect("verify workspace revocation"),
            "workspace SID must be absent after revocation"
        );
        assert!(
            !dacl_has_sid(&inherited_path, profile.sid)
                .expect("verify inherited workspace revocation"),
            "revocation must remove inherited AppContainer authority from existing children"
        );
    }
}
