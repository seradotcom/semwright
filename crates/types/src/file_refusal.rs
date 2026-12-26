//! A change a driver or add-on refused before making it, because somebody else got there first (the
//! file or the open scene is not as its session last saw it) or because the file itself or the disk
//! does not allow it. The reason is one of the words below and the message is written here, so
//! nothing from the file or the application crosses with it.
use crate::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileRefusal {
    /// Someone else saved the file after this session opened or saved it.
    ChangedOnDisk,
    /// The file exists and the open scene did not come from it.
    NotOpened,
    /// Another program has the document open.
    InUse,
    /// The file itself is marked read-only.
    ReadOnly,
    /// The scene open in the editor changed after the session looked at it.
    SceneChanged,
    /// The command only makes new files and there is already one with this name.
    Exists,
    /// The application could not write the file.
    NotWritten,
    /// The application could not read the file.
    NotReadable,
    /// The disk has so little space left that the rest is kept for saves.
    DiskAlmostFull,
}

impl FileRefusal {
    fn text(self) -> &'static str {
        match self {
            Self::ChangedOnDisk => {
                "Nothing was saved: the file changed on disk after this session last read it, so saving would erase someone else's work. Tell the user. Save under a new name with file.save_new, or open the file again and repeat the changes on it. Use file.save with replace: true only if the user agrees to lose what is on disk"
            }
            Self::NotOpened => {
                "Nothing was saved: a file with this name already exists and it is not the one open in this session. Choose a new name, or open that file first. Use file.save with replace: true only if the user agrees to lose what is on disk"
            }
            Self::InUse => {
                "Nothing was changed: the document is open in another program, which may hold changes that are not saved yet. Try again in a moment. If it stays open, tell the user"
            }
            Self::ReadOnly => {
                "Nothing was changed: the file is read-only. Tell the user, or work on a copy with a new name"
            }
            Self::SceneChanged => {
                "Nothing was changed: the open scene changed after this session looked at it, by the user or another session. Inspect it again, check that the change still makes sense, and send it with the new stamp"
            }
            Self::Exists => {
                "Nothing was changed: there is already a file with this name, and this command does not replace files it did not make. Choose a new name"
            }
            Self::NotWritten => {
                "Nothing was saved: Blender could not write the file, so whatever was there before is as it was. The disk may be full, or the folder may not take new files. The open document keeps its changes. Tell the user, or save to another folder with file.save_new"
            }
            Self::NotReadable => {
                "Nothing was opened: Blender could not read the file. It may be damaged, or not a .blend at all. The document that was open is still open. Tell the user"
            }
            Self::DiskAlmostFull => {
                "Nothing was written: the disk has less than 2 GB left, and that space is kept so that open work can still be saved. Tell the user. Saving over the file that is open still works"
            }
        }
    }

    /// The `Conflict` this refusal reports. The outcome is known: nothing was changed.
    pub fn into_error(self) -> Error {
        let mut error = Error::new(ErrorCode::Conflict, self.text());
        error.file_refusal = Some(self);
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_is_a_closed_list_and_the_outcome_is_known() {
        for (word, reason) in [
            ("changed_on_disk", FileRefusal::ChangedOnDisk),
            ("not_opened", FileRefusal::NotOpened),
            ("in_use", FileRefusal::InUse),
            ("read_only", FileRefusal::ReadOnly),
            ("scene_changed", FileRefusal::SceneChanged),
            ("exists", FileRefusal::Exists),
            ("not_written", FileRefusal::NotWritten),
            ("not_readable", FileRefusal::NotReadable),
            ("disk_almost_full", FileRefusal::DiskAlmostFull),
        ] {
            assert_eq!(
                serde_json::from_value::<FileRefusal>(word.into()).unwrap(),
                reason
            );
            let error = reason.into_error();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(error.outcome_known);
            assert!(error.message.starts_with("Nothing was "));
        }
        assert!(serde_json::from_value::<FileRefusal>("anything else".into()).is_err());
    }
}
