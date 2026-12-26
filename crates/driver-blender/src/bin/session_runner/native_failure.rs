//! Keep an owned log tail before session cleanup; public diagnostics omit text/paths.
use semwright_types::{NativeDiagnostic, NativeFailurePhase, NativeFailureReason};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::{
    fd::{AsRawFd, FromRawFd},
    unix::{fs::FileExt, process::ExitStatusExt},
};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    process::ExitStatus,
};

pub const MAX_LOG_TAIL: usize = 8192;

#[cfg(unix)]
fn private_audit_dir(workspace: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(workspace)?;
    let name = c".semwright-native-failures";
    // SAFETY: the owned directory descriptor and fixed NUL-terminated child name
    // remain live for mkdirat. The inherited sandbox still applies.
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    if rc != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat receives the same live descriptor and fixed child name.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returned a new descriptor owned by this function.
    let dir = unsafe { File::from_raw_fd(fd) };
    use std::os::unix::fs::MetadataExt;
    let metadata = dir.metadata()?;
    // SAFETY: geteuid takes no arguments and only reads the process identity.
    let uid = unsafe { libc::geteuid() };
    if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Native audit directory is not private and owned",
        ));
    }
    Ok(dir)
}

/// Windows: the audit directory inherits the workspace grant's owner-only DACL. It must be a
/// real directory, never a reparse point planted in the workspace.
#[cfg(windows)]
fn private_audit_dir(workspace: &Path) -> io::Result<std::path::PathBuf> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let path = workspace.join(".semwright-native-failures");
    match std::fs::create_dir(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let attributes = std::fs::OpenOptions::new()
        .access_mode(0x80)
        .custom_flags(0x0020_0000 | 0x0200_0000)
        .open(&path)?
        .metadata()?
        .file_attributes();
    if attributes & 0x400 != 0 || attributes & 0x10 == 0 {
        return Err(io::Error::other(
            "Native audit directory is not a real directory",
        ));
    }
    Ok(path)
}

#[cfg(unix)]
fn read_tail(log: &File, tail: &mut [u8], offset: u64) -> io::Result<()> {
    log.read_exact_at(tail, offset)
}

#[cfg(windows)]
fn read_tail(log: &File, tail: &mut [u8], offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut read = 0;
    while read < tail.len() {
        let count = log.seek_read(&mut tail[read..], offset + read as u64)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        read += count;
    }
    Ok(())
}

#[cfg(unix)]
fn exit_signal(status: ExitStatus) -> Option<i32> {
    status.signal()
}

#[cfg(windows)]
fn exit_signal(_: ExitStatus) -> Option<i32> {
    None
}

pub fn capture(
    log: &File,
    workspace: &Path,
    status: Option<ExitStatus>,
    phase: NativeFailurePhase,
    error: &io::Error,
) -> io::Result<NativeDiagnostic> {
    let length = log.metadata()?.len();
    let offset = length.saturating_sub(MAX_LOG_TAIL as u64);
    let mut tail = vec![0; (length - offset) as usize];
    read_tail(log, &mut tail, offset)?;
    let diagnostic = NativeDiagnostic {
        phase,
        reason: if status.is_some() {
            NativeFailureReason::ChildExit
        } else {
            match error.kind() {
                io::ErrorKind::UnexpectedEof => NativeFailureReason::UnexpectedEof,
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => NativeFailureReason::Timeout,
                io::ErrorKind::InvalidData => NativeFailureReason::InvalidFrame,
                _ => NativeFailureReason::IoFailure,
            }
        },
        exit_code: status.and_then(|s| s.code()),
        signal: status.and_then(exit_signal),
        stderr_tail_sha256: hex::encode(Sha256::digest(&tail)),
        stderr_tail_bytes: tail.len() as u16,
        stderr_tail_truncated: length > MAX_LOG_TAIL as u64,
    };
    if !diagnostic.is_valid() {
        return Err(io::Error::other("Invalid native diagnostic"));
    }
    let directory = private_audit_dir(workspace)?;
    let id = semwright_types::unique_id();
    for (extension, bytes) in [("log", tail), ("json", serde_json::to_vec(&diagnostic)?)] {
        write_artifact(&directory, &format!("blender-{id}.{extension}"), &bytes)?;
    }
    sync_directory(&directory)?;
    Ok(diagnostic)
}

#[cfg(unix)]
fn write_artifact(directory: &File, name: &str, bytes: &[u8]) -> io::Result<()> {
    let name = std::ffi::CString::new(name).map_err(io::Error::other)?;
    // SAFETY: the owned directory and validated NUL-terminated filename
    // remain live; O_EXCL/O_NOFOLLOW prevent replacing an existing entry.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returned a newly owned descriptor.
    let mut artifact = unsafe { File::from_raw_fd(fd) };
    artifact.write_all(bytes)?;
    artifact.sync_all()
}

#[cfg(windows)]
fn write_artifact(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    // create_new never replaces or follows an existing entry.
    let mut artifact = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(name))?;
    artifact.write_all(bytes)?;
    artifact.sync_all()
}

#[cfg(unix)]
fn sync_directory(directory: &File) -> io::Result<()> {
    directory.sync_all()
}

/// Each artifact is synced itself; Windows has no directory fsync.
#[cfg(windows)]
fn sync_directory(_: &Path) -> io::Result<()> {
    Ok(())
}
