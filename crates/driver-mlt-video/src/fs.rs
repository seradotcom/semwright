//! Descriptor-relative grants: Linux openat2 with RESOLVE_BENEATH and no symlinks,
//! Windows NtCreateFile relative to the retained directory HANDLE with every
//! reparse point refused. No symlink/canonicalize-then-open fallback on either.
//! Output publication is always no-replace. In-place editing of active GUI projects is not offered.
use crate::{
    Error, Result,
    hash::{Sha256, random_id},
};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use sys::Access;
pub fn validate_relative(path: &str) -> Result<()> {
    if path.is_empty()
        || path.len() > 4096
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains(':')
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err(Error::new(
            "PermissionDenied",
            "Path must be a bounded, control-free relative path without traversal or URI syntax",
        ));
    }
    Ok(())
}
fn beneath(dir: &File, path: &str, access: Access) -> Result<File> {
    validate_relative(path)?;
    sys::beneath(dir, path, access)
}
#[derive(Debug)]
pub struct Root {
    dir: File,
    // Exact canonical mount path received at Root::open, never inferred from a
    // descriptor or exposed as a general Root-to-path conversion. Native argv
    // for a closed owned child must still resolve to that child's pinned FD.
    materialized_path: PathBuf,
    pub readable: bool,
    pub writable: bool,
}
#[derive(Clone, Debug)]
pub struct Artifact {
    pub root: String,
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}
impl Artifact {
    pub fn json(&self) -> crate::json::Value {
        crate::json::obj([
            ("root", self.root.clone().into()),
            ("path", self.path.clone().into()),
            ("sha256", self.sha256.clone().into()),
            ("bytes", self.bytes.into()),
        ])
    }
}
impl Root {
    pub fn open(path: &Path, readable: bool, writable: bool) -> Result<Self> {
        let dir = sys::open_root(path)?;
        Ok(Self {
            dir,
            materialized_path: path.to_path_buf(),
            readable,
            writable,
        })
    }
    /// Create only the two closed, operation-owned directories beneath this
    /// already granted output Root. Existing names are never reopened/reused.
    /// Both are retained from creation, including preflight/staging failures.
    #[doc(hidden)]
    pub fn create_original_workspaces(
        &self,
        output_path: &str,
    ) -> Result<(PrivateDir, PrivateDir)> {
        if !self.readable || !self.writable {
            return Err(Error::new(
                "PermissionDenied",
                "Owned originals require the existing read/write output Root",
            ));
        }
        validate_relative(output_path)?;
        self.instance_identity()?;
        let inputs = format!("{output_path}.raw-original-inputs");
        let work = format!("{output_path}.raw-original-work");
        let receipt = format!("{output_path}.raw-original-workspaces.json");
        for relative in [&inputs, &work, &receipt] {
            validate_relative(relative)?;
            if relative
                .rsplit('/')
                .next()
                .is_none_or(|name| name.len() > 255)
            {
                return Err(Error::limit(
                    "Owned original basename exceeds the filesystem component bound",
                ));
            }
            // O_PATH does not read a FIFO/device. Any existing entry, including
            // a symlink or directory, denies this original attempt before mkdir.
            match beneath(&self.dir, relative, Access::Probe) {
                Ok(_) => {
                    return Err(Error::new(
                        "Conflict",
                        "Owned original destination already exists; never retry or reuse",
                    ));
                }
                Err(error) if error.code == "NotFound" => {}
                Err(error) => return Err(error),
            }
        }
        let inputs = self.create_original_directory(&inputs)?;
        let work = self.create_original_directory(&work)?;
        Ok((inputs, work))
    }

    fn create_original_directory(&self, relative: &str) -> Result<PrivateDir> {
        self.instance_identity()?;
        let output_root = self.dir.try_clone()?;
        let (parent, name) = self.parent(relative)?;
        sys::create_directory(&parent, &name)?;
        // After successful mkdir no error path removes or reuses this name.
        // Even a failed open/readback/fsync leaves this declared location intact.
        let created = (|| -> Result<PrivateDir> {
            let dir = beneath(&self.dir, relative, Access::Directory)?;
            let path = self.materialized_path.join(relative);
            verify_directory_binding(&dir, &path)?;
            if !sys::private_directory(&dir)? {
                return Err(Error::new(
                    "PermissionDenied",
                    "Owned original directory is not private mode 0700",
                ));
            }
            self.instance_identity()?;
            sys::sync_directory(&dir)?;
            sys::sync_directory(&parent)?;
            Ok(PrivateDir {
                path,
                retain_originals: true,
                output_owned: Some(OutputOwnedDirectory {
                    dir,
                    output_root,
                    output_path: self.materialized_path.clone(),
                    relative: relative.to_owned(),
                }),
            })
        })();
        created.map_err(|mut error| {
            error.outcome_known = false;
            error
        })
    }

    /// A private directory beneath this output Root for files too large for the
    /// temporary directory. It is removed when dropped.
    pub fn create_private_directory(&self, relative: &str) -> Result<PrivateDir> {
        if !self.readable || !self.writable {
            return Err(Error::new(
                "PermissionDenied",
                "A private work directory requires the read/write output Root",
            ));
        }
        self.require_vacant(relative)?;
        let mut directory = self.create_original_directory(relative)?;
        directory.retain_originals = false;
        Ok(directory)
    }

    /// Refuse a work directory name that a file or directory already has.
    pub fn require_vacant(&self, relative: &str) -> Result<()> {
        match beneath(&self.dir, relative, Access::Probe) {
            Ok(_) => Err(Error::new(
                "Conflict",
                format!(
                    "{relative} already exists beside the output; it may be left from a join that \
                     could not clean up"
                ),
            )),
            Err(error) if error.code == "NotFound" => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Remove a directory made by `create_private_directory` whose process ended
    /// before it could. The caller must know that the name was vacant before that
    /// process started: on Windows any ordinary directory passes the check here.
    pub fn discard_private_directory(&self, relative: &str) -> Result<()> {
        let directory = match beneath(&self.dir, relative, Access::Directory) {
            Ok(directory) => directory,
            Err(error) if error.code == "NotFound" => return Ok(()),
            Err(error) => return Err(error),
        };
        self.instance_identity()?;
        let path = self.materialized_path.join(relative);
        verify_directory_binding(&directory, &path)?;
        if !self.writable || !sys::private_directory(&directory)? {
            return Err(Error::new(
                "PermissionDenied",
                "Only a private work directory can be removed",
            ));
        }
        drop(directory);
        std::fs::remove_dir_all(&path)?;
        Ok(())
    }

    /// An observation of the current, still-bound descriptor; not a grant or a
    /// substitute for the Host/Core capsule's own lifetime validation.
    #[doc(hidden)]
    pub fn instance_identity(&self) -> Result<(u64, u64)> {
        verify_directory_binding(&self.dir, &self.materialized_path)?;
        sys::identity(&self.dir)
    }

    /// Duplicate only this already-held descriptor and its unchanged rights.
    #[doc(hidden)]
    pub fn try_clone(&self) -> Result<Self> {
        self.instance_identity()?;
        Ok(Self {
            dir: self.dir.try_clone()?,
            materialized_path: self.materialized_path.clone(),
            readable: self.readable,
            writable: self.writable,
        })
    }

    /// Initial Host handoff only: reopen the exact two predeclared owned
    /// instances using the retained receipt identity from the original plan.
    /// This does not admit another operation or a retry after UNKNOWN.
    #[doc(hidden)]
    pub fn reopen_original_workspaces(
        &self,
        output_path: &str,
        expected_receipt_sha256: &str,
    ) -> Result<(PrivateDir, PrivateDir)> {
        if !self.readable || !self.writable || !crate::hash::valid_digest(expected_receipt_sha256) {
            return Err(Error::new(
                "PermissionDenied",
                "Owned original handoff requires the same read/write Root and receipt identity",
            ));
        }
        validate_relative(output_path)?;
        let identity = self.instance_identity()?;
        let bytes = self.read(
            &format!("{output_path}.raw-original-workspaces.json"),
            crate::color::REPORT_LIMIT,
        )?;
        if crate::hash::sha256(&bytes) != expected_receipt_sha256 {
            return Err(Error::new(
                "StaleReference",
                "Owned workspace receipt differs from the original declared plan",
            ));
        }
        let receipt: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::invalid("Owned workspace receipt is not JSON"))?;
        let pair = |value: &serde_json::Value| -> Result<(u64, u64)> {
            Ok((
                value["device"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("Owned directory device is absent"))?,
                value["inode"]
                    .as_u64()
                    .ok_or_else(|| Error::invalid("Owned directory inode is absent"))?,
            ))
        };
        if receipt["schema"] != "semwright.native-video-owned-workspaces/1"
            || receipt["output_path"] != output_path
            || receipt["output_root"]["root"] != "output"
            || pair(&receipt["output_root"])? != identity
        {
            return Err(Error::new(
                "StaleReference",
                "Owned workspace handoff does not bind this output Root and operation",
            ));
        }
        let reopen = |role: &str, suffix: &str| -> Result<PrivateDir> {
            let relative = format!("{output_path}{suffix}");
            if receipt[role]["relative_path"] != relative {
                return Err(Error::new(
                    "StaleReference",
                    "Owned workspace role differs from its closed relative name",
                ));
            }
            let dir = beneath(&self.dir, &relative, Access::Directory)?;
            if sys::identity(&dir)? != pair(&receipt[role])? || !sys::private_directory(&dir)? {
                return Err(Error::new(
                    "StaleReference",
                    "Owned workspace instance or private mode changed",
                ));
            }
            let path = self.materialized_path.join(&relative);
            verify_directory_binding(&dir, &path)?;
            Ok(PrivateDir {
                path,
                retain_originals: true,
                output_owned: Some(OutputOwnedDirectory {
                    dir,
                    output_root: self.dir.try_clone()?,
                    output_path: self.materialized_path.clone(),
                    relative,
                }),
            })
        };
        let inputs = reopen("inputs", ".raw-original-inputs")?;
        let work = reopen("work", ".raw-original-work")?;
        self.instance_identity()?;
        Ok((inputs, work))
    }

    pub fn read_file(&self, path: &str, limit: u64) -> Result<File> {
        if !self.readable {
            return Err(Error::new("PermissionDenied", "Root is not readable"));
        }
        let file = beneath(&self.dir, path, Access::ReadFile)?;
        let m = file.metadata()?;
        if !m.is_file() || sys::link_count(&file)? != 1 {
            return Err(Error::new(
                "PermissionDenied",
                "Only regular single-link files are readable",
            ));
        }
        if m.len() > limit {
            return Err(Error::limit("File exceeds read budget"));
        }
        Ok(file)
    }
    pub fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>> {
        let file = self.read_file(path, limit as u64)?;
        let mut data = vec![];
        file.take(limit as u64 + 1).read_to_end(&mut data)?;
        if data.len() > limit {
            return Err(Error::limit("File grew past limit"));
        }
        Ok(data)
    }
    pub fn digest(&self, path: &str, limit: u64) -> Result<String> {
        crate::hash::reader_hash(self.read_file(path, limit)?, limit).map(|v| v.0)
    }
    pub fn exists(&self, path: &str) -> Result<bool> {
        match self.read_file(path, u64::MAX) {
            Ok(_) => Ok(true),
            Err(e) if e.code == "NotFound" => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn parent(&self, path: &str) -> Result<(File, String)> {
        validate_relative(path)?;
        if let Some((parent, name)) = path.rsplit_once('/') {
            Ok((beneath(&self.dir, parent, Access::Directory)?, name.into()))
        } else {
            Ok((self.dir.try_clone()?, path.into()))
        }
    }
    /// Read-only free-space preflight on the exact existing output parent.
    /// This is not a quota reservation; the existing Host scheduler owns concurrency.
    pub fn available_bytes_for(&self, path: &str) -> Result<u64> {
        let (parent, _) = self.parent(path)?;
        sys::available_bytes(&parent, &self.materialized_path)
    }

    pub fn write_new(&self, root_name: &str, path: &str, bytes: &[u8]) -> Result<Artifact> {
        self.publish(root_name, path, bytes, bytes.len() as u64)
    }
    /// fsync(temp), renameat2(RENAME_NOREPLACE), fsync(parent). No path-based overwrite race.
    pub fn publish(
        &self,
        root_name: &str,
        path: &str,
        reader: impl Read,
        limit: u64,
    ) -> Result<Artifact> {
        self.publish_inner(root_name, path, reader, limit, None)
    }
    /// Verify measured source identity before the same no-replace publication.
    /// A hash/size disagreement never publishes the final target.
    pub fn publish_verified(
        &self,
        root_name: &str,
        path: &str,
        reader: impl Read,
        limit: u64,
        expected_sha256: &str,
        expected_bytes: u64,
    ) -> Result<Artifact> {
        if !crate::hash::valid_digest(expected_sha256)
            || expected_bytes == 0
            || expected_bytes > limit
        {
            return Err(Error::invalid(
                "Verified publication requires bounded measured identity",
            ));
        }
        self.publish_inner(
            root_name,
            path,
            reader,
            limit,
            Some((expected_sha256, expected_bytes)),
        )
    }
    fn publish_inner(
        &self,
        root_name: &str,
        path: &str,
        mut reader: impl Read,
        limit: u64,
        expected: Option<(&str, u64)>,
    ) -> Result<Artifact> {
        if !self.writable {
            return Err(Error::new("PermissionDenied", "Root is not writable"));
        }
        let (parent, name) = self.parent(path)?;
        let temporary = format!(".semwright-{}", random_id()?);
        let mut file = beneath(&parent, &temporary, Access::CreateNew)?;
        let result = (|| -> Result<Artifact> {
            let mut hash = Sha256::new();
            let mut size = 0u64;
            let mut buf = [0; 65536];
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                size = size
                    .checked_add(n as u64)
                    .ok_or_else(|| Error::limit("Output size overflow"))?;
                if size > limit {
                    return Err(Error::limit("Output size exceeds budget"));
                }
                file.write_all(&buf[..n])?;
                hash.update(&buf[..n]);
            }
            let digest = hash.finish();
            if expected
                .is_some_and(|(want_sha, want_bytes)| digest != want_sha || size != want_bytes)
            {
                return Err(Error::new(
                    "StaleReference",
                    "Source changed before no-replace publication",
                ));
            }
            file.sync_all()?;
            if sys::rename_no_replace(&parent, &temporary, &file, &name).is_err() {
                return Err(Error::new(
                    "Conflict",
                    "Output exists or atomic no-replace rename failed",
                ));
            }
            if sys::sync_directory(&parent).is_err() {
                let mut error = Error::new(
                    "BackendFailed",
                    "Output was published, but directory durability is uncertain",
                );
                error.outcome_known = false;
                return Err(error);
            }
            Ok(Artifact {
                root: root_name.into(),
                path: path.into(),
                sha256: digest,
                bytes: size,
            })
        })();
        if result.is_err() {
            // Remove only our random basename relative to the pinned parent;
            // the target output is never removed.
            sys::discard_temporary(&parent, &temporary, &file);
        }
        result
    }
}
fn verify_directory_binding(dir: &File, path: &Path) -> Result<()> {
    if !sys::path_names_directory(dir, path)? {
        return Err(Error::new(
            "StaleReference",
            "Owned directory path no longer names its original pinned instance",
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct OutputOwnedDirectory {
    dir: File,
    output_root: File,
    output_path: PathBuf,
    relative: String,
}

/// Private workspace. Ordinary scratch remains disposable; the two closed
/// output-owned original locations remain retained for explicit owner review.
#[derive(Debug)]
pub struct PrivateDir {
    path: PathBuf,
    retain_originals: bool,
    output_owned: Option<OutputOwnedDirectory>,
}
impl PrivateDir {
    pub fn new(base: &Path) -> Result<Self> {
        let path = base.join(format!("semwright-video-{}", random_id()?));
        sys::create_private_directory(&path)?;
        Ok(Self {
            path,
            retain_originals: false,
            output_owned: None,
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Reuse the already-open child FD. This is not an ambient path reopen and
    /// cannot add permissions beyond the read/write output Root that created it.
    #[doc(hidden)]
    pub fn owned_root(&self, readable: bool, writable: bool) -> Result<Root> {
        match &self.output_owned {
            Some(owned) => {
                verify_directory_binding(&owned.output_root, &owned.output_path)?;
                verify_directory_binding(&owned.dir, &self.path)?;
                Ok(Root {
                    dir: owned.dir.try_clone()?,
                    materialized_path: self.path.clone(),
                    readable,
                    writable,
                })
            }
            None => Root::open(&self.path, readable, writable),
        }
    }

    /// Metadata only. A consumer must derive the relative names from its own
    /// admitted output_path and compare its existing Root, never grant by JSON.
    #[doc(hidden)]
    pub fn owned_output_identity(&self) -> Result<Option<serde_json::Value>> {
        let Some(owned) = &self.output_owned else {
            return Ok(None);
        };
        verify_directory_binding(&owned.output_root, &owned.output_path)?;
        verify_directory_binding(&owned.dir, &self.path)?;
        let root = sys::identity(&owned.output_root)?;
        let child = sys::identity(&owned.dir)?;
        Ok(Some(serde_json::json!({
            "relative_path":owned.relative,"device":child.0,"inode":child.1,
            "output_root":{"root":"output","device":root.0,"inode":root.1},
        })))
    }

    pub(crate) fn output_owned_for_originals(&self) -> bool {
        self.output_owned.is_some()
    }

    /// Only the original-custody finalizer may keep this exact owned workspace
    /// when its sole original bytes could not be durably copied. This does not
    /// disable cleanup for any other PrivateDir or expose a filesystem scan.
    pub(crate) fn retain_originals_on_drop(&mut self) {
        self.retain_originals = true;
    }
    pub fn create(&self, name: &str) -> Result<File> {
        validate_relative(name)?;
        if name.contains('/') {
            return Err(Error::invalid("Private scratch uses direct basenames"));
        }
        if let Some(owned) = &self.output_owned {
            self.owned_output_identity()?;
            return beneath(&owned.dir, name, Access::CreateNew);
        }
        sys::create_private_file(&self.path.join(name))
    }
    pub fn seal(&self, name: &str) -> Result<()> {
        validate_relative(name)?;
        if let Some(owned) = &self.output_owned {
            self.owned_output_identity()?;
            if name.contains('/') {
                return Err(Error::invalid(
                    "Owned original scratch uses direct basenames",
                ));
            }
            let file = beneath(&owned.dir, name, Access::SealFile)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || sys::link_count(&file)? != 1 {
                return Err(Error::new(
                    "PermissionDenied",
                    "Only an owned regular single-link original can be sealed",
                ));
            }
            sys::seal_file(&file)?;
            return Ok(());
        }
        sys::seal_path(&self.path.join(name))?;
        Ok(())
    }
}
impl Drop for PrivateDir {
    fn drop(&mut self) {
        if !self.retain_originals {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod output_owned_original_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn output_owned_bytes_survive_only_their_local_wrappers_drop() {
        let output = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(output.path()).unwrap();
        let root = Root::open(&path, true, true).unwrap();
        let (inputs, work) = root.create_original_workspaces("case.mkv").unwrap();
        let bound = work.owned_output_identity().unwrap().unwrap();
        assert_eq!(bound["relative_path"], "case.mkv.raw-original-work");
        assert_eq!(
            std::fs::metadata(work.path()).unwrap().mode() & 0o777,
            0o700
        );
        let mut writer = work.create("mezzanine.mkv").unwrap();
        writer.write_all(b"sole-partial-original").unwrap();
        writer.sync_all().unwrap();
        drop(writer);
        let input_root = inputs.owned_root(true, false).unwrap();
        assert!(!input_root.writable);
        drop(input_root);
        drop(inputs);
        drop(work);
        drop(root);
        let reopened = Root::open(&path, true, false).unwrap();
        assert_eq!(
            reopened
                .read("case.mkv.raw-original-work/mezzanine.mkv", 64)
                .unwrap(),
            b"sole-partial-original"
        );
        // This tests local ownership only; it does not simulate Host teardown.
    }

    #[test]
    fn owned_creation_rejects_prior_entries_and_foreign_paths_without_reuse() {
        let output = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(output.path()).unwrap();
        let root = Root::open(&path, true, true).unwrap();
        for name in ["../outside.mkv", "/outside.mkv", "a\\b.mkv"] {
            assert!(root.create_original_workspaces(name).is_err());
        }
        let read_only = Root::open(&path, true, false).unwrap();
        assert!(
            read_only
                .create_original_workspaces("readonly.mkv")
                .is_err()
        );
        assert!(!path.join("readonly.mkv.raw-original-inputs").exists());
        std::fs::write(
            path.join("prior.mkv.raw-original-workspaces.json"),
            b"prior-unknown",
        )
        .unwrap();
        assert!(root.create_original_workspaces("prior.mkv").is_err());
        assert_eq!(
            std::fs::read(path.join("prior.mkv.raw-original-workspaces.json")).unwrap(),
            b"prior-unknown"
        );
        assert!(!path.join("prior.mkv.raw-original-inputs").exists());
        let foreign = tempfile::tempdir().unwrap();
        std::fs::write(foreign.path().join("original"), b"unrelated").unwrap();
        symlink(foreign.path(), path.join("linked.mkv.raw-original-work")).unwrap();
        assert!(root.create_original_workspaces("linked.mkv").is_err());
        assert!(!path.join("linked.mkv.raw-original-inputs").exists());
        assert_eq!(
            std::fs::read(foreign.path().join("original")).unwrap(),
            b"unrelated"
        );
        std::fs::create_dir(path.join("existing.mkv.raw-original-work")).unwrap();
        assert!(root.create_original_workspaces("existing.mkv").is_err());
        assert!(!path.join("existing.mkv.raw-original-inputs").exists());
    }

    #[test]
    fn replaced_output_path_cannot_redirect_owned_directory_creation() {
        let parent = tempfile::tempdir().unwrap();
        let original = parent.path().join("output");
        let retained = parent.path().join("retained-output");
        std::fs::create_dir(&original).unwrap();
        let original = std::fs::canonicalize(&original).unwrap();
        let root = Root::open(&original, true, true).unwrap();
        std::fs::rename(&original, &retained).unwrap();
        std::fs::create_dir(&original).unwrap();
        std::fs::write(original.join("foreign"), b"replacement-must-survive").unwrap();
        assert!(root.create_original_workspaces("case.mkv").is_err());
        assert!(!original.join("case.mkv.raw-original-inputs").exists());
        assert!(!retained.join("case.mkv.raw-original-inputs").exists());
        assert_eq!(
            std::fs::read(original.join("foreign")).unwrap(),
            b"replacement-must-survive"
        );
    }

    #[test]
    fn owned_staging_never_seals_a_foreign_symlink_or_hardlink() {
        let output = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(output.path()).unwrap();
        let root = Root::open(&path, true, true).unwrap();
        let (inputs, _work) = root.create_original_workspaces("case.mkv").unwrap();
        let external = path.join("external-original.bin");
        std::fs::write(&external, b"foreign-original").unwrap();
        std::fs::set_permissions(&external, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&external, inputs.path().join("symlink.bin")).unwrap();
        assert!(inputs.create("symlink.bin").is_err());
        assert!(inputs.seal("symlink.bin").is_err());
        std::fs::hard_link(&external, inputs.path().join("hardlink.bin")).unwrap();
        assert!(inputs.seal("hardlink.bin").is_err());
        assert_eq!(std::fs::metadata(&external).unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&external).unwrap(), b"foreign-original");
    }
}

#[cfg(target_os = "linux")]
#[path = "fs/linux.rs"]
mod sys;
#[cfg(windows)]
#[path = "fs/windows.rs"]
mod sys;
#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("The driver requires Linux openat2 or Windows handle-relative confinement");

/// Platform identity (device/volume, inode/file index) of an open file.
pub fn identity(file: &File) -> Result<(u64, u64)> {
    sys::identity(file)
}

/// Identity, length and change timestamps of an open file, for detecting a
/// source that changed while it was being retained.
pub fn fingerprint(file: &File) -> Result<[i128; 7]> {
    sys::fingerprint(file)
}

#[cfg(windows)]
pub(crate) fn verify_windows_tool(path: &Path, sha256: &str) -> Result<File> {
    sys::verify_tool(path, sha256)
}

/// Base directory for disposable private scratch: /tmp inside the Linux
/// sandbox, the AppContainer's private temporary directory on Windows.
pub fn scratch_base() -> PathBuf {
    if cfg!(windows) {
        std::env::temp_dir()
    } else {
        PathBuf::from("/tmp")
    }
}
