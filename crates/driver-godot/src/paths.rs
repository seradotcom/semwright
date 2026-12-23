//! Containment checks for paths below an owner mount.
use std::path::Path;

/// True when the existing `directory` is `root` or lies below it without passing through a link.
///
/// The Windows driver sandbox denies the mount manager that `canonicalize` needs, so there every
/// component below the Host-supplied root is checked for reparse points instead.
pub(crate) fn directory_stays_below(directory: &Path, root: &Path) -> std::io::Result<bool> {
    #[cfg(not(windows))]
    {
        Ok(directory.canonicalize()?.starts_with(root))
    }
    #[cfg(windows)]
    {
        walk_without_links(directory, root)
    }
}

#[cfg(any(windows, test))]
fn walk_without_links(directory: &Path, root: &Path) -> std::io::Result<bool> {
    let Ok(relative) = directory.strip_prefix(root) else {
        return Ok(false);
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Ok(false);
        };
        current.push(name);
        let metadata = std::fs::symlink_metadata(&current)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_accepts_plain_directories_and_rejects_escapes() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let nested = root.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.path().join("file"), b"x").unwrap();
        assert!(walk_without_links(root.path(), root.path()).unwrap());
        assert!(walk_without_links(&nested, root.path()).unwrap());
        assert!(!walk_without_links(other.path(), root.path()).unwrap());
        assert!(!walk_without_links(&nested.join("..").join("b"), root.path()).unwrap());
        assert!(!walk_without_links(&root.path().join("file"), root.path()).unwrap());
        assert!(walk_without_links(&root.path().join("missing"), root.path()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(other.path(), root.path().join("link")).unwrap();
            assert!(!walk_without_links(&root.path().join("link"), root.path()).unwrap());
        }
    }
}
