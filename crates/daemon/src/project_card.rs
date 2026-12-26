//! Project permissions decided on the approval card: remembering a rule for a project, and the
//! first choice for a new project.
//!
//! The card only shows the question and returns the owner's choice. The broker keeps the rule
//! it offered and is the only writer of the project policy, so an answer cannot swap the rule.
use crate::approval_dialog::DECLINE;
use semwright_core::project_policy::{FirstRun, ProjectIntro, RememberOffer};
use semwright_policy::{Guarantee, INTEGRATED_NOTICE, Rule};

/// Button that saves the shown rule for the project.
pub const REMEMBER: &str = "Remember for this project";
/// Button that keeps the shown rule until this session ends, without saving it.
pub const APPROVE_TASK: &str = "Approve for this task";
/// First-run buttons.
pub const START_WORKING: &str = "Start working";
pub const SET_UP: &str = "Set up permissions";
/// First-run buttons in display order.
pub const FIRST_RUN_BUTTONS: [&str; 3] = [START_WORKING, SET_UP, DECLINE];

/// The first-run choice for a pressed label. Anything else declines.
pub fn first_run_choice(label: &str) -> FirstRun {
    match label {
        START_WORKING => FirstRun::StartWorking,
        SET_UP => FirstRun::SetUp,
        _ => FirstRun::Declined,
    }
}

/// Text chosen by a client, or by whoever named a folder, as the card shows it: never cut,
/// because the part that is missing could be the one that matters. Letters and digits of
/// scripts written left to right stay readable, so the owner recognises their own folder.
/// Everything else outside printable ASCII is escaped, including characters that reorder the
/// text, break the line or show nothing.
pub fn shown(text: &str) -> String {
    let mut out = String::new();
    // Accents written as separate characters, as macOS may store them, after a letter.
    let mut accents_left = 0;
    for character in text.chars() {
        if ('\u{300}'..='\u{331}').contains(&character) && accents_left > 0 {
            accents_left -= 1;
            out.push(character);
            continue;
        }
        let readable = character.is_alphanumeric() && !reorders(character) && !blank(character);
        accents_left = if readable { 2 } else { 0 };
        match character {
            // It would end the quotation the card puts around a name.
            '"' => out.push_str("\\\""),
            ' '..='~' => out.push(character),
            other if readable => out.push(other),
            other => out.extend(other.escape_unicode()),
        }
    }
    out
}

/// Letters and digits of scripts written right to left. They reorder the text around them.
fn reorders(character: char) -> bool {
    matches!(
        u32::from(character),
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x1_0800..=0x1_0FFF | 0x1_E800..=0x1_EFFF
    )
}

/// Characters that count as letters but show nothing.
fn blank(character: char) -> bool {
    matches!(
        character,
        '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{3164}' | '\u{ffa0}'
    )
}

/// A folder as the owner knows it. Windows resolves folders to the `\\?\` form, which only
/// programs use.
pub fn shown_folder(root: &str) -> String {
    if let Some(share) = root.strip_prefix(r"\\?\UNC\") {
        return shown(&format!(r"\\{share}"));
    }
    match root.strip_prefix(r"\\?\") {
        Some(rest) if matches!(rest.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z', b':', ..]) => {
            shown(rest)
        }
        _ => shown(root),
    }
}

/// The card lines that say exactly what "Remember for this project" saves. The rule text is
/// [`Rule::describe`], the same text every later listing shows, built from the fields that
/// decide what the rule covers, through [`shown`].
pub fn remember_note(project_name: &str, rule: &Rule, guarantee: Guarantee) -> String {
    format!(
        "\"{REMEMBER}\" saves this rule for {}:\n{}\nGuarantee: {}. {}\nAnything outside this rule asks again. {INTEGRATED_NOTICE}",
        shown(project_name),
        shown(&rule.describe()),
        guarantee.label(),
        guarantee.explanation(),
    )
}

/// The lines for a question that carries a remember offer: the exact rule, its guarantee and,
/// when its button is among `labels`, what the task choice keeps.
pub fn offer_note(offer: &RememberOffer, labels: &[&str]) -> String {
    let mut note = remember_note(&offer.project_name, &offer.rule, offer.guarantee);
    if labels.contains(&APPROVE_TASK) {
        note.push_str(&format!(
            "\n\n\"{APPROVE_TASK}\" keeps the same rule until this session ends, without saving it."
        ));
    }
    note
}

/// The first-run card text.
///
/// The agent's client chose the folder and the project name, and confirming is what relaxes
/// the rules inside that folder. So the card leads with the folder as the broker resolved it,
/// and shows the name only as the client's label for it.
pub fn first_run_question(intro: &ProjectIntro) -> (String, String) {
    let heading = "Let agents work in this folder?".to_string();
    let apps = if intro.driver_apps.is_empty() {
        "none yet".to_string()
    } else {
        shown(&intro.driver_apps.join(", "))
    };
    let body = format!(
        "{root}\n\nCheck this folder before you choose: the rules below apply to everything inside it. The agent asked for it and named it \"{name}\".\nApplications with a driver: {apps}\n\n\"{START_WORKING}\" lets agents look at and edit those applications and create files inside this folder. Changing existing files, handing an image to the agent, and using the mouse or keyboard ask first. Deleting, leaving the folder, running code, publishing and installing are denied.\n\n\"{SET_UP}\" saves the same starting rules as a proposal and opens the permissions window: nothing applies until you review and confirm it there, and until then every operation asks.\n\nYou can change either choice later. {INTEGRATED_NOTICE}",
        root = shown_folder(&intro.root),
        name = shown(&intro.name),
    );
    (heading, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_policy::{Effect, ProjectRequest};
    use semwright_types::Risk;
    use std::collections::BTreeSet;

    fn intro() -> ProjectIntro {
        ProjectIntro {
            id: "robot-game".into(),
            name: "RobotGame".into(),
            root: "/home/owner/RobotGame".into(),
            driver_apps: vec!["blender".into()],
        }
    }

    fn export_rule(effects: &BTreeSet<Effect>) -> Rule {
        let request = ProjectRequest {
            command: "driver.blender.export.gltf",
            risk: Risk::MutatingReversible,
            app: Some("blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: Some("outputs/robot.glb"),
            effects,
        };
        Rule::from_request(&request, "r1", "approval card", 1).unwrap()
    }

    #[test]
    fn the_card_shows_the_exact_rule_and_its_guarantee() {
        let effects = BTreeSet::from([Effect::CreateFile, Effect::Export]);
        let rule = export_rule(&effects);
        let shown = remember_note("RobotGame", &rule, Guarantee::TypedOperation);
        assert!(shown.contains(&rule.describe()));
        assert!(shown.contains("only inside outputs/"));
        assert_eq!(
            rule.describe(),
            "driver.blender.export.gltf (driver:blender) in blender, only inside outputs/, may create files, export and nothing else"
        );
        assert!(shown.contains("Typed operation"));
        assert!(shown.contains("can still"));
    }

    #[test]
    fn a_later_operation_outside_the_shown_scope_is_not_covered() {
        let effects = BTreeSet::from([Effect::CreateFile, Effect::Export]);
        let rule = export_rule(&effects);
        let other_folder = ProjectRequest {
            command: "driver.blender.export.gltf",
            risk: Risk::MutatingReversible,
            app: Some("blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: Some("assets/robot.glb"),
            effects: &effects,
        };
        assert!(!rule.covers(&other_folder));
        let overwrite = BTreeSet::from([Effect::CreateFile, Effect::Export, Effect::OverwriteFile]);
        let wider = ProjectRequest {
            path: Some("outputs/robot.glb"),
            effects: &overwrite,
            ..other_folder
        };
        assert!(!rule.covers(&wider));
    }

    #[test]
    fn first_run_names_the_folder_and_both_choices() {
        let (heading, body) = first_run_question(&intro());
        assert!(heading.contains("folder"));
        assert!(body.starts_with("/home/owner/RobotGame\n"));
        assert!(body.contains("named it \"RobotGame\""));
        assert!(body.contains(START_WORKING) && body.contains(SET_UP));
        assert!(body.contains("can still"));
        assert_eq!(first_run_choice(START_WORKING), FirstRun::StartWorking);
        assert_eq!(first_run_choice(SET_UP), FirstRun::SetUp);
        assert_eq!(first_run_choice(DECLINE), FirstRun::Declined);
    }

    #[test]
    fn names_cannot_reorder_or_hide_part_of_the_question() {
        let hidden = [
            '\u{202e}', '\u{2066}', '\u{200b}', '\u{200f}', '\u{2028}', '\u{feff}', '\u{3164}',
            '\u{5d0}',
        ];
        for character in hidden {
            let name = format!("Robot{character}Game");
            let mut project = intro();
            project.name = name.clone();
            project.root = format!("/home/owner/{name}");
            project.driver_apps = vec![name.clone()];
            let (_, body) = first_run_question(&project);
            assert!(!body.contains(character), "{character:?}");
            let escaped = format!("Robot{}Game", character.escape_unicode());
            assert!(body.starts_with(&format!("/home/owner/{escaped}\n")));
            assert_eq!(body.matches(&escaped).count(), 3);

            let mut rule = export_rule(&BTreeSet::from([Effect::CreateFile]));
            rule.folder = Some(name.clone());
            let note = remember_note(&name, &rule, Guarantee::TypedOperation);
            assert!(!note.contains(character), "{character:?}");
            assert_eq!(note.matches(&escaped).count(), 2);
        }
        // A quote cannot end the quotation around the name.
        let mut project = intro();
        project.name = "Robot\". Checked by Semwright".into();
        let (_, body) = first_run_question(&project);
        assert!(body.contains("named it \"Robot\\\". Checked by Semwright\"."));
    }

    #[test]
    fn the_owner_recognises_the_folder() {
        for folder in [
            "/home/owner/Canción Ñandú",
            "/home/owner/Cancio\u{301}n",
            "/srv/プロジェクト",
        ] {
            assert_eq!(shown_folder(folder), folder);
        }
        // An accent needs a letter to sit on, and accents do not pile up.
        assert_eq!(shown("/\u{301}"), r"/\u{301}");
        assert_eq!(shown("e\u{301}\u{301}\u{301}"), "e\u{301}\u{301}\\u{301}");
        assert_eq!(shown_folder(r"\\?\C:\work\Robot"), r"C:\work\Robot");
        assert_eq!(shown_folder(r"\\?\UNC\server\art"), r"\\server\art");
        assert_eq!(shown_folder(r"\\?\Volume{1}\a"), r"\\?\Volume{1}\a");
    }
}
