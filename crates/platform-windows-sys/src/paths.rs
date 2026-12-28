use semwright_platform_api::PlatformPaths;
use semwright_types::{Error, ErrorCode, Result};
use std::{
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, HLOCAL, LocalFree},
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            CreateDirectoryW, FILE_ATTRIBUTE_REPARSE_POINT, GetDiskFreeSpaceExW,
        },
        UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
        },
    },
    core::{HRESULT, HSTRING, PCWSTR, PWSTR},
};

/// Bytes the owner can still write where the folder `path` is.
pub fn free_space(path: &Path) -> Result<u64> {
    let mut available = 0u64;
    // SAFETY: the string outlives the call, and the only output points to a live local variable.
    unsafe {
        GetDiskFreeSpaceExW(
            &HSTRING::from(path.as_os_str()),
            Some(&mut available),
            None,
            None,
        )
    }
    .map_err(|_| Error::unavailable("The free space of the disk could not be read"))?;
    Ok(available)
}

fn known_folder(id: &windows::core::GUID) -> Result<PathBuf> {
    // SAFETY: documented known-folder GUID, current-user token (None), no retained caller pointers.
    let raw: PWSTR = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }
        .map_err(|_| Error::unavailable("Windows Known Folder lookup failed"))?;
    if raw.is_null() {
        return Err(Error::unavailable(
            "Windows Known Folder lookup returned null",
        ));
    }
    // SAFETY: the PWSTR was returned by the documented Known Folder API and remains allocated and valid until the matching CoTaskMemFree below.
    let value = unsafe { raw.to_string() }
        .map_err(|_| Error::new(ErrorCode::BackendFailed, "Known Folder path was invalid"))?;
    // SAFETY: SHGetKnownFolderPath returns CoTaskMem; Windows documents CoTaskMemFree. The
    // generated binding aliases this allocation to PWSTR; use CoTaskMemFree rather than LocalFree.
    unsafe {
        windows::Win32::System::Com::CoTaskMemFree(Some(raw.0.cast()));
    }
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(Error::invalid("Known Folder path is not absolute"));
    }
    Ok(path)
}

/// Validate a selected setup path without creating or changing any object.
pub fn validate_private_data_directory(path: &Path) -> Result<()> {
    crate::filesystem::safe_root_syntax(path)?;
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata)
                if !metadata.is_dir()
                    || metadata.file_type().is_symlink()
                    || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 =>
            {
                return Err(Error::new(
                    ErrorCode::PermissionDenied,
                    "Setup directory cannot contain files or reparse points",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub fn ensure_private_directory(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.file_type().is_symlink()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows private path must be a non-reparse directory",
        ));
    }
    // DACL/owner validation is performed by the Named Pipe and executable/file primitives at the
    // point where authority is consumed. Directory existence alone never grants authority.
    Ok(())
}

struct OwnedSecurityDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: SDDL conversion allocates the descriptor with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// Tighten a sensitive broker-owned directory to the current user plus LocalSystem.
///
/// The DACL is protected from parent inheritance and marks both ACEs inheritable so newly-created
/// capture artifacts inherit the same confidentiality boundary. No sensitive bytes are written
/// until this succeeds.
pub fn ensure_owner_only_directory(path: &Path) -> Result<()> {
    ensure_private_directory(path)?;
    let sid = crate::identity::current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;{sid})"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: input HSTRING remains live and output is LocalAlloc-owned on success.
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
            "Windows private-directory security descriptor creation failed",
        )
    })?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: path is NUL-terminated for this synchronous call and descriptor stays live.
    unsafe {
        windows::Win32::Security::SetFileSecurityW(
            windows::core::PCWSTR(wide.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    }
    .ok()
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Windows private-directory DACL could not be applied",
        )
    })?;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.file_type().is_symlink()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows private directory changed during DACL hardening",
        ));
    }
    Ok(())
}

/// Leave an open file or folder to the current user and LocalSystem, as the functions around this
/// one do for a path. The handle needs `WRITE_DAC`.
pub(crate) fn close_to_others(file: &std::fs::File, directory: bool) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    let failed = || {
        Error::new(
            ErrorCode::PermissionDenied,
            "Windows settings could not be closed to other accounts",
        )
    };
    let sid = crate::identity::current_user_sid()?;
    let inherit = if directory { "OICI" } else { "" };
    let sddl = HSTRING::from(format!("D:P(A;{inherit};GA;;;SY)(A;{inherit};GA;;;{sid})"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL input is live and the returned descriptor is LocalAlloc-owned.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &sddl,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .map_err(|_| failed())?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    // SAFETY: the file owns a live handle and the descriptor lives through the call.
    unsafe {
        windows::Win32::Security::SetKernelObjectSecurity(
            windows::Win32::Foundation::HANDLE(file.as_raw_handle()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    }
    .map_err(|_| failed())
}

/// Protect a single broker-owned ticket or lock file before any secret bytes
/// are read or written. Directory inheritance alone does not protect a file
/// that was already present before the directory was hardened.
pub fn ensure_owner_only_file(path: &Path) -> Result<()> {
    let check = || -> Result<()> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        {
            return Err(Error::new(
                ErrorCode::PermissionDenied,
                "Windows private file must be a regular non-reparse file",
            ));
        }
        Ok(())
    };
    check()?;
    let sid = crate::identity::current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL input is live and the returned descriptor is LocalAlloc-owned.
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
            "Private-file ACL creation failed",
        )
    })?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the path is terminated, the descriptor is live, and only the
    // current user and LocalSystem retain access (protected DACL).
    unsafe {
        windows::Win32::Security::SetFileSecurityW(
            windows::core::PCWSTR(wide.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    }
    .ok()
    .map_err(|_| {
        Error::new(
            ErrorCode::PermissionDenied,
            "Private-file ACL hardening failed",
        )
    })?;
    check()
}

/// Hold a synchronous Windows byte-range lock for the lifetime of the file
/// handle. Unlike std::fs::File::try_lock, this works with Rust 1.88 (MSRV).
/// Only use with a regular owner-protected synchronous file handle.
pub fn try_lock_session_file(file: &std::fs::File) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::{ERROR_LOCK_VIOLATION, HANDLE},
        Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx},
        System::IO::OVERLAPPED,
    };
    let mut overlapped = OVERLAPPED::default();
    // SAFETY: the OS handle stays live while the caller owns the file; the
    // synchronous call uses FAIL_IMMEDIATELY, so no pending I/O may retain
    // the stack OVERLAPPED pointer. Closing the handle releases the lock.
    let locked = unsafe {
        LockFileEx(
            HANDLE(file.as_raw_handle()),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            None,
            1,
            0,
            &mut overlapped,
        )
    };
    match locked {
        Ok(()) => Ok(true),
        Err(error) if error.code() == ERROR_LOCK_VIOLATION.to_hresult() => Ok(false),
        Err(_) => Err(Error::new(
            ErrorCode::BackendFailed,
            "Windows session ticket lock failed",
        )),
    }
}

fn create_private_child(path: &Path) -> Result<()> {
    let sid = crate::identity::current_user_sid()?;
    let sddl = HSTRING::from(format!("D:P(A;OICI;GA;;;SY)(A;OICI;GA;;;{sid})"));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: SDDL input and the writable descriptor pointer remain valid for this call.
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
            "Windows private-child security descriptor creation failed",
        )
    })?;
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.0,
        bInheritHandle: Default::default(),
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: path, security attributes and descriptor live through this synchronous call.
    match unsafe { CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&attrs)) } {
        Ok(()) => Ok(()),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_ALREADY_EXISTS.0) => Ok(()),
        Err(_) => Err(Error::new(
            ErrorCode::PermissionDenied,
            "Windows private data child directory could not be created",
        )),
    }
}

/// Validate an owner-selected root and create only missing private data children.
pub fn selected_data_paths(root: &Path) -> Result<PlatformPaths> {
    // Retain the root and its ancestry until every existing/new child is validated.
    let _root_guard = crate::launch::retain_private_setup_directory(root)?;
    let paths = PlatformPaths {
        runtime: root.join("runtime"),
        state: root.join("state"),
        config: root.join("config"),
        cache: root.join("cache"),
    };
    let mut retained = Vec::new();
    let mut missing = Vec::new();
    // Reject insecure existing children before creating any missing sibling.
    for path in [&paths.runtime, &paths.state, &paths.config, &paths.cache] {
        validate_private_data_directory(path)?;
        match std::fs::symlink_metadata(path) {
            Ok(_) => retained.push(crate::launch::retain_private_setup_directory(path)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(path),
            Err(error) => return Err(error.into()),
        }
    }
    for path in missing {
        create_private_child(path)?;
        // A competing creator is never overwritten or hardened: it must pass the same check.
        retained.push(crate::launch::retain_private_setup_directory(path)?);
    }
    Ok(paths)
}

fn paths_with_selected_root(
    selected: Option<&Path>,
    defaults: impl FnOnce() -> Result<(PathBuf, PathBuf)>,
) -> Result<PlatformPaths> {
    if let Some(root) = selected {
        return selected_data_paths(root);
    }
    let (local, roaming) = defaults()?;
    let local = local.join("Semwright");
    let roaming = roaming.join("Semwright");
    let paths = PlatformPaths {
        runtime: local.join("runtime"),
        state: local.join("state"),
        config: roaming.join("config"),
        cache: local.join("cache"),
    };
    for path in [&paths.runtime, &paths.state, &paths.config, &paths.cache] {
        ensure_private_directory(path)?;
    }
    // If it cannot be closed, whoever reads the settings refuses them and says why.
    if let Err(error) = crate::launch::close_own_directory(&paths.config) {
        tracing::warn!("The settings folder is still open to others: {error}");
    }
    Ok(paths)
}

pub fn paths() -> Result<PlatformPaths> {
    let selected = std::env::var_os("SEMWRIGHT_DATA_DIR");
    paths_with_selected_root(selected.as_deref().map(Path::new), || {
        Ok((
            known_folder(&FOLDERID_LocalAppData)?,
            known_folder(&FOLDERID_RoamingAppData)?,
        ))
    })
}

/// Replace the access list of a folder or file that a test owns.
#[cfg(test)]
pub(crate) fn set_fixture_acl(path: &Path, sddl: &str) {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: test fixture input and descriptor output live for the conversion call.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .unwrap();
    let descriptor = OwnedSecurityDescriptor(descriptor);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: path and descriptor stay live while updating this test-owned path.
    unsafe {
        windows::Win32::Security::SetFileSecurityW(
            windows::core::PCWSTR(wide.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    }
    .ok()
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_folders(temp: &Path) -> (PathBuf, PathBuf) {
        (temp.join("local"), temp.join("roaming"))
    }

    fn selected_paths(selected: &Path, temp: &Path) -> Result<PlatformPaths> {
        paths_with_selected_root(Some(selected), || Ok(default_folders(temp)))
    }

    fn acl(path: &Path) -> Vec<u8> {
        let output = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success(), "fixture ACL observation failed");
        output.stdout
    }

    fn set_non_inheritable_fixture_acl(path: &Path) {
        let sid = crate::identity::current_user_sid().unwrap();
        set_fixture_acl(path, &format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})"));
    }

    #[test]
    fn data_root_creates_private_children_without_rewriting_existing_acl() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        ensure_owner_only_directory(&root).unwrap();
        let state = root.join("state");
        ensure_owner_only_directory(&state).unwrap();
        std::fs::write(state.join("keep"), b"owner bytes").unwrap();
        let before = acl(&state);
        let paths = selected_paths(&root, temp.path()).unwrap();
        assert_eq!(paths.runtime, root.join("runtime"));
        assert_eq!(paths.state, state);
        assert_eq!(paths.config, root.join("config"));
        assert_eq!(paths.cache, root.join("cache"));
        for path in [&paths.runtime, &paths.state, &paths.config, &paths.cache] {
            crate::launch::retain_private_setup_directory(path).unwrap();
        }
        assert_eq!(std::fs::read(state.join("keep")).unwrap(), b"owner bytes");
        assert_eq!(acl(&state), before);
        let (local, roaming) = default_folders(temp.path());
        assert!(!local.join("Semwright").exists());
        assert!(!roaming.join("Semwright").exists());
    }

    #[test]
    fn data_root_creates_private_children_when_root_has_no_inheritable_aces() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        ensure_owner_only_directory(&root).unwrap();
        set_non_inheritable_fixture_acl(&root);
        let before = acl(&root);
        let displayed = String::from_utf8_lossy(&before);
        assert!(
            !displayed.contains("(OI)") && !displayed.contains("(CI)"),
            "fixture still has inheritable ACEs: {displayed}"
        );
        let paths = selected_paths(&root, temp.path()).unwrap();
        assert_eq!(paths.runtime, root.join("runtime"));
        for path in [&paths.runtime, &paths.state, &paths.config, &paths.cache] {
            crate::launch::retain_private_setup_directory(path).unwrap();
        }
        assert_eq!(acl(&root), before, "root ACL must remain unchanged");
    }

    #[test]
    fn default_settings_folder_is_closed_to_others() {
        let temp = tempfile::tempdir().unwrap();
        let user = crate::identity::current_user_sid().unwrap();
        // The user's own folder, where a sandbox group may read.
        let (local, roaming) = default_folders(temp.path());
        std::fs::create_dir(&roaming).unwrap();
        set_fixture_acl(
            &roaming,
            &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{user})(A;OICI;0x1200a9;;;S-1-5-32-545)"),
        );
        let config = roaming.join("Semwright").join("config");
        std::fs::create_dir_all(&config).unwrap();
        let settings = config.join("daemon.toml");
        std::fs::write(&settings, b"max_sessions = 4\n").unwrap();
        assert!(crate::launch::read_owner_private_data_file(&settings, 4096).is_err());
        let paths =
            paths_with_selected_root(None, || Ok((local.clone(), roaming.clone()))).unwrap();
        assert_eq!(paths.config, config);
        crate::launch::read_owner_private_data_file(&settings, 4096).unwrap();
    }

    #[test]
    fn data_root_missing_is_rejected_without_creating_or_falling_back() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("missing");
        let result = selected_paths(&root, temp.path());
        assert!(!root.exists());
        let error = result.expect_err("missing explicit root must fail closed");
        assert!(matches!(
            error.code,
            ErrorCode::Unavailable | ErrorCode::PermissionDenied
        ));
        let (local, roaming) = default_folders(temp.path());
        assert!(!local.join("Semwright").exists());
        assert!(!roaming.join("Semwright").exists());
    }

    #[test]
    fn data_root_refuses_insecure_existing_child_without_changing_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        ensure_owner_only_directory(&root).unwrap();
        let state = root.join("state");
        ensure_owner_only_directory(&state).unwrap();
        let keep = state.join("keep");
        std::fs::write(&keep, b"owner bytes").unwrap();
        let status = std::process::Command::new("icacls")
            .arg(&state)
            .args(["/grant", "*S-1-1-0:(RX)"])
            .status()
            .unwrap();
        assert!(status.success(), "fixture ACL modification failed");
        let before = acl(&state);
        let result = selected_paths(&root, temp.path());
        assert_eq!(std::fs::read(&keep).unwrap(), b"owner bytes");
        assert_eq!(acl(&state), before, "existing ACL must remain unchanged");
        let error = result.expect_err("insecure child must be refused");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(
            error.message.contains(&state.display().to_string()),
            "the refused folder is named: {}",
            error.message
        );
        assert!(!root.join("runtime").exists());
        assert!(!root.join("config").exists());
        assert!(!root.join("cache").exists());
    }

    #[test]
    fn data_root_refuses_insecure_root_without_changing_acl_or_creating_children() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        ensure_owner_only_directory(&root).unwrap();
        let status = std::process::Command::new("icacls")
            .arg(&root)
            .args(["/grant", "*S-1-1-0:(RX)"])
            .status()
            .unwrap();
        assert!(status.success(), "fixture ACL modification failed");
        let before = acl(&root);
        let result = selected_paths(&root, temp.path());
        assert_eq!(
            acl(&root),
            before,
            "existing root ACL must remain unchanged"
        );
        let error = result.expect_err("insecure root must be refused");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        for name in ["runtime", "state", "config", "cache"] {
            assert!(!root.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn data_root_rejects_relative_and_ambiguous_spelling() {
        for value in [
            "relative",
            r"C:\",
            r"\\server\share\data",
            r"\\?\C:\data",
            r"C:\data:stream",
            r"C:\COM¹",
            r"C:\folder\..\data",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let result = selected_paths(Path::new(value), temp.path());
            assert!(result.is_err(), "unsafe root was accepted: {value}");
            let (local, roaming) = default_folders(temp.path());
            assert!(!local.join("Semwright").exists());
            assert!(!roaming.join("Semwright").exists());
        }
    }

    #[test]
    fn data_root_rejects_junction_ancestor_without_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let selected = outside.join("owner-data");
        ensure_owner_only_directory(&selected).unwrap();
        let link = temp.path().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success(), "fixture junction creation failed");
        let result = selected_paths(&link.join("owner-data"), temp.path());
        std::fs::remove_dir(&link).unwrap();
        let error = result.expect_err("junction ancestry must be refused");
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(!selected.join("runtime").exists());
        let (local, roaming) = default_folders(temp.path());
        assert!(!local.join("Semwright").exists());
        assert!(!roaming.join("Semwright").exists());
    }

    #[test]
    fn data_root_absent_keeps_platform_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let (local, roaming) = default_folders(temp.path());
        let paths =
            paths_with_selected_root(None, || Ok((local.clone(), roaming.clone()))).unwrap();
        assert_eq!(paths.runtime, local.join("Semwright/runtime"));
        assert_eq!(paths.state, local.join("Semwright/state"));
        assert_eq!(paths.cache, local.join("Semwright/cache"));
        assert_eq!(paths.config, roaming.join("Semwright/config"));
    }

    #[test]
    #[ignore = "Hosted isolation required: a broken override may touch runner Known Folders"]
    fn selected_data_environment_real_process() {
        assert_eq!(
            std::env::var("GITHUB_ACTIONS").ok().as_deref(),
            Some("true")
        );
        if std::env::var_os("SEMWRIGHT_TEST_DATA_ROOT_PROBE").is_some() {
            let root = PathBuf::from(std::env::var_os("SEMWRIGHT_DATA_DIR").unwrap());
            let paths = paths().unwrap();
            assert_eq!(paths.runtime, root.join("runtime"));
            assert_eq!(paths.state, root.join("state"));
            assert_eq!(paths.config, root.join("config"));
            assert_eq!(paths.cache, root.join("cache"));
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("owner-data");
        ensure_owner_only_directory(&root).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "paths::tests::selected_data_environment_real_process",
                "--ignored",
                "--exact",
                "--nocapture",
            ])
            .env("SEMWRIGHT_DATA_DIR", &root)
            .env("SEMWRIGHT_TEST_DATA_ROOT_PROBE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated data-root process failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
