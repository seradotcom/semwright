//! Storage for project permission policies, with owner confirmation of every widening change.
//!
//! Each project has two documents in the owner's configuration directory: the working file,
//! which an owner or a tool may edit, and the copy the broker last saw the owner confirm. Only
//! the confirmed copy carries authority. A working file that differs is applied on its own only
//! when every difference removes authority; anything that would add authority waits until the
//! owner confirms the listed changes on a trusted surface.
//!
//! This detects an edited working file. It does not stop a process running as the same user
//! from rewriting both documents; that needs the agent to have no other route to the file.
use crate::project::{Change, ProjectPolicy};
use semwright_types::{Error, ErrorCode, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Largest policy document the store reads.
pub const MAX_POLICY_BYTES: u64 = 1 << 20;

/// What the store found for one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No policy exists for this project yet.
    Missing,
    /// The policy in force.
    Confirmed(Box<ProjectPolicy>),
    /// The working file would add authority. `active` stays in force (nothing, for a project
    /// that never had a confirmed policy) until the owner confirms `proposed`.
    Pending {
        active: Option<Box<ProjectPolicy>>,
        proposed: Box<ProjectPolicy>,
        changes: Vec<Change>,
    },
}

impl Loaded {
    /// Whether both carry the same authority and wait for the same decision. Usage counters
    /// do not count: work that goes on while the owner reads changes them.
    pub fn same_as(&self, other: &Self) -> Result<bool> {
        let digests = |loaded: &Self| -> Result<(Option<String>, Option<String>)> {
            let digest = |policy: &ProjectPolicy| policy.digest();
            Ok(match loaded {
                Self::Missing => (None, None),
                Self::Confirmed(policy) => (Some(digest(policy)?), None),
                Self::Pending {
                    active, proposed, ..
                } => (
                    active.as_deref().map(digest).transpose()?,
                    Some(digest(proposed)?),
                ),
            })
        };
        Ok(digests(self)? == digests(other)?)
    }

    /// The policy in force.
    pub fn active(&self) -> Option<&ProjectPolicy> {
        match self {
            Self::Missing => None,
            Self::Confirmed(policy) => Some(policy),
            Self::Pending { active, .. } => active.as_deref(),
        }
    }
}

/// Directory of project policies. The caller chooses a directory outside every filesystem root
/// granted to agents.
#[derive(Debug, Clone)]
pub struct ProjectStore {
    dir: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

impl ProjectStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn paths(&self, id: &str) -> Result<(PathBuf, PathBuf)> {
        if !valid_id(id) {
            return Err(Error::invalid("Project identifiers are short plain names"));
        }
        Ok((
            self.dir.join(format!("{id}.json")),
            self.dir.join(format!("{id}.confirmed.json")),
        ))
    }

    /// Read one document. `authority` is set for the confirmed copy, which must also be
    /// private to the owner; the working file only has to be the owner's regular file, because
    /// an editor may save it with wider permissions and it carries no authority by itself.
    fn read(path: &Path, id: &str, authority: bool) -> Result<Option<ProjectPolicy>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || metadata.len() > MAX_POLICY_BYTES {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "A project policy must be a regular file of bounded size",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != semwright_platform_services::current_uid()
                || metadata.nlink() != 1
                || (authority && metadata.mode() & 0o077 != 0)
            {
                return Err(Error::new(
                    ErrorCode::PolicyDenied,
                    "A project policy must be a single-link file owned by this user, and the confirmed copy must be private",
                ));
            }
        }
        #[cfg(windows)]
        let bytes = if authority {
            // A client can see this error, so it does not carry the local path.
            semwright_platform_services::read_owner_private_data_file(path, MAX_POLICY_BYTES)
                .map_err(|error| {
                    Error::new(
                        error.code,
                        "The confirmed project policy, or a folder above it, can be read or changed by other accounts, or could not be read",
                    )
                })?
        } else {
            fs::read(path)?
        };
        #[cfg(not(windows))]
        let bytes = {
            let _ = authority;
            fs::read(path)?
        };
        let policy: ProjectPolicy = serde_json::from_slice(&bytes)
            .map_err(|_| Error::invalid("The project policy file is not a valid policy"))?;
        policy.validate()?;
        if policy.id != id {
            return Err(Error::invalid(
                "The project policy file belongs to another project",
            ));
        }
        Ok(Some(policy))
    }

    fn write(&self, path: &Path, policy: &ProjectPolicy) -> Result<()> {
        policy.validate()?;
        semwright_platform_services::private_data_directory(&self.dir)?;
        let body = serde_json::to_vec_pretty(policy)?;
        let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
        let result = (|| -> Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&body)?;
            file.sync_all()?;
            drop(file);
            #[cfg(windows)]
            semwright_platform_services::protect_owner_only_file(&temporary)?;
            fs::rename(&temporary, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }

    /// Read the policy for `id`. Differences that only remove authority are applied and
    /// recorded as confirmed; a difference that adds authority is returned as pending.
    pub fn load(&self, id: &str) -> Result<Loaded> {
        let (working_path, confirmed_path) = self.paths(id)?;
        let confirmed = Self::read(&confirmed_path, id, true)?;
        // A working file that cannot be read never replaces a confirmed policy.
        // [`ProjectStore::working_problem`] reports it to the owner.
        let working = match (Self::read(&working_path, id, false), &confirmed) {
            (Ok(working), _) => working,
            (Err(_), Some(confirmed)) => return Ok(Loaded::Confirmed(Box::new(confirmed.clone()))),
            (Err(error), None) => return Err(error),
        };
        match (confirmed, working) {
            (None, None) => Ok(Loaded::Missing),
            (Some(confirmed), None) => Ok(Loaded::Confirmed(Box::new(confirmed))),
            (None, Some(proposed)) => Ok(Loaded::Pending {
                active: None,
                changes: vec![Change {
                    text: format!("New permission policy for {}", proposed.name),
                    widens: true,
                }],
                proposed: Box::new(proposed),
            }),
            (Some(confirmed), Some(working)) => {
                if working.digest()? == confirmed.digest()? {
                    return Ok(Loaded::Confirmed(Box::new(confirmed)));
                }
                let changes = confirmed.changes_to(&working);
                if changes.iter().any(|change| change.widens) {
                    return Ok(Loaded::Pending {
                        active: Some(Box::new(confirmed)),
                        proposed: Box::new(working),
                        changes,
                    });
                }
                // Usage counters live in the broker's copy; an edited file must not reset them.
                let mut narrowed = working;
                for rule in &mut narrowed.rules {
                    if let Some(known) = confirmed.rules.iter().find(|entry| entry.id == rule.id) {
                        rule.last_used = known.last_used;
                        rule.uses = known.uses;
                    }
                }
                self.write(&confirmed_path, &narrowed)?;
                self.write(&working_path, &narrowed)?;
                Ok(Loaded::Confirmed(Box::new(narrowed)))
            }
        }
    }

    /// Identifiers of every project with a policy file, confirmed or proposed, sorted. Files
    /// whose names are not project identifiers are skipped.
    pub fn ids(&self) -> Result<Vec<String>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut ids = std::collections::BTreeSet::new();
        for entry in entries {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            let id = name
                .strip_suffix(".confirmed.json")
                .or_else(|| name.strip_suffix(".json"));
            if let Some(id) = id.filter(|id| valid_id(id)) {
                ids.insert(id.to_string());
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// Why the working file of `id` is being ignored, when it is. The confirmed policy stays
    /// in force meanwhile, so surfaces that list permissions show this to the owner.
    pub fn working_problem(&self, id: &str) -> Option<String> {
        let (working_path, _) = self.paths(id).ok()?;
        Self::read(&working_path, id, false)
            .err()
            .map(|error| error.to_string())
    }

    /// Write `policy` as the working file only. It carries no authority until the owner
    /// confirms it; an existing working file is replaced.
    pub fn propose(&self, policy: &ProjectPolicy) -> Result<()> {
        let (working_path, _) = self.paths(&policy.id)?;
        self.write(&working_path, policy)
    }

    /// Record `policy` as confirmed by the owner. Call only after the owner approved the listed
    /// changes on a trusted surface; this function cannot check that.
    pub fn confirm(&self, policy: &ProjectPolicy) -> Result<()> {
        let (working_path, confirmed_path) = self.paths(&policy.id)?;
        self.write(&confirmed_path, policy)?;
        self.write(&working_path, policy)
    }

    /// Save a change the broker made itself without the owner: recording use, suspending,
    /// revoking, or stopping rules after revalidation. Refused when it would add authority to
    /// the confirmed policy.
    pub fn save_narrowing(&self, policy: &ProjectPolicy) -> Result<()> {
        let (working_path, confirmed_path) = self.paths(&policy.id)?;
        let confirmed = Self::read(&confirmed_path, &policy.id, true)?.ok_or_else(|| {
            Error::new(
                ErrorCode::PolicyDenied,
                "This project has no confirmed permission policy",
            )
        })?;
        if confirmed
            .changes_to(policy)
            .iter()
            .any(|change| change.widens)
        {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "Only the owner can give a project more permissions",
            ));
        }
        // An owner edit that is still waiting for confirmation stays as written. It keeps
        // waiting, and whatever it would undo of this change counts as widening on the next
        // load.
        let follows = match Self::read(&working_path, &policy.id, false) {
            Ok(Some(working)) => working.digest()? == confirmed.digest()?,
            Ok(None) => true,
            Err(_) => false,
        };
        self.write(&confirmed_path, policy)?;
        if follows {
            self.write(&working_path, policy)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Effect, Never, ProjectRequest, Rule, RuleState, Setting};
    use semwright_types::Risk;
    use std::collections::BTreeSet;

    fn policy() -> ProjectPolicy {
        ProjectPolicy::start_working(
            "robotgame",
            "RobotGame",
            "/projects/robotgame",
            ["org.blender.Blender".to_string()],
        )
        .unwrap()
    }

    fn rule(id: &str) -> Rule {
        let effects: BTreeSet<Effect> = [Effect::ModifyFile].into();
        Rule::from_request(
            &ProjectRequest {
                command: "material.set",
                risk: Risk::MutatingReversible,
                app: Some("org.blender.Blender"),
                provider: "driver:blender",
                provider_version: Some("1.1.0"),
                typed: true,
                path: Some("assets/robot.blend"),
                effects: &effects,
            },
            id,
            "approval card",
            0,
        )
        .unwrap()
    }

    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    fn edit_working(store: &ProjectStore, policy: &ProjectPolicy) {
        let path = store.dir.join(format!("{}.json", policy.id));
        fs::write(path, serde_json::to_vec(policy).unwrap()).unwrap();
    }

    #[test]
    fn a_policy_survives_a_restart() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        assert_eq!(store.load("robotgame").unwrap(), Loaded::Missing);
        let mut saved = policy();
        saved.remember(rule("r1")).unwrap();
        store.confirm(&saved).unwrap();
        let again = ProjectStore::new(dir.path());
        assert_eq!(
            again.load("robotgame").unwrap(),
            Loaded::Confirmed(Box::new(saved))
        );
    }

    #[test]
    fn a_first_policy_written_by_hand_waits_for_the_owner() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        fs::create_dir_all(dir.path()).unwrap();
        edit_working(&store, &policy());
        match store.load("robotgame").unwrap() {
            Loaded::Pending {
                active, changes, ..
            } => {
                assert!(active.is_none());
                assert!(changes[0].widens);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_edit_that_adds_authority_waits_for_the_owner() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        let confirmed = policy();
        store.confirm(&confirmed).unwrap();

        let mut edited = confirmed.clone();
        edited.effects.insert(Effect::ModifyFile, Setting::Allow);
        edited.remember(rule("r1")).unwrap();
        edit_working(&store, &edited);
        match store.load("robotgame").unwrap() {
            Loaded::Pending {
                active,
                proposed,
                changes,
            } => {
                assert_eq!(active, Some(Box::new(confirmed.clone())));
                assert_eq!(*proposed, edited);
                assert_eq!(changes.iter().filter(|change| change.widens).count(), 2);
            }
            other => panic!("{other:?}"),
        }
        // Still pending on the next load: nothing was applied on its own.
        assert!(matches!(
            store.load("robotgame").unwrap(),
            Loaded::Pending { .. }
        ));
        store.confirm(&edited).unwrap();
        assert_eq!(
            store.load("robotgame").unwrap(),
            Loaded::Confirmed(Box::new(edited))
        );
    }

    #[test]
    fn an_edit_that_only_removes_authority_applies_and_keeps_use_counts() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        let mut confirmed = policy();
        confirmed.remember(rule("r1")).unwrap();
        confirmed.remember(rule("r2")).unwrap();
        confirmed.record_use("r1", 77);
        store.confirm(&confirmed).unwrap();

        let mut edited = policy();
        edited.remember(rule("r1")).unwrap();
        edited.never.insert(Never::Overwrite);
        edited.effects.insert(Effect::Export, Setting::Ask);
        edit_working(&store, &edited);
        match store.load("robotgame").unwrap() {
            Loaded::Confirmed(applied) => {
                assert_eq!(applied.rules.len(), 1);
                assert_eq!(applied.rules[0].uses, 1);
                assert_eq!(applied.rules[0].last_used, Some(77));
                assert!(applied.never.contains(&Never::Overwrite));
            }
            other => panic!("{other:?}"),
        }
        // Putting the removed rule back is a widening change again.
        edit_working(&store, &confirmed);
        assert!(matches!(
            store.load("robotgame").unwrap(),
            Loaded::Pending { .. }
        ));
    }

    #[test]
    fn the_broker_can_narrow_but_not_widen_on_its_own() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        let mut confirmed = policy();
        confirmed.remember(rule("r1")).unwrap();
        assert!(store.save_narrowing(&confirmed).is_err());
        store.confirm(&confirmed).unwrap();

        let mut used = confirmed.clone();
        used.record_use("r1", 5);
        used.suspend("r1", "The project folder changed").unwrap();
        store.save_narrowing(&used).unwrap();
        assert_eq!(
            store.load("robotgame").unwrap(),
            Loaded::Confirmed(Box::new(used))
        );

        let error = store.save_narrowing(&confirmed).unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        let mut revoked = confirmed.clone();
        revoked.revoke("r1").unwrap();
        store.save_narrowing(&revoked).unwrap();
        let mut wider = revoked.clone();
        wider.other_apps.edit = Setting::Allow;
        assert!(store.save_narrowing(&wider).is_err());
    }

    #[test]
    fn unreadable_or_foreign_files_never_gain_authority() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        let confirmed = policy();
        store.confirm(&confirmed).unwrap();
        fs::write(dir.path().join("robotgame.json"), b"{ not json").unwrap();
        assert_eq!(
            store.load("robotgame").unwrap(),
            Loaded::Confirmed(Box::new(confirmed.clone()))
        );

        let mut other = confirmed.clone();
        other.id = "another".into();
        fs::write(
            dir.path().join("robotgame.json"),
            serde_json::to_vec(&other).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.load("robotgame").unwrap(),
            Loaded::Confirmed(Box::new(confirmed))
        );
        assert!(store.load("../robotgame").is_err());
        assert!(store.load("").is_err());

        let empty = private_dir();
        let fresh = ProjectStore::new(empty.path());
        fs::write(empty.path().join("robotgame.json"), b"{ not json").unwrap();
        assert!(fresh.load("robotgame").is_err());
    }

    #[test]
    fn a_broker_change_keeps_an_owner_edit_that_is_waiting() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        let mut confirmed = policy();
        confirmed.remember(rule("r1")).unwrap();
        store.confirm(&confirmed).unwrap();

        let mut edited = confirmed.clone();
        edited.effects.insert(Effect::Clipboard, Setting::Allow);
        edit_working(&store, &edited);

        let mut suspended = confirmed.clone();
        suspended.suspend("r1", "The owner stopped it").unwrap();
        store.save_narrowing(&suspended).unwrap();

        match store.load("robotgame").unwrap() {
            Loaded::Pending {
                active, proposed, ..
            } => {
                assert_eq!(active.unwrap().rules[0].state, RuleState::Suspended);
                assert_eq!(proposed.effects[&Effect::Clipboard], Setting::Allow);
            }
            other => panic!("expected a pending edit, got {other:?}"),
        }
        assert!(store.working_problem("robotgame").is_none());
        fs::write(dir.path().join("robotgame.json"), b"{ not json").unwrap();
        assert!(store.working_problem("robotgame").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_confirmed_copy_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        store.confirm(&policy()).unwrap();
        let confirmed = dir.path().join("robotgame.confirmed.json");
        fs::set_permissions(&confirmed, fs::Permissions::from_mode(0o664)).unwrap();
        assert!(store.load("robotgame").is_err());
        fs::set_permissions(&confirmed, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&confirmed, dir.path().join("alias")).unwrap();
        assert!(store.load("robotgame").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn policy_files_are_private_and_links_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        store.confirm(&policy()).unwrap();
        for name in ["robotgame.json", "robotgame.confirmed.json"] {
            let mode = fs::metadata(dir.path().join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        let elsewhere = dir.path().join("elsewhere.json");
        fs::write(&elsewhere, serde_json::to_vec(&policy()).unwrap()).unwrap();
        fs::remove_file(dir.path().join("robotgame.confirmed.json")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("robotgame.confirmed.json"))
            .unwrap();
        assert!(store.load("robotgame").is_err());
    }

    #[test]
    fn ids_lists_each_project_once() {
        let dir = private_dir();
        let store = ProjectStore::new(dir.path());
        assert!(store.ids().unwrap().is_empty());
        let policy = ProjectPolicy::start_working("robot", "Robot", "/robot", Vec::new()).unwrap();
        store.confirm(&policy).unwrap();
        let other = ProjectPolicy::start_working("film", "Film", "/film", Vec::new()).unwrap();
        store.propose(&other).unwrap();
        fs::write(dir.path().join("not a project.json"), b"{}").unwrap();
        assert_eq!(store.ids().unwrap(), vec!["film", "robot"]);
    }
}
