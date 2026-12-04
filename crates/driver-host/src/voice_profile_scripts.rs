//! Host-side staging for the fixed Python sources used by voice alignment.
use crate::profile_observation::{VOICE_LAUNCHER_NAME, sha256_bytes};
use semwright_types::{Error, ErrorCode, Result};
use std::{fs::OpenOptions, io::Write, path::Path};
use tempfile::{Builder, TempDir};

#[cfg(target_os = "linux")]
pub(crate) const ROOT_NAME: &str = "alignment-profile";
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;

#[cfg(target_os = "linux")]
const PROFILE_FILES: [(&str, &str); 4] = [
    (
        "__main__.py",
        "bcc52000e8638e29e6b92225f7352d936cbf58599399225ba0396c8732af88fe",
    ),
    (
        "alignment_contract.py",
        "cf63e26be28d143e1ee541e93ce5d55c3f438ac9edb791ae6153f4764041ded6",
    ),
    (
        "alignment_runtime_bridge.py",
        "ffca843d76030f264bd017285154f2cbb7fca8818e7eeed8d04d7e7715d8e15b",
    ),
    (
        "audio_alignment_worker.py",
        "60cfbdfe02796b0ee6333808a0c847c1642a0ff80a400e3ee88933570bf5ab42",
    ),
];

pub(crate) struct VoiceProfileScripts {
    directory: TempDir,
    sha256: String,
}

impl VoiceProfileScripts {
    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }
}

fn stage<'a>(
    state: &Path,
    pins: impl IntoIterator<Item = (&'a str, &'a str)>,
    read: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<VoiceProfileScripts> {
    let directory = Builder::new().prefix("voice-profile-").tempdir_in(state)?;
    let mut identity = b"semwright.voice-profile-scripts/1\0".to_vec();
    for (name, expected) in pins {
        let bytes = read(name)?;
        if bytes.is_empty() || bytes.len() > MAX_SCRIPT_BYTES || sha256_bytes(&bytes) != expected {
            return Err(Error::new(
                ErrorCode::PolicyDenied,
                "A voice alignment script differs from its pinned original",
            ));
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o400);
        }
        let mut output = options.open(directory.path().join(name))?;
        output.write_all(&bytes)?;
        output.sync_all()?;
        identity.extend_from_slice(name.as_bytes());
        identity.push(0);
        identity.extend_from_slice(expected.as_bytes());
        identity.push(0);
    }
    Ok(VoiceProfileScripts {
        directory,
        sha256: sha256_bytes(&identity),
    })
}

#[cfg(any(target_os = "linux", test))]
pub(crate) enum VoiceProfileMount {
    OtherTool,
    Unavailable,
    Staged(VoiceProfileScripts),
}

#[cfg(any(target_os = "linux", test))]
impl VoiceProfileMount {
    #[cfg(target_os = "linux")]
    /// A rejected profile must leave ordinary audio diagnostics available.
    pub(crate) fn prepare(
        manifest: &semwright_driver_sdk::Manifest,
        roots: &[semwright_policy::FilesystemGrant],
        state: &Path,
        retained_manifest: bool,
    ) -> Self {
        if manifest.id != "audio-analysis"
            || manifest.protocol < 7
            || !manifest.interfaces.host_tools
        {
            return Self::OtherTool;
        }
        if !retained_manifest {
            return Self::Unavailable;
        }
        stage_selected(manifest, roots, state)
            .map(Self::Staged)
            .unwrap_or(Self::Unavailable)
    }

    pub(crate) fn sha256(&self) -> Option<&str> {
        match self {
            Self::Staged(scripts) => Some(scripts.sha256()),
            _ => None,
        }
    }

    pub(crate) fn for_tool(&self, name: &str) -> Result<Option<&Path>> {
        match self {
            _ if name != VOICE_LAUNCHER_NAME => Ok(None),
            Self::OtherTool => Ok(None),
            Self::Staged(scripts) => Ok(Some(scripts.path())),
            Self::Unavailable => Err(Error::new(
                ErrorCode::Unsupported,
                "Voice alignment requires the Host-staged launcher sources",
            )),
        }
    }
}

#[cfg(target_os = "linux")]
fn stage_selected(
    manifest: &semwright_driver_sdk::Manifest,
    roots: &[semwright_policy::FilesystemGrant],
    state: &Path,
) -> Option<VoiceProfileScripts> {
    use semwright_platform_api::filesystem::ScopedFilesystem;
    if !manifest.tools.iter().any(|tool| {
        tool.name == VOICE_LAUNCHER_NAME && tool.mounts.iter().any(|root| root == ROOT_NAME)
    }) || !manifest
        .mounts
        .iter()
        .any(|mount| mount.root == ROOT_NAME && mount.read_only && !mount.execute)
    {
        return None;
    }
    let grant = roots
        .iter()
        .find(|grant| grant.name == ROOT_NAME && grant.read)?;
    let root = semwright_platform_services::filesystem()
        .open_root(&grant.path, true, false)
        .ok()?;
    stage(state, PROFILE_FILES, |name| {
        root.read(Path::new(name), MAX_SCRIPT_BYTES)
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILES: [(&str, &[u8]); 2] = [
        ("__main__.py", b"fixed launcher"),
        ("alignment_runtime_bridge.py", b"fixed bridge"),
    ];

    #[test]
    fn host_voice_scripts_stage_only_the_exact_roster() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::create_dir(&source).unwrap();
        for (name, bytes) in FILES {
            std::fs::write(source.join(name), bytes).unwrap();
        }
        std::fs::write(source.join("unsolicited.py"), b"not in the pinned profile").unwrap();
        let pins = FILES.map(|(name, bytes)| (name, sha256_bytes(bytes)));
        let staged = stage(
            temp.path(),
            pins.iter().map(|(name, digest)| (*name, digest.as_str())),
            |name| Ok(std::fs::read(source.join(name))?),
        )
        .unwrap();
        let target = staged.path().to_path_buf();
        let staged = VoiceProfileMount::Staged(staged);
        assert_eq!(
            staged.for_tool(VOICE_LAUNCHER_NAME).unwrap(),
            Some(target.as_path())
        );
        assert_eq!(staged.for_tool("audio-meter").unwrap(), None);
        assert_eq!(staged.sha256().unwrap().len(), 64);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), FILES.len());
        std::fs::write(source.join(FILES[0].0), b"changed after verification").unwrap();
        assert_eq!(std::fs::read(target.join(FILES[0].0)).unwrap(), FILES[0].1);
        assert_eq!(std::fs::read(target.join(FILES[1].0)).unwrap(), FILES[1].1);
        assert!(!target.join("unsolicited.py").exists());
        drop(staged);
        assert!(!target.exists());
    }

    #[test]
    fn missing_host_voice_scripts_only_block_the_selected_launcher() {
        let unavailable = VoiceProfileMount::Unavailable;
        assert!(unavailable.for_tool(VOICE_LAUNCHER_NAME).is_err());
        assert_eq!(unavailable.for_tool("audio-meter").unwrap(), None);
        assert_eq!(
            VoiceProfileMount::OtherTool
                .for_tool(VOICE_LAUNCHER_NAME)
                .unwrap(),
            None
        );
        assert!(unavailable.sha256().is_none());
    }

    #[test]
    fn host_voice_scripts_reject_changed_bytes_without_leaving_a_mount() {
        let temp = tempfile::tempdir().unwrap();
        let pins = FILES.map(|(_, bytes)| sha256_bytes(bytes));
        let staged = stage(
            temp.path(),
            FILES
                .map(|(name, _)| name)
                .iter()
                .zip(&pins)
                .map(|(name, digest)| (*name, digest.as_str())),
            |name| {
                Ok(if name == FILES[0].0 {
                    FILES[0].1.to_vec()
                } else {
                    b"replaced".to_vec()
                })
            },
        );
        assert!(staged.is_err());
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
