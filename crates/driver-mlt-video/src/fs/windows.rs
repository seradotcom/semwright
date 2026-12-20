//! Windows backend: every component is opened with NtCreateFile relative to the
//! previously retained directory HANDLE and FILE_OPEN_REPARSE_POINT, and every
//! reparse point is refused. Publication renames our own temporary HANDLE
//! relative to the pinned parent with ReplaceIfExists = false.
//!
//! The Driver runs inside the Semwright AppContainer (LPAC) sandbox, which grants
//! access only to the Host-delegated directories. POSIX mode bits do not exist
//! here: privacy of created entries is the inherited grant ACL, not mode 0700.
use crate::{Error, Result};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    mem::{offset_of, size_of},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path},
};
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN,
            FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
            FileRenameInformation, NTCREATEFILE_CREATE_DISPOSITION, NTCREATEFILE_CREATE_OPTIONS,
            NtCreateFile, NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            HANDLE, INVALID_HANDLE_VALUE, NTSTATUS, OBJ_CASE_INSENSITIVE,
            STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
            STATUS_OBJECT_PATH_NOT_FOUND, UNICODE_STRING,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_INFO,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
            FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_MODE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
            FileBasicInfo, FileDispositionInfo, GetDiskFreeSpaceExW, GetFileInformationByHandle,
            GetFileInformationByHandleEx, SYNCHRONIZE, SetFileInformationByHandle,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

/// What a confined open beneath a retained directory is for.
#[derive(Clone, Copy, Debug)]
pub enum Access {
    /// Observe whether any entry exists, including a reparse point.
    Probe,
    Directory,
    ReadFile,
    /// Exclusive creation of a new regular file, renameable by its own HANDLE.
    CreateNew,
    /// An existing regular file whose read-only attribute is set.
    SealFile,
}

const SHARE_ALL: FILE_SHARE_MODE = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}

fn information(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: zeroed is a valid bit pattern for this plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a live kernel handle and `info` is writable for the call.
    if unsafe { GetFileInformationByHandle(handle(file), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(info)
}

fn is_reparse(info: &BY_HANDLE_FILE_INFORMATION) -> bool {
    info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn is_directory(info: &BY_HANDLE_FILE_INFORMATION) -> bool {
    info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
}

fn denied(message: &'static str) -> Error {
    Error::new("PermissionDenied", message)
}

fn status_error(status: NTSTATUS) -> Error {
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        Error::new("NotFound", "Confined entry does not exist")
    } else if status == STATUS_OBJECT_NAME_COLLISION {
        Error::new("Conflict", "Confined entry already exists")
    } else {
        denied("Confined open denied; reparse points and foreign objects fail closed")
    }
}

fn reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && matches!(
            &stem[3..],
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        ))
}

/// Windows-only component rules on top of the portable relative-path checks:
/// no alternate data streams, reserved device names or trailing dot/space.
fn validate_component(name: &str) -> Result<()> {
    if name.is_empty()
        || name.encode_utf16().count() > 255
        || name.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
        || name.ends_with(['.', ' '])
        || reserved_device(name)
    {
        return Err(denied(
            "Windows path component is reserved, ambiguous or names a data stream",
        ));
    }
    Ok(())
}

fn open_relative(
    parent: &File,
    name: &str,
    access: u32,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
    share: FILE_SHARE_MODE,
) -> Result<File> {
    validate_component(name)?;
    let mut wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let bytes = u16::try_from(wide.len() * 2)
        .map_err(|_| Error::invalid("Windows path component exceeds the Unicode budget"))?;
    let unicode = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: handle(parent),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut raw: HANDLE = std::ptr::null_mut();
    // SAFETY: zeroed is a valid initial IO_STATUS_BLOCK.
    let mut io_status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: parent is a live directory HANDLE; the UTF-16 buffer, UNICODE_STRING,
    // OBJECT_ATTRIBUTES and IO_STATUS_BLOCK stay alive for this synchronous call.
    let status = unsafe {
        NtCreateFile(
            &mut raw,
            access | SYNCHRONIZE,
            &attributes,
            &mut io_status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(status_error(status));
    }
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(Error::new(
            "BackendFailed",
            "Windows relative open returned an invalid handle",
        ));
    }
    // SAFETY: a successful NtCreateFile returned a fresh HANDLE owned by the caller.
    Ok(unsafe { File::from_raw_handle(raw as _) })
}

fn directory_access(write: bool) -> u32 {
    // No FILE_TRAVERSE: a read-only grant carries FILE_GENERIC_READ only, and
    // the sandbox token bypasses traverse checks for relative opens.
    let base = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    if write {
        base | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY
    } else {
        base
    }
}

/// A traversed directory: writable when the grant allows it, else read-only.
fn open_directory(parent: &File, name: &str) -> Result<File> {
    let open = |write| {
        open_relative(
            parent,
            name,
            directory_access(write),
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            SHARE_ALL,
        )
    };
    let dir = match open(true) {
        Err(error) if error.code == "PermissionDenied" => open(false)?,
        other => other?,
    };
    let info = information(&dir)?;
    if is_reparse(&info) || !is_directory(&info) {
        return Err(denied(
            "Confined path crosses a reparse point or a non-directory",
        ));
    }
    Ok(dir)
}

pub fn beneath(dir: &File, path: &str, access: Access) -> Result<File> {
    let mut components = path.split('/').collect::<Vec<_>>();
    let leaf = components
        .pop()
        .ok_or_else(|| Error::invalid("Missing confined path"))?;
    let mut held: Option<File> = None;
    for name in components {
        let next = open_directory(held.as_ref().unwrap_or(dir), name)?;
        held = Some(next);
    }
    let parent = held.as_ref().unwrap_or(dir);
    let file = match access {
        Access::Probe => {
            return open_relative(parent, leaf, FILE_READ_ATTRIBUTES, FILE_OPEN, 0, SHARE_ALL);
        }
        Access::Directory => return open_directory(parent, leaf),
        Access::ReadFile => open_relative(
            parent,
            leaf,
            FILE_GENERIC_READ,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            SHARE_ALL,
        )?,
        Access::CreateNew => open_relative(
            parent,
            leaf,
            FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            FILE_SHARE_READ,
        )
        .map_err(|error| {
            if error.code == "NotFound" {
                error
            } else {
                denied("Confined exclusive create denied")
            }
        })?,
        Access::SealFile => open_relative(
            parent,
            leaf,
            FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            SHARE_ALL,
        )?,
    };
    let info = information(&file)?;
    if is_reparse(&info) || is_directory(&info) {
        return Err(denied("Confined file is a reparse point or a directory"));
    }
    Ok(file)
}

fn open_path_no_reparse(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY | SYNCHRONIZE)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = information(&file)?;
    if is_reparse(&info) || !is_directory(&info) {
        return Err(denied(
            "Owner grant must be a real directory, not a reparse point",
        ));
    }
    Ok(file)
}

/// Inside the LPAC sandbox the ancestors of a grant are not readable, so the
/// grant itself is opened directly and pinned by HANDLE. The Host already
/// retained and verified the grant path before delegating it.
pub fn open_root(path: &Path) -> Result<File> {
    let mut parts = path.components();
    let anchored = matches!(parts.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        && matches!(parts.next(), Some(Component::RootDir));
    let mut depth = 0usize;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(denied(
                "Owner grant must be an explicit directory without traversal",
            ));
        };
        validate_component(&name.to_string_lossy())?;
        depth += 1;
    }
    if !anchored || depth == 0 {
        return Err(denied(
            "Owner grant must be an explicit drive-absolute directory",
        ));
    }
    open_path_no_reparse(path)
}

pub fn create_directory(parent: &File, name: &str) -> Result<()> {
    open_relative(
        parent,
        name,
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
        FILE_CREATE,
        FILE_DIRECTORY_FILE,
        SHARE_ALL,
    )
    .map(drop)
    .map_err(|error| {
        if error.code == "Conflict" {
            Error::new("Conflict", "Owned original directory already exists")
        } else {
            error
        }
    })
}

/// No POSIX mode on Windows: a created directory inherits the grant's ACL,
/// which the sandbox restricts to this AppContainer and the owner.
pub fn private_directory(dir: &File) -> Result<bool> {
    let info = information(dir)?;
    Ok(is_directory(&info) && !is_reparse(&info))
}

pub fn identity(file: &File) -> Result<(u64, u64)> {
    let info = information(file)?;
    Ok((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

pub fn link_count(file: &File) -> Result<u64> {
    Ok(u64::from(information(file)?.nNumberOfLinks))
}

/// Free bytes available to this caller on the volume holding `parent`. Every
/// confined directory is reached without crossing a reparse point (mount points
/// included), so it shares the volume of the grant root it was opened beneath.
pub fn available_bytes(_parent: &File, root: &Path) -> Result<u64> {
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    // SAFETY: wide is NUL-terminated and outlives the call; optional outputs are null.
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(available)
}

/// Rename our own temporary HANDLE to `name` in the same pinned parent,
/// never replacing an existing entry.
pub fn rename_no_replace(parent: &File, _temporary: &str, file: &File, name: &str) -> Result<()> {
    validate_component(name)?;
    let wide: Vec<u16> = OsStr::new(name).encode_wide().collect();
    let header = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let total = (header + wide.len() * 2).max(size_of::<FILE_RENAME_INFORMATION>());
    let mut storage = vec![0usize; total.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    // SAFETY: zeroed is a valid initial IO_STATUS_BLOCK.
    let mut io_status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: storage is pointer-aligned and sized for the header plus every UTF-16
    // unit; both HANDLEs stay live for this synchronous call.
    let status = unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = handle(parent);
        (*info).FileNameLength = (wide.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(wide.as_ptr(), (*info).FileName.as_mut_ptr(), wide.len());
        NtSetInformationFile(
            handle(file),
            &mut io_status,
            storage.as_ptr().cast(),
            total as u32,
            FileRenameInformation,
        )
    };
    if status < 0 {
        return Err(status_error(status));
    }
    Ok(())
}

/// NTFS journals directory metadata; a directory HANDLE without write access
/// cannot be flushed, so the rename's own completion is the durability point.
pub fn sync_directory(_dir: &File) -> Result<()> {
    Ok(())
}

pub fn discard_temporary(_parent: &File, _temporary: &str, file: &File) {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: file is our live temporary HANDLE (opened with DELETE) and the
    // disposition buffer is correctly sized; the target output is never touched.
    unsafe {
        SetFileInformationByHandle(
            handle(file),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
}

pub fn path_names_directory(dir: &File, path: &Path) -> Result<bool> {
    let actual = match open_path_no_reparse(path) {
        Ok(actual) => actual,
        Err(error) if error.code == "PermissionDenied" => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(identity(&actual)? == identity(dir)?)
}

pub fn create_private_directory(path: &Path) -> Result<()> {
    std::fs::create_dir(path)?;
    Ok(())
}

pub fn create_private_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?)
}

pub fn seal_file(file: &File) -> Result<()> {
    // SAFETY: zeroed is a valid FILE_BASIC_INFO to be filled by the query.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: file is a live HANDLE with read/write-attribute access and basic is
    // a correctly sized in/out buffer for both calls.
    unsafe {
        if GetFileInformationByHandleEx(
            handle(file),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        basic.FileAttributes |= FILE_ATTRIBUTE_READONLY;
        if SetFileInformationByHandle(
            handle(file),
            FileBasicInfo,
            (&basic as *const FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn seal_path(path: &Path) -> Result<()> {
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

/// Identity plus every change-visible timestamp of an open file.
pub fn fingerprint(file: &File) -> Result<[i128; 7]> {
    let (volume, index) = identity(file)?;
    // SAFETY: zeroed is a valid FILE_BASIC_INFO to be filled by the query.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: file is a live HANDLE and basic is a correctly sized output buffer.
    if unsafe {
        GetFileInformationByHandleEx(
            handle(file),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok([
        i128::from(volume),
        i128::from(index),
        i128::from(file.metadata()?.len()),
        i128::from(basic.LastWriteTime),
        0,
        i128::from(basic.ChangeTime),
        0,
    ])
}

/// A Host-sealed tool: drive-absolute, not a reparse point, a single-link
/// regular PE image within the 64 MiB budget, whose bytes match the pin.
/// Ownership and mode bits have no Windows meaning; the Host seals the copy.
pub fn verify_tool(path: &Path, sha256: &str) -> Result<File> {
    use std::io::{Read, Seek, SeekFrom};
    if !path.is_absolute() || !crate::hash::valid_digest(sha256) {
        return Err(denied(
            "Tool must have an absolute path and lowercase SHA-256 pin",
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = information(&file)?;
    if is_reparse(&info) || is_directory(&info) {
        return Err(denied("Pinned tool must be a regular file"));
    }
    if info.nNumberOfLinks != 1 {
        return Err(denied("Pinned tool must have exactly one hard link"));
    }
    if file.metadata()?.len() > 64 * 1024 * 1024 {
        return Err(denied("Pinned tool must not exceed 64 MiB"));
    }
    let mut magic = [0; 2];
    file.read_exact(&mut magic)?;
    if &magic != b"MZ" {
        return Err(Error::invalid("Pinned tool is not a PE image"));
    }
    file.seek(SeekFrom::Start(0))?;
    let (actual, _) = crate::hash::reader_hash(&mut file, 64 * 1024 * 1024)?;
    if actual != sha256 {
        return Err(denied("Tool digest changed"));
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}
