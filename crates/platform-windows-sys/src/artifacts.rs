//! Clean-up of private capture artifacts left behind by an earlier broker.
//!
//! A capture PNG is deleted by a timer inside the broker that wrote it. If that broker exits
//! first, the file stays. The next broker removes such leftovers when it starts.
use std::{
    path::Path,
    time::{Duration, SystemTime},
};

/// Prefix and extension of every capture artifact this crate writes.
const PREFIX: &str = "capture-";
const EXTENSION: &str = ".png";

fn is_capture_name(name: &str) -> bool {
    name.len() > PREFIX.len() + EXTENSION.len()
        && name.starts_with(PREFIX)
        && name.ends_with(EXTENSION)
        && name[PREFIX.len()..name.len() - EXTENSION.len()]
            .chars()
            .all(|c| c.is_ascii_hexdigit())
}

/// Delete capture artifacts in `dir` (not in subdirectories) last modified more than `older_than`
/// before `now`. Only regular files with the exact capture naming pattern are touched; links and
/// anything else are left alone. Returns how many files were removed.
pub fn sweep_expired_captures(dir: &Path, older_than: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !is_capture_name(name) {
            continue;
        }
        // symlink_metadata: never follow a link out of the artifact directory.
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let expired = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > older_than);
        if expired && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_expired_capture_files_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let capture = dir.path().join("capture-0123abcd.png");
        let other = dir.path().join("notes.png");
        let odd = dir.path().join("capture-not-hex.png");
        for path in [&capture, &other, &odd] {
            std::fs::write(path, b"x").unwrap();
        }
        std::fs::create_dir(dir.path().join("capture-00.png")).unwrap();
        let ttl = Duration::from_secs(120);
        // Fresh files survive.
        assert_eq!(
            sweep_expired_captures(dir.path(), ttl, SystemTime::now()),
            0
        );
        assert!(capture.exists());
        // Later, only the capture file goes.
        let later = SystemTime::now() + Duration::from_secs(600);
        assert_eq!(sweep_expired_captures(dir.path(), ttl, later), 1);
        assert!(!capture.exists());
        assert!(other.exists() && odd.exists());
        assert!(dir.path().join("capture-00.png").is_dir());
        // A missing directory is not an error.
        assert_eq!(
            sweep_expired_captures(&dir.path().join("missing"), ttl, later),
            0
        );
    }
}
