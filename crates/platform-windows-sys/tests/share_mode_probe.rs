#![cfg(target_os = "windows")]

use std::{fs::File, os::windows::fs::OpenOptionsExt, path::Path};
use windows::Win32::Storage::FileSystem::{
    FILE_ACCESS_RIGHTS, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FILE_WRITE_DATA, SYNCHRONIZE,
};

fn open_fixture(path: &Path, access: FILE_ACCESS_RIGHTS, directory: bool) -> File {
    let mut options = std::fs::OpenOptions::new();
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
    if directory {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    options
        .read(true)
        .access_mode((access | FILE_READ_ATTRIBUTES | SYNCHRONIZE).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags(flags.0);
    options.open(path).unwrap()
}

fn compare_rename_with_access(path: &Path, active: FILE_ACCESS_RIGHTS, directory: bool) {
    let moved = path.with_extension("moved");
    let attribute_handle = open_fixture(path, FILE_ACCESS_RIGHTS::default(), directory);
    let attribute_rename = std::fs::rename(path, &moved);
    drop(attribute_handle);
    if attribute_rename.is_ok() {
        std::fs::rename(&moved, path).unwrap();
    }
    assert!(
        attribute_rename.is_ok(),
        "attribute-only handle unexpectedly blocked the fixture rename: {attribute_rename:?}"
    );

    let active_handle = open_fixture(path, active, directory);
    let active_rename = std::fs::rename(path, &moved);
    drop(active_handle);
    if active_rename.is_ok() {
        std::fs::rename(&moved, path).unwrap();
    }
    assert!(
        active_rename.is_err(),
        "share-participating handle did not block the fixture rename"
    );
    std::fs::rename(path, &moved).unwrap();
}

#[test]
fn directory_traverse_participates_in_delete_sharing() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("workspace");
    std::fs::create_dir(&directory).unwrap();
    compare_rename_with_access(&directory, FILE_TRAVERSE, true);
}

#[test]
fn file_read_data_participates_in_delete_sharing() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("read.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    compare_rename_with_access(&file, FILE_READ_DATA, false);
    assert_eq!(
        std::fs::read(file.with_extension("moved")).unwrap(),
        b"owner bytes"
    );
}

#[test]
fn file_write_data_participates_in_delete_sharing() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("write.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    compare_rename_with_access(&file, FILE_WRITE_DATA, false);
    assert_eq!(
        std::fs::read(file.with_extension("moved")).unwrap(),
        b"owner bytes"
    );
}

#[test]
fn file_write_data_guard_works_when_read_data_is_denied() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("write-only.txt");
    std::fs::write(&file, b"owner bytes").unwrap();
    let status = std::process::Command::new("icacls")
        .arg(&file)
        .args(["/deny", "*S-1-1-0:(RD)"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture read-deny ACL failed");
    assert!(
        File::open(&file).is_err(),
        "fixture still permits data reads"
    );
    compare_rename_with_access(&file, FILE_WRITE_DATA, false);
    let moved = file.with_extension("moved");
    let status = std::process::Command::new("icacls")
        .arg(&moved)
        .args(["/remove:d", "*S-1-1-0"])
        .status()
        .unwrap();
    assert!(status.success(), "fixture read-deny ACL removal failed");
    assert_eq!(std::fs::read(moved).unwrap(), b"owner bytes");
}
