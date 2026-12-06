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
    let error = retain_grant_path(&root)
        .err()
        .expect("a pre-existing delete handle must prevent stable grant retention");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    drop(existing);
    let guard = retain_grant_path(&root).expect("grant must be retainable after handle release");
    drop(guard);
    assert!(root.is_dir());
}
