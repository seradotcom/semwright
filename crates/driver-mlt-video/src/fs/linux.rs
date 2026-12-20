//! Linux backend: openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | ...) beneath
//! the retained directory descriptor, renameat2(RENAME_NOREPLACE) publication.
use crate::{Error, Result};
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
};

const O_CLOEXEC: i32 = libc::O_CLOEXEC;
const O_NOFOLLOW: i32 = libc::O_NOFOLLOW;
const O_NONBLOCK: i32 = libc::O_NONBLOCK;
const O_DIRECTORY: i32 = libc::O_DIRECTORY;
const O_CREAT: i32 = libc::O_CREAT;
const O_EXCL: i32 = libc::O_EXCL;
const O_WRONLY: i32 = libc::O_WRONLY;
const SYS_OPENAT2: isize = libc::SYS_openat2 as isize;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

unsafe extern "C" {
    fn syscall(number: isize, ...) -> isize;
    fn renameat2(
        olddir: i32,
        old: *const std::ffi::c_char,
        newdir: i32,
        new: *const std::ffi::c_char,
        flags: u32,
    ) -> i32;
    fn unlinkat(dir: i32, path: *const std::ffi::c_char, flags: i32) -> i32;
    fn fsync(fd: i32) -> i32;
}

/// What a confined open beneath a retained directory is for.
#[derive(Clone, Copy, Debug)]
pub enum Access {
    /// Observe whether any entry exists; never reads a FIFO or device.
    Probe,
    Directory,
    ReadFile,
    /// Exclusive creation of a new private regular file.
    CreateNew,
    /// An existing regular file whose permissions are made read-only.
    SealFile,
}

fn cname(path: &str) -> Result<CString> {
    CString::new(path).map_err(|_| Error::invalid("NUL in path"))
}

pub fn beneath(dir: &File, path: &str, access: Access) -> Result<File> {
    let (flags, mode) = match access {
        Access::Probe => (libc::O_PATH | O_NOFOLLOW, 0u32),
        Access::Directory => (O_DIRECTORY | O_NOFOLLOW, 0),
        Access::ReadFile | Access::SealFile => (O_NONBLOCK, 0),
        Access::CreateNew => (O_WRONLY | O_CREAT | O_EXCL, 0o600),
    };
    let name = cname(path)?;
    let how = OpenHow {
        flags: (flags | O_CLOEXEC) as u64,
        mode: u64::from(mode),
        resolve: 0x0f,
    };
    // SAFETY: live directory FD, NUL-terminated path and correctly sized repr(C) arguments.
    let fd = unsafe {
        syscall(
            SYS_OPENAT2,
            dir.as_raw_fd(),
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        return Err(Error::new(
            if e.kind() == std::io::ErrorKind::NotFound {
                "NotFound"
            } else {
                "PermissionDenied"
            },
            "Confined open denied; unsupported openat2 also fails closed",
        ));
    }
    // SAFETY: a successful openat2 returns a new, uniquely owned file descriptor.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

pub fn open_root(path: &Path) -> Result<File> {
    if !path.is_absolute() || path == Path::new("/") || std::fs::canonicalize(path)? != path {
        return Err(Error::new(
            "PermissionDenied",
            "Owner grant must be an explicit canonical directory",
        ));
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        .open(path)?;
    if !dir.metadata()?.is_dir() {
        return Err(Error::invalid("Grant is not a directory"));
    }
    Ok(dir)
}

pub fn create_directory(parent: &File, name: &str) -> Result<()> {
    let name = cname(name)?;
    // SAFETY: the parent is reached only by openat2 beneath the granted FD;
    // mkdirat is exclusive and does not follow an existing final symlink.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        let error = std::io::Error::last_os_error();
        return Err(if error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::new("Conflict", "Owned original directory already exists")
        } else {
            error.into()
        });
    }
    Ok(())
}

pub fn private_directory(dir: &File) -> Result<bool> {
    Ok(dir.metadata()?.mode() & 0o777 == 0o700)
}

pub fn identity(file: &File) -> Result<(u64, u64)> {
    let metadata = file.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

pub fn link_count(file: &File) -> Result<u64> {
    Ok(file.metadata()?.nlink())
}

/// Read-only free-space preflight on the exact existing output parent.
pub fn available_bytes(parent: &File, _root: &Path) -> Result<u64> {
    let mut raw = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: parent pins an open directory; fstatvfs initializes the struct on success.
    if unsafe { libc::fstatvfs(parent.as_raw_fd(), raw.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: the successful fstatvfs call above initialized every field of raw.
    let observed = unsafe { raw.assume_init() };
    let block = u128::from(observed.f_frsize);
    if block == 0 {
        return Err(Error::new(
            "Unavailable",
            "Filesystem block size unavailable",
        ));
    }
    u128::from(observed.f_bavail)
        .checked_mul(block)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or_else(|| Error::limit("Filesystem available-byte overflow"))
}

/// renameat2(RENAME_NOREPLACE) of our temporary basename within one parent.
pub fn rename_no_replace(parent: &File, temporary: &str, _file: &File, name: &str) -> Result<()> {
    let temp_c = cname(temporary)?;
    let name_c = cname(name)?;
    // SAFETY: both names are live C strings, FDs pin the same parent; NOREPLACE never follows or overwrites a target.
    if unsafe {
        renameat2(
            parent.as_raw_fd(),
            temp_c.as_ptr(),
            parent.as_raw_fd(),
            name_c.as_ptr(),
            1,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn sync_directory(dir: &File) -> Result<()> {
    // SAFETY: dir is an open directory FD suitable for fsync.
    if unsafe { fsync(dir.as_raw_fd()) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub fn discard_temporary(parent: &File, temporary: &str, _file: &File) {
    if let Ok(temp_c) = cname(temporary) {
        // SAFETY: unlink only our random basename relative to the pinned parent; target output is never removed.
        unsafe { unlinkat(parent.as_raw_fd(), temp_c.as_ptr(), 0) };
    }
}

pub fn path_names_directory(dir: &File, path: &Path) -> Result<bool> {
    let pinned = dir.metadata()?;
    let actual = std::fs::symlink_metadata(path)?;
    Ok(actual.is_dir()
        && !actual.file_type().is_symlink()
        && std::fs::canonicalize(path)? == path
        && (actual.dev(), actual.ino()) == (pinned.dev(), pinned.ino()))
}

pub fn create_private_directory(path: &Path) -> Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub fn create_private_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW | O_CLOEXEC)
        .open(path)?)
}

pub fn seal_file(file: &File) -> Result<()> {
    file.set_permissions(std::fs::Permissions::from_mode(0o400))?;
    Ok(())
}

pub fn seal_path(path: &Path) -> Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400))?;
    Ok(())
}

/// Identity plus every change-visible timestamp of an open file.
pub fn fingerprint(file: &File) -> Result<[i128; 7]> {
    let m = file.metadata()?;
    Ok([
        i128::from(m.dev()),
        i128::from(m.ino()),
        i128::from(m.len()),
        i128::from(m.mtime()),
        i128::from(m.mtime_nsec()),
        i128::from(m.ctime()),
        i128::from(m.ctime_nsec()),
    ])
}
