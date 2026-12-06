#![cfg(target_os = "windows")]

use semwright_platform_windows_sys::filesystem::retain_grant_path;
use semwright_types::ErrorCode;
use std::os::windows::fs::OpenOptionsExt;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

#[test]
fn existing_delete_handle_prevents_grant_retention() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0);
    let existing = options.open(&root).unwrap();
    let error = retain_grant_path(&root, true, true)
        .err()
        .expect("a pre-existing delete handle must prevent stable grant retention");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    drop(existing);
    let guard = retain_grant_path(&root, true, true)
        .expect("grant must be retainable after handle release");
    drop(guard);
    assert!(root.is_dir());
}

#[test]
fn write_only_file_grant_does_not_require_read_data() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("write-only.txt");
    let moved = temp.path().join("write-only-moved.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    let status = std::process::Command::new("icacls")
        .arg(&file)
        .args(["/deny", "*S-1-1-0:(RD)"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture read-deny ACL failed");
    assert!(
        std::fs::File::open(&file).is_err(),
        "fixture still permits reads"
    );
    let guard = retain_grant_path(&file, false, true).expect("write-only grant must be retainable");
    let attempted = std::fs::rename(&file, &moved);
    drop(guard);
    if attempted.is_ok() {
        std::fs::rename(&moved, &file).unwrap();
    }
    let status = std::process::Command::new("icacls")
        .arg(&file)
        .args(["/remove:d", "*S-1-1-0"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture read-deny ACL removal failed");
    assert!(
        attempted.is_err(),
        "write-only grant must remain bound while retained"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"owner bytes");
}

#[test]
fn read_only_file_grant_does_not_require_write_data() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("read-only.txt");
    let moved = temp.path().join("read-only-moved.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    let status = std::process::Command::new("icacls")
        .arg(&file)
        .args(["/deny", "*S-1-1-0:(WD)"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture write-deny ACL failed");
    assert!(
        std::fs::OpenOptions::new().write(true).open(&file).is_err(),
        "fixture still permits writes"
    );
    let guard = retain_grant_path(&file, true, false).expect("read-only grant must be retainable");
    let attempted = std::fs::rename(&file, &moved);
    drop(guard);
    if attempted.is_ok() {
        std::fs::rename(&moved, &file).unwrap();
    }
    let status = std::process::Command::new("icacls")
        .arg(&file)
        .args(["/remove:d", "*S-1-1-0"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture write-deny ACL removal failed");
    assert!(
        attempted.is_err(),
        "read-only grant must remain bound while retained"
    );
    assert_eq!(std::fs::read(&file).unwrap(), b"owner bytes");
}

#[test]
fn file_grant_without_read_or_write_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("inactive.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    let error = retain_grant_path(&file, false, false)
        .err()
        .expect("a grant without read or write authority must fail closed");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert_eq!(std::fs::read(&file).unwrap(), b"owner bytes");
}

#[test]
fn write_only_directory_grant_does_not_require_listing() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("write-only-directory");
    let moved = temp.path().join("write-only-directory-moved");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("keep.txt"), b"owner bytes").unwrap();
    let status = std::process::Command::new("icacls")
        .arg(&directory)
        .args(["/deny", "*S-1-1-0:(RD)"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture listing-deny ACL failed");
    assert!(
        std::fs::read_dir(&directory).is_err(),
        "fixture still permits directory listing"
    );
    std::fs::rename(&directory, &moved).expect("fixture must permit rename without a guard");
    std::fs::rename(&moved, &directory).unwrap();
    let guard = retain_grant_path(&directory, false, true)
        .expect("write-only directory grant must be retainable");
    let attempted = std::fs::rename(&directory, &moved);
    drop(guard);
    if attempted.is_ok() {
        std::fs::rename(&moved, &directory).unwrap();
    }
    let status = std::process::Command::new("icacls")
        .arg(&directory)
        .args(["/remove:d", "*S-1-1-0"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture listing-deny ACL removal failed");
    assert!(
        attempted.is_err(),
        "write-only directory grant must remain bound while retained"
    );
    assert_eq!(
        std::fs::read(directory.join("keep.txt")).unwrap(),
        b"owner bytes"
    );
}
