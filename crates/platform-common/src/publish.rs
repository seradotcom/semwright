//! Writes that never replace a file nobody was asked about.
//!
//! A write either creates a new file, replaces what the same session wrote before, or carries
//! the fingerprint of a file the broker decided may be replaced. Anything else is refused, so
//! a file that appears or changes between the decision and the write is kept.
use semwright_backend_api::ExistingFile;
use semwright_platform_api::filesystem::{MAX_SCOPED_BINARY_BYTES, ScopedRoot};
use semwright_policy::FilesystemGrant;
use semwright_types::{Error, ErrorCode, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::Mutex,
};

/// The argument the broker sets when a file may be replaced. Clients cannot send it.
const REPLACE_ARGUMENT: &str = "_replace";
/// Stands for a file in a folder that cannot be read, so it cannot be compared later.
const UNREAD: &str = "unread";
/// Files remembered across all sessions. A forgotten one is only asked about again.
const MAX_REMEMBERED: usize = 4096;

/// The session, the root and the path inside it.
type Key = (String, String, String);

#[derive(Clone, PartialEq, Eq)]
enum Known {
    /// The digest of what this session last wrote there.
    Wrote(String),
    /// A write found a file there, in a folder that cannot be read.
    Occupied,
}

#[derive(Default)]
struct Memory {
    files: BTreeMap<Key, Known>,
    order: VecDeque<Key>,
}

/// Where one write goes.
pub(crate) struct Destination<'a> {
    pub session: &'a str,
    pub root_name: &'a str,
    pub root: &'a dyn ScopedRoot,
    pub path: &'a str,
}
impl Destination<'_> {
    fn key(&self) -> Key {
        (
            self.session.to_owned(),
            self.root_name.to_owned(),
            self.path.to_owned(),
        )
    }
}

pub(crate) struct Publisher {
    unreadable: BTreeSet<String>,
    memory: Mutex<Memory>,
}

impl Publisher {
    pub fn new(grants: &[FilesystemGrant]) -> Self {
        Self {
            unreadable: grants
                .iter()
                .filter(|grant| !grant.read)
                .map(|grant| grant.name.clone())
                .collect(),
            memory: Mutex::default(),
        }
    }

    /// The file a write to `to` would replace. A folder that cannot be read reveals one only
    /// after a write was refused there.
    pub fn existing(&self, to: &Destination) -> Result<Option<ExistingFile>> {
        let known = self.known(to)?;
        if self.unreadable.contains(to.root_name) {
            return Ok(known.is_some().then(|| ExistingFile {
                fingerprint: UNREAD.into(),
                own: false,
                unseen: true,
            }));
        }
        Ok(fingerprint(to)?.map(|fingerprint| ExistingFile {
            own: known == Some(Known::Wrote(fingerprint.clone())),
            fingerprint,
            unseen: false,
        }))
    }

    /// Write `bytes`, replacing a file only when `args` carries the broker's permission for
    /// the contents that are still there.
    pub fn publish(&self, to: &Destination, bytes: &[u8], args: &Value) -> Result<()> {
        let path = Path::new(to.path);
        match args.get(REPLACE_ARGUMENT).and_then(Value::as_str) {
            Some(UNREAD) if self.unreadable.contains(to.root_name) => {
                to.root.write_atomic(path, bytes)?
            }
            Some(approved) => match fingerprint(to)? {
                Some(current) if current == approved => to.root.write_atomic(path, bytes)?,
                Some(_) => {
                    return Err(Error::new(
                        ErrorCode::Conflict,
                        "The file changed after it was checked, so it was not replaced. Read it again before writing",
                    ));
                }
                None => self.create(to, bytes)?,
            },
            None => self.create(to, bytes)?,
        }
        self.remember(to, Known::Wrote(hex::encode(Sha256::digest(bytes))))
    }

    /// Write `bytes` only where no file exists, and refuse where the platform cannot promise it.
    pub fn publish_new(&self, to: &Destination, bytes: &[u8]) -> Result<()> {
        to.root.write_new_atomic(Path::new(to.path), bytes)?;
        self.remember(to, Known::Wrote(hex::encode(Sha256::digest(bytes))))
    }

    fn create(&self, to: &Destination, bytes: &[u8]) -> Result<()> {
        let path = Path::new(to.path);
        match to.root.write_new_atomic(path, bytes) {
            Err(error) if error.code == ErrorCode::Unsupported && error.outcome_known => {
                // This platform cannot refuse to replace in one step: look first, then write.
                if !self.unreadable.contains(to.root_name) && fingerprint(to)?.is_none() {
                    return to.root.write_atomic(path, bytes);
                }
                self.occupied(to)
            }
            Err(error) if error.code == ErrorCode::Conflict && error.outcome_known => {
                self.occupied(to)
            }
            result => result,
        }
    }

    fn occupied(&self, to: &Destination) -> Result<()> {
        if self.unreadable.contains(to.root_name) {
            self.remember(to, Known::Occupied)?;
        }
        Err(Error::new(
            ErrorCode::Conflict,
            "A file may already exist there, so nothing was written. Choose a new name, or send the request again to ask the owner about replacing it",
        ))
    }

    fn known(&self, to: &Destination) -> Result<Option<Known>> {
        Ok(self.memory()?.files.get(&to.key()).cloned())
    }

    fn remember(&self, to: &Destination, known: Known) -> Result<()> {
        let mut memory = self.memory()?;
        let key = to.key();
        if memory.files.insert(key.clone(), known).is_none() {
            memory.order.push_back(key);
        }
        while memory.files.len() > MAX_REMEMBERED {
            let Some(oldest) = memory.order.pop_front() else {
                break;
            };
            memory.files.remove(&oldest);
        }
        Ok(())
    }

    fn memory(&self) -> Result<std::sync::MutexGuard<'_, Memory>> {
        self.memory
            .lock()
            .map_err(|_| Error::new(ErrorCode::Internal, "Written files lock poisoned").uncertain())
    }
}

/// The digest of the file at `to`, or `None` when there is none. A file that cannot be read
/// is an error: replacing it could lose changes nobody would notice.
fn fingerprint(to: &Destination) -> Result<Option<String>> {
    match to.root.read(Path::new(to.path), MAX_SCOPED_BINARY_BYTES) {
        Ok(bytes) => Ok(Some(hex::encode(Sha256::digest(&bytes)))),
        Err(error) if error.code == ErrorCode::NotFound => Ok(None),
        Err(error)
            if matches!(
                error.code,
                ErrorCode::PolicyDenied | ErrorCode::InvalidArgument
            ) =>
        {
            Err(error)
        }
        Err(_) => Err(Error::new(
            ErrorCode::Conflict,
            "The file already there could not be read to compare it, or is too large to, so it cannot be replaced. Choose a new name",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_platform_api::filesystem::Confinement;
    use serde_json::json;

    /// One folder holding at most one file, on a platform with or without no-replace writes.
    struct Folder {
        file: Mutex<Option<Vec<u8>>>,
        too_large: Mutex<bool>,
        readable: bool,
        no_replace: bool,
    }
    impl Folder {
        fn new(file: Option<&[u8]>, readable: bool, no_replace: bool) -> Self {
            Self {
                file: Mutex::new(file.map(<[u8]>::to_vec)),
                too_large: Mutex::default(),
                readable,
                no_replace,
            }
        }
        fn contents(&self) -> Option<Vec<u8>> {
            self.file.lock().unwrap().clone()
        }
    }
    impl ScopedRoot for Folder {
        fn confinement(&self) -> Confinement {
            Confinement::PinnedRootSingleChild
        }
        fn read(&self, _: &Path, _: usize) -> Result<Vec<u8>> {
            if !self.readable {
                return Err(Error::new(ErrorCode::PolicyDenied, "Root is not readable"));
            }
            if *self.too_large.lock().unwrap() {
                return Err(Error::new(ErrorCode::ResourceExhausted, "too large"));
            }
            self.contents()
                .ok_or_else(|| Error::new(ErrorCode::NotFound, "missing"))
        }
        fn write_atomic(&self, _: &Path, bytes: &[u8]) -> Result<()> {
            *self.file.lock().unwrap() = Some(bytes.to_vec());
            Ok(())
        }
        fn write_new_atomic(&self, path: &Path, bytes: &[u8]) -> Result<()> {
            if !self.no_replace {
                return Err(Error::new(ErrorCode::Unsupported, "no such operation"));
            }
            if self.contents().is_some() {
                return Err(Error::new(ErrorCode::Conflict, "exists"));
            }
            self.write_atomic(path, bytes)
        }
    }
    fn publisher(folder: &Folder) -> Publisher {
        Publisher::new(&[FilesystemGrant {
            name: "work".into(),
            path: "/work".into(),
            read: folder.readable,
            write: true,
        }])
    }
    fn to<'a>(folder: &'a Folder, session: &'a str) -> Destination<'a> {
        Destination {
            session,
            root_name: "work",
            root: folder,
            path: "notes.txt",
        }
    }

    #[test]
    fn a_session_rewrites_its_own_file_and_nobody_elses() {
        for no_replace in [true, false] {
            let folder = Folder::new(None, true, no_replace);
            let publisher = publisher(&folder);
            assert_eq!(publisher.existing(&to(&folder, "a")).unwrap(), None);
            publisher
                .publish(&to(&folder, "a"), b"one", &json!({}))
                .unwrap();
            let own = publisher.existing(&to(&folder, "a")).unwrap().unwrap();
            assert!(own.own);
            assert!(!publisher.existing(&to(&folder, "b")).unwrap().unwrap().own);
            publisher
                .publish(
                    &to(&folder, "a"),
                    b"two",
                    &json!({"_replace": own.fingerprint}),
                )
                .unwrap();
            assert_eq!(folder.contents().unwrap(), b"two");
            // Somebody else saves: the file no longer belongs to the session.
            folder
                .write_atomic(Path::new("notes.txt"), b"theirs")
                .unwrap();
            assert!(!publisher.existing(&to(&folder, "a")).unwrap().unwrap().own);
        }
    }

    #[test]
    fn a_file_that_appears_or_changes_after_the_check_is_kept() {
        for no_replace in [true, false] {
            let folder = Folder::new(None, true, no_replace);
            let publisher = publisher(&folder);
            assert_eq!(publisher.existing(&to(&folder, "a")).unwrap(), None);
            folder
                .write_atomic(Path::new("notes.txt"), b"theirs")
                .unwrap();
            let error = publisher
                .publish(&to(&folder, "a"), b"mine", &json!({}))
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            let seen = publisher.existing(&to(&folder, "a")).unwrap().unwrap();
            assert!(!seen.own);
            folder
                .write_atomic(Path::new("notes.txt"), b"theirs again")
                .unwrap();
            let error = publisher
                .publish(
                    &to(&folder, "a"),
                    b"mine",
                    &json!({"_replace": seen.fingerprint}),
                )
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert_eq!(folder.contents().unwrap(), b"theirs again");
        }
    }

    #[test]
    fn a_folder_that_cannot_be_read_refuses_first_and_asks_the_next_time() {
        for no_replace in [true, false] {
            let folder = Folder::new(Some(b"theirs"), false, no_replace);
            let publisher = publisher(&folder);
            assert_eq!(publisher.existing(&to(&folder, "a")).unwrap(), None);
            let error = publisher
                .publish(&to(&folder, "a"), b"mine", &json!({}))
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert_eq!(folder.contents().unwrap(), b"theirs");
            let seen = publisher.existing(&to(&folder, "a")).unwrap().unwrap();
            assert!(!seen.own && seen.unseen);
            publisher
                .publish(
                    &to(&folder, "a"),
                    b"mine",
                    &json!({"_replace": seen.fingerprint}),
                )
                .unwrap();
            assert_eq!(folder.contents().unwrap(), b"mine");
        }
    }

    #[test]
    fn a_file_that_cannot_be_compared_in_a_readable_folder_is_never_replaced() {
        for no_replace in [true, false] {
            let folder = Folder::new(Some(b"theirs"), true, no_replace);
            let publisher = publisher(&folder);
            let seen = publisher.existing(&to(&folder, "a")).unwrap().unwrap();
            assert!(!seen.unseen);
            // It grows past what can be read, before the question or while it is open.
            *folder.too_large.lock().unwrap() = true;
            let refused = publisher.existing(&to(&folder, "a")).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Conflict);
            for args in [
                json!({}),
                json!({"_replace": seen.fingerprint}),
                json!({"_replace": UNREAD}),
            ] {
                let refused = publisher
                    .publish(&to(&folder, "a"), b"mine", &args)
                    .unwrap_err();
                assert_eq!(refused.code, ErrorCode::Conflict);
                assert_eq!(folder.contents().unwrap(), b"theirs");
            }
        }
    }

    #[test]
    fn remembered_files_are_bounded_and_a_forgotten_one_is_asked_about() {
        let folder = Folder::new(Some(b"x"), true, true);
        let publisher = publisher(&folder);
        for index in 0..=MAX_REMEMBERED {
            let path = format!("{index}.txt");
            let to = Destination {
                path: &path,
                ..to(&folder, "a")
            };
            publisher
                .remember(&to, Known::Wrote(hex::encode(Sha256::digest(b"x"))))
                .unwrap();
        }
        let own = |path: &str| {
            let to = Destination {
                path,
                ..to(&folder, "a")
            };
            publisher.existing(&to).unwrap().unwrap().own
        };
        assert!(!own("0.txt"));
        assert!(own("1.txt"));
        assert_eq!(publisher.memory().unwrap().files.len(), MAX_REMEMBERED);
    }
}
