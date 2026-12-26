//! A write a driver refused before changing anything, because the data it targets is used by
//! several objects. Typed so it can cross the driver boundary, where free text is redacted: the
//! names are bounded, untrusted DATA and every other word of the message is fixed here.
use crate::{Error, ErrorCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How many affected objects a refusal names.
pub const SHARED_NAMED_OBJECTS: usize = 8;
const MAX_NAME_CHARS: usize = 256;
const MAX_OBJECTS: u32 = 4096;

/// How the caller can proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharedDataHint {
    /// Copy the data and assign the copy.
    Copy,
    /// No generic way to give one object its own data.
    ObjectData,
    /// Link the material slot to the object instead of its data.
    SlotLink,
}

impl SharedDataHint {
    fn text(self) -> &'static str {
        match self {
            Self::Copy => {
                "To change only one user, give it its own copy with driver.blender.semantic.relation.single_user, or copy it with driver.blender.semantic.datablock.copy and assign the copy. Pass allow_shared: true to change all of them."
            }
            Self::ObjectData => {
                "To change one Object only, give it its own copy with driver.blender.semantic.relation.single_user on the Object and property 'data', or pass allow_shared: true to change all of them."
            }
            Self::SlotLink => {
                "To give one Object its own material, call driver.blender.semantic.relation.single_user on this slot and property 'material', or set the slot's link to 'OBJECT' first. Pass allow_shared: true to change all of them."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedDataRefusal {
    /// Type of the shared data, such as `Material`.
    pub rna_type: String,
    pub name: String,
    /// The first affected objects, at most [`SHARED_NAMED_OBJECTS`].
    pub objects: Vec<String>,
    pub count: u32,
    /// False when the search stopped early, so more objects may be affected.
    pub complete: bool,
    pub hint: SharedDataHint,
}

pub(crate) fn valid_name(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= MAX_NAME_CHARS
}

/// Invisible and bidirectional formatting characters, which could make a name read differently.
fn is_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

pub(crate) fn printable(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_control() || is_format_char(ch) {
                '?'
            } else {
                ch
            }
        })
        .collect()
}

impl SharedDataRefusal {
    pub fn is_valid(&self) -> bool {
        let named = self.objects.len();
        !self.rna_type.is_empty()
            && self.rna_type.len() <= 64
            && self
                .rna_type
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && valid_name(&self.name)
            && self.objects.iter().all(|name| valid_name(name))
            && self.count <= MAX_OBJECTS
            && named == SHARED_NAMED_OBJECTS.min(self.count as usize)
            && (!self.complete || self.count >= 2)
    }

    /// The `Conflict` this refusal reports, with fixed wording around the names. `None` when the
    /// refusal is outside its bounds. The outcome is known: nothing was changed.
    pub fn into_error(self) -> Option<Error> {
        if !self.is_valid() {
            return None;
        }
        let objects: Vec<String> = self.objects.iter().map(|name| printable(name)).collect();
        let mut names = objects.join(", ");
        if self.count as usize > objects.len() {
            names.push_str(", ...");
        }
        let mut error = Error::new(
            ErrorCode::Conflict,
            format!(
                "{} '{}' is shared by {}{} objects ({names}). {}",
                self.rna_type,
                printable(&self.name),
                self.count,
                if self.complete { "" } else { " or more" },
                self.hint.text(),
            ),
        );
        error.candidates = objects;
        error.shared_data = Some(Box::new(self));
        Some(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal() -> SharedDataRefusal {
        SharedDataRefusal {
            rna_type: "Material".into(),
            name: "Wood".into(),
            objects: vec!["Chair.001".into(), "Chair\n002".into()],
            count: 2,
            complete: true,
            hint: SharedDataHint::Copy,
        }
    }

    #[test]
    fn message_is_fixed_text_around_bounded_names() {
        let error = refusal().into_error().unwrap();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.outcome_known);
        assert!(
            error.message.starts_with(
                "Material 'Wood' is shared by 2 objects (Chair.001, Chair?002). To change only one user"
            ),
            "{}",
            error.message
        );
        assert_eq!(error.candidates, ["Chair.001", "Chair?002"]);
        assert_eq!(error.shared_data.as_deref(), Some(&refusal()));
    }

    #[test]
    fn invisible_and_bidirectional_characters_are_replaced() {
        assert_eq!(
            printable("Silla\u{202e}1\u{200b}\u{2066}\u{feff}"),
            "Silla?1???"
        );
        assert_eq!(printable("Stuhl größer 椅子"), "Stuhl größer 椅子");
    }

    #[test]
    fn out_of_bounds_refusals_are_rejected() {
        let changes: [fn(&mut SharedDataRefusal); 7] = [
            |r| r.rna_type = "Mat erial".into(),
            |r| r.name = String::new(),
            |r| r.name = "x".repeat(257),
            |r| r.objects[0] = "x".repeat(257),
            |r| r.count = 3,
            |r| r.count = 4097,
            |r| {
                r.objects.truncate(1);
                r.count = 1;
            },
        ];
        for change in changes {
            let mut value = refusal();
            change(&mut value);
            assert!(value.clone().into_error().is_none(), "{value:?}");
        }
    }
}
