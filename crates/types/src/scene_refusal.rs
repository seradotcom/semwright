//! An edit a driver refused before changing anything, because the application would not keep it or
//! because it would break the project. Typed so it can cross the driver boundary, where free text
//! is redacted: the names are bounded, untrusted DATA and every other word of the message is fixed
//! here.
use crate::shared_data::{printable, valid_name};
use crate::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How many names a refusal carries.
pub const SCENE_REFUSAL_NAMES: usize = 8;
const MAX_COUNT: u32 = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SceneRefusalReason {
    /// The node belongs to an instanced scene; `names` holds the instance.
    InstancedScene,
    /// The structure of an instanced scene only changes in that scene.
    InstancedStructure,
    /// The node comes from the base scene in `file`.
    InheritedNode,
    /// The node was created by code or by the engine.
    GeneratedNode,
    /// The node uses data stored in `file`, which cannot be written.
    StoredElsewhere,
    /// `names` lists what would stop finding the node.
    BrokenReferences,
    /// Saving the scene would erase its settings for the nodes in `names`, which the scenes or
    /// models it uses, or `file` when it is only one, no longer have.
    LostSettings,
    /// Saving the scene would also write the scripts or shaders in `names`, which have unsaved
    /// changes in Godot's own editors.
    UnsavedCode,
    /// The scene did not open; `names` lists the missing files.
    MissingFiles,
    /// The scene needs the .NET edition of Godot.
    NeedsDotnet,
    /// The scene was saved by Godot 3 and was not converted.
    NeedsConversion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SceneRefusal {
    pub reason: SceneRefusalReason,
    /// The node, or the scene when it did not open.
    pub subject: String,
    /// The file where the change belongs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The first affected names, at most [`SCENE_REFUSAL_NAMES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// How many names there are in all.
    #[serde(default)]
    pub count: u32,
}

impl SceneRefusal {
    pub fn is_valid(&self) -> bool {
        use SceneRefusalReason::*;
        valid_name(&self.subject)
            && self.file.as_deref().is_none_or(valid_name)
            && self.names.iter().all(|name| valid_name(name))
            && self.count <= MAX_COUNT
            && self.names.len() == SCENE_REFUSAL_NAMES.min(self.count as usize)
            && match self.reason {
                InstancedScene => self.file.is_some() && self.count == 1,
                InstancedStructure | InheritedNode | StoredElsewhere => self.file.is_some(),
                BrokenReferences | LostSettings | UnsavedCode | MissingFiles => self.count > 0,
                GeneratedNode | NeedsDotnet | NeedsConversion => true,
            }
    }

    /// The error this refusal reports, with fixed wording around the names. `None` when the refusal
    /// is outside its bounds. The outcome is known: nothing was changed.
    pub fn into_error(self) -> Option<Error> {
        use SceneRefusalReason::*;
        if !self.is_valid() {
            return None;
        }
        let subject = printable(&self.subject);
        let file = printable(self.file.as_deref().unwrap_or_default());
        let candidates: Vec<String> = self.names.iter().map(|name| printable(name)).collect();
        let mut names = candidates.join(", ");
        if self.count as usize > candidates.len() {
            names.push_str(&format!(
                " and {} more",
                self.count as usize - candidates.len()
            ));
        }
        let (code, message) = match self.reason {
            InstancedScene => (
                ErrorCode::PermissionDenied,
                format!(
                    "'{subject}' belongs to the instanced scene '{file}', so the change would be lost when this scene is saved. Open that scene to change it everywhere, or have a person turn on Editable Children for '{names}'."
                ),
            ),
            InstancedStructure => (
                ErrorCode::PermissionDenied,
                format!(
                    "'{subject}' belongs to the instanced scene '{file}'. Its nodes are only removed, renamed or moved in that scene."
                ),
            ),
            InheritedNode => (
                ErrorCode::PermissionDenied,
                format!(
                    "'{subject}' is inherited from '{file}'. Its nodes are only removed, renamed or moved in that scene."
                ),
            ),
            GeneratedNode => (
                ErrorCode::PermissionDenied,
                format!(
                    "'{subject}' was created by code or by the engine, so it is not saved with this scene."
                ),
            ),
            StoredElsewhere => (
                ErrorCode::PermissionDenied,
                format!(
                    "'{subject}' uses data stored in '{file}', which cannot be written. Make that data unique to this scene first."
                ),
            ),
            BrokenReferences => (
                ErrorCode::Conflict,
                format!(
                    "The change would leave references to '{subject}' that no longer lead to it: {names}. Update them first."
                ),
            ),
            LostSettings => (
                ErrorCode::Conflict,
                format!(
                    "'{subject}' was not saved. It has settings for nodes that {} no longer has, and saving would erase them: {names}. Bring those nodes back. If the person agrees to lose the settings, use driver.godot.scene.save.drop_lost with count {}. That number counts nodes and properties that are gone; a node can have several settings.",
                    if self.file.is_some() {
                        format!("'{file}'")
                    } else {
                        "a scene or model it uses".into()
                    },
                    self.count,
                ),
            ),
            UnsavedCode => (
                ErrorCode::Conflict,
                format!(
                    "'{subject}' was not saved. Godot would also write code that has unsaved changes in its own editor: {names}. Have a person save or discard them first, or save the scene with save_external_resources true, which writes them too."
                ),
            ),
            MissingFiles => (
                ErrorCode::NotFound,
                format!("Godot did not open '{subject}'. Missing files: {names}."),
            ),
            NeedsDotnet => (
                ErrorCode::Unsupported,
                format!(
                    "Godot did not open '{subject}'. It uses C# scripts, so it needs the .NET edition of Godot."
                ),
            ),
            NeedsConversion => (
                ErrorCode::Unsupported,
                format!(
                    "Godot did not open '{subject}'. It was made with Godot 3, so convert the project to Godot 4 first."
                ),
            ),
        };
        let mut error = Error::new(code, message);
        error.candidates = candidates;
        error.scene_refusal = Some(Box::new(self));
        Some(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal() -> SceneRefusal {
        SceneRefusal {
            reason: SceneRefusalReason::InstancedScene,
            subject: "Car/Wheel\nRim".into(),
            file: Some("res://wheel.tscn".into()),
            names: vec!["Car/Wheel".into()],
            count: 1,
        }
    }

    #[test]
    fn message_is_fixed_text_around_bounded_names() {
        let error = refusal().into_error().unwrap();
        assert_eq!(error.code, ErrorCode::PermissionDenied);
        assert!(error.outcome_known);
        assert!(
            error.message.starts_with(
                "'Car/Wheel?Rim' belongs to the instanced scene 'res://wheel.tscn', so"
            ),
            "{}",
            error.message
        );
        assert_eq!(error.candidates, ["Car/Wheel"]);
        assert_eq!(error.scene_refusal.as_deref(), Some(&refusal()));
    }

    #[test]
    fn long_lists_say_how_many_more() {
        let error = SceneRefusal {
            reason: SceneRefusalReason::BrokenReferences,
            subject: "Door".into(),
            file: None,
            names: (0..8).map(|index| format!("track {index}")).collect(),
            count: 11,
        }
        .into_error()
        .unwrap();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("track 7 and 3 more."));
    }

    #[test]
    fn lost_settings_name_the_file_that_changed_when_it_is_one() {
        let mut lost = SceneRefusal {
            reason: SceneRefusalReason::LostSettings,
            subject: "res://lights.tscn".into(),
            file: Some("res://lights.glb".into()),
            names: vec!["Spot/Spot_Orientation".into()],
            count: 1,
        };
        let error = lost.clone().into_error().unwrap();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.outcome_known);
        assert!(
            error
                .message
                .starts_with("'res://lights.tscn' was not saved.")
        );
        assert!(error.message.contains("'res://lights.glb' no longer has"));
        assert_eq!(error.candidates, ["Spot/Spot_Orientation"]);
        lost.file = None;
        let error = lost.clone().into_error().unwrap();
        assert!(
            error
                .message
                .contains("a scene or model it uses no longer has")
        );
        lost.names.clear();
        lost.count = 0;
        assert!(lost.into_error().is_none());
    }

    #[test]
    fn unsaved_code_names_the_files() {
        let error = SceneRefusal {
            reason: SceneRefusalReason::UnsavedCode,
            subject: "res://room.tscn".into(),
            file: None,
            names: vec!["res://door.gd".into()],
            count: 1,
        }
        .into_error()
        .unwrap();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.outcome_known);
        assert!(
            error
                .message
                .starts_with("'res://room.tscn' was not saved.")
        );
        assert!(error.message.contains("its own editor: res://door.gd."));
    }

    #[test]
    fn out_of_bounds_refusals_are_rejected() {
        let changes: [fn(&mut SceneRefusal); 6] = [
            |r| r.subject = String::new(),
            |r| r.subject = "x".repeat(257),
            |r| r.file = None,
            |r| r.names[0] = "x".repeat(257),
            |r| r.count = 2,
            |r| {
                r.names.clear();
                r.count = 0;
            },
        ];
        for change in changes {
            let mut value = refusal();
            change(&mut value);
            assert!(value.clone().into_error().is_none(), "{value:?}");
        }
    }
}
