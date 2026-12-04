//! Host-side staging for the fixed Python sources and model used by voice alignment.
use crate::profile_observation::{VOICE_LAUNCHER_NAME, VoiceProfileResources, sha256_bytes};
use semwright_types::{Error, ErrorCode, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::Path,
};
use tempfile::{Builder, TempDir};

const PROFILE_ROOT: &str = "alignment-profile";
const CHECKPOINT_ROOT: &str = "alignment-checkpoint";
const CHECKPOINT_FILE: &str = "checkpoint.pt";
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
#[cfg(target_os = "linux")]
const CHECKPOINT_BYTES: u64 = 377_664_473;
#[cfg(target_os = "linux")]
const CHECKPOINT_SHA256: &str = "488fd4f16de84438ffc945334278c1b9fb9b7159a806c1080b16111a958c945d";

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
        let mut output = new_readonly_stage_file(&directory, name)?;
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

fn new_readonly_stage_file(directory: &TempDir, name: &str) -> Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o400);
    }
    Ok(options.open(directory.path().join(name))?)
}

struct CheckpointWriter {
    file: File,
    digest: Sha256,
    remaining: u64,
}

impl Write for CheckpointWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Checkpoint size exceeded",
            ));
        }
        let written = self.file.write(bytes)?;
        self.digest.update(&bytes[..written]);
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

struct VoiceCheckpoint {
    directory: TempDir,
    sha256: String,
    bytes: u64,
}

impl VoiceCheckpoint {
    fn path(&self) -> &Path {
        self.directory.path()
    }
}

fn stage_checkpoint(
    state: &Path,
    bytes: u64,
    expected_sha256: &str,
    copy: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<VoiceCheckpoint> {
    if bytes == 0 {
        return Err(Error::invalid("Voice checkpoint must not be empty"));
    }
    let directory = Builder::new()
        .prefix("voice-checkpoint-")
        .tempdir_in(state)?;
    let mut writer = CheckpointWriter {
        file: new_readonly_stage_file(&directory, CHECKPOINT_FILE)?,
        digest: Sha256::new(),
        remaining: bytes,
    };
    copy(&mut writer)?;
    let sha256 = hex::encode(writer.digest.finalize());
    if writer.remaining != 0 || sha256 != expected_sha256 {
        return Err(Error::new(
            ErrorCode::PolicyDenied,
            "Voice checkpoint differs from its pinned original",
        ));
    }
    writer.file.sync_all()?;
    drop(writer.file);
    Ok(VoiceCheckpoint {
        directory,
        sha256,
        bytes,
    })
}

pub(crate) struct VoiceProfileRoots {
    scripts: VoiceProfileScripts,
    checkpoint: VoiceCheckpoint,
}

impl VoiceProfileRoots {
    pub(crate) fn source_for_mount(&self, root: &str) -> Option<&Path> {
        match root {
            PROFILE_ROOT => Some(self.scripts.path()),
            CHECKPOINT_ROOT => Some(self.checkpoint.path()),
            _ => None,
        }
    }

    fn identity(&self) -> VoiceProfileResources {
        VoiceProfileResources {
            scripts_sha256: self.scripts.sha256().to_owned(),
            checkpoint_sha256: self.checkpoint.sha256.clone(),
            checkpoint_bytes: self.checkpoint.bytes,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) enum VoiceProfileMount {
    OtherTool,
    Unavailable,
    Staged(VoiceProfileRoots),
}

#[cfg(any(target_os = "linux", test))]
impl VoiceProfileMount {
    /// A rejected profile must leave ordinary audio diagnostics available.
    #[cfg(target_os = "linux")]
    pub(crate) async fn prepare(
        manifest: &semwright_driver_sdk::Manifest,
        roots: &[semwright_policy::FilesystemGrant],
        state: &Path,
        retained_manifest: bool,
    ) -> Result<Self> {
        if manifest.id != "audio-analysis"
            || manifest.protocol < 7
            || !manifest.interfaces.host_tools
        {
            return Ok(Self::OtherTool);
        }
        if !retained_manifest {
            return Ok(Self::Unavailable);
        }
        let manifest = manifest.clone();
        let roots = roots.to_vec();
        let state = state.to_owned();
        let staged = tokio::task::spawn_blocking(move || stage_selected(&manifest, &roots, &state))
            .await
            .map_err(|_| Error::new(ErrorCode::Internal, "Voice profile staging did not finish"))?;
        Ok(staged.map(Self::Staged).unwrap_or(Self::Unavailable))
    }

    pub(crate) fn identity(&self) -> Option<VoiceProfileResources> {
        match self {
            Self::Staged(roots) => Some(roots.identity()),
            _ => None,
        }
    }

    pub(crate) fn for_tool(&self, name: &str) -> Result<Option<&VoiceProfileRoots>> {
        match self {
            _ if name != VOICE_LAUNCHER_NAME => Ok(None),
            Self::OtherTool => Ok(None),
            Self::Staged(roots) => Ok(Some(roots)),
            Self::Unavailable => Err(Error::new(
                ErrorCode::Unsupported,
                "Voice alignment requires the Host-staged launcher sources and checkpoint",
            )),
        }
    }
}

#[cfg(target_os = "linux")]
fn stage_selected(
    manifest: &semwright_driver_sdk::Manifest,
    roots: &[semwright_policy::FilesystemGrant],
    state: &Path,
) -> Option<VoiceProfileRoots> {
    use semwright_platform_api::filesystem::ScopedFilesystem;
    let launcher = manifest
        .tools
        .iter()
        .find(|tool| tool.name == VOICE_LAUNCHER_NAME)?;
    let filesystem = semwright_platform_services::filesystem();
    let open = |name: &str| {
        if !launcher.mounts.iter().any(|root| root == name)
            || !manifest
                .mounts
                .iter()
                .any(|mount| mount.root == name && mount.read_only && !mount.execute)
        {
            return None;
        }
        let grant = roots
            .iter()
            .find(|grant| grant.name == name && grant.read)?;
        filesystem.open_root(&grant.path, true, false).ok()
    };
    let script_grant = open(PROFILE_ROOT)?;
    let checkpoint_grant = open(CHECKPOINT_ROOT)?;
    let scripts = stage(state, PROFILE_FILES, |name| {
        script_grant.read(Path::new(name), MAX_SCRIPT_BYTES)
    })
    .ok()?;
    let checkpoint = stage_checkpoint(state, CHECKPOINT_BYTES, CHECKPOINT_SHA256, |writer| {
        checkpoint_grant.copy_file_exact_to(Path::new(CHECKPOINT_FILE), CHECKPOINT_BYTES, writer)
    })
    .ok()?;
    Some(VoiceProfileRoots {
        scripts,
        checkpoint,
    })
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
        let bytes = b"fixture model";
        let checkpoint = stage_checkpoint(
            temp.path(),
            bytes.len() as u64,
            &sha256_bytes(bytes),
            |output| {
                output.write_all(bytes)?;
                Ok(())
            },
        )
        .unwrap();
        let checkpoint_dir = checkpoint.path().to_owned();
        let staged = VoiceProfileMount::Staged(VoiceProfileRoots {
            scripts: staged,
            checkpoint,
        });
        let roots = staged.for_tool(VOICE_LAUNCHER_NAME).unwrap().unwrap();
        assert_eq!(roots.source_for_mount(PROFILE_ROOT), Some(target.as_path()));
        assert_eq!(
            roots.source_for_mount(CHECKPOINT_ROOT),
            Some(checkpoint_dir.as_path())
        );
        assert!(roots.source_for_mount("analysis-input").is_none());
        assert!(staged.for_tool("audio-meter").unwrap().is_none());
        let identity = staged.identity().unwrap();
        assert_eq!(identity.scripts_sha256.len(), 64);
        assert_eq!(identity.checkpoint_sha256, sha256_bytes(bytes));
        assert_eq!(identity.checkpoint_bytes, bytes.len() as u64);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), FILES.len());
        std::fs::write(source.join(FILES[0].0), b"changed after verification").unwrap();
        assert_eq!(std::fs::read(target.join(FILES[0].0)).unwrap(), FILES[0].1);
        assert_eq!(std::fs::read(target.join(FILES[1].0)).unwrap(), FILES[1].1);
        assert!(!target.join("unsolicited.py").exists());
        drop(staged);
        assert!(!target.exists());
    }

    #[test]
    fn host_voice_checkpoint_retains_only_the_exact_verified_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let original = b"bounded checkpoint fixture";
        let source = temp.path().join("original.bin");
        std::fs::write(&source, original).unwrap();
        let checkpoint = stage_checkpoint(
            temp.path(),
            original.len() as u64,
            &sha256_bytes(original),
            |writer| {
                let mut input = std::fs::File::open(&source)?;
                std::io::copy(&mut input, writer)?;
                Ok(())
            },
        )
        .unwrap();
        let staged = checkpoint.path().join(CHECKPOINT_FILE);
        std::fs::write(&source, b"replaced after verification").unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), original);
        assert_eq!(std::fs::read_dir(checkpoint.path()).unwrap().count(), 1);
        drop(checkpoint);
        assert!(!staged.exists());
    }

    #[test]
    fn host_voice_checkpoint_discards_partial_or_unpinned_copies() {
        let temp = tempfile::tempdir().unwrap();
        let correct = b"123456";
        let digest = sha256_bytes(correct);
        for bytes in [
            b"12".as_slice(),
            b"12345x".as_slice(),
            b"1234567".as_slice(),
        ] {
            let result = stage_checkpoint(temp.path(), correct.len() as u64, &digest, |writer| {
                writer.write_all(bytes)?;
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn missing_host_voice_scripts_only_block_the_selected_launcher() {
        let unavailable = VoiceProfileMount::Unavailable;
        assert!(unavailable.for_tool(VOICE_LAUNCHER_NAME).is_err());
        assert!(unavailable.for_tool("audio-meter").unwrap().is_none());
        assert!(
            VoiceProfileMount::OtherTool
                .for_tool(VOICE_LAUNCHER_NAME)
                .unwrap()
                .is_none()
        );
        assert!(unavailable.identity().is_none());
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
