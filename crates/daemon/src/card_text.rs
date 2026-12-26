//! What the approval card says: a plain sentence about the action, what each choice keeps,
//! and the exact request behind "Details".
//!
//! The sentence comes from the command, which the broker owns. Names of programs and controls
//! come from the programs themselves, so they are quoted, shortened and stripped of anything
//! that could restyle or reorder the text. Whenever the sentence does not say everything the
//! request carries, the details start open. The one exception is an application question: it
//! asks about the whole application, and its details add the first step.
use crate::approval_dialog::{
    APPLICATION_LIMITS, APPLICATION_TRUST, APPROVAL_TIMEOUT, APPROVE_SESSION, application_caution,
    application_scope, describe, escaped, only_look_note, session_note,
};
use crate::project_card::{
    REMEMBER, SET_UP, START_WORKING, blank, offer_note, reorders, shown, shown_folder,
};
use semwright_core::{
    Approval, ApprovedAccess, PART_OUTSIDE, PART_UNKNOWN, REPLACE_NOTICE, SAVE_NOT_TRIED,
    SAVE_TOO_HEAVY, UNSEEN_NOTICE, project_policy::ProjectIntro,
};
use semwright_policy::{INTEGRATED_NOTICE, SAVE_OVER_NOTICE};
use semwright_types::Risk;
use serde_json::{Map, Value};
use std::{path::PathBuf, time::Duration};

const MAX_NAME_CHARS: usize = 48;
/// The most of a question about the task's part that stays in the visible text.
const MAX_PART_CHARS: usize = 300;

/// Everything the card shows except its buttons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardText {
    pub heading: String,
    pub lead: String,
    pub warning: Option<&'static str>,
    pub notes: String,
    pub details: String,
    pub details_open: bool,
    pub program: Option<String>,
    pub executable: Option<PathBuf>,
    /// Whether the first button is drawn as the usual answer. Never for risky actions.
    pub usual: bool,
    /// How long the card waits, counted down on the button that declines. The approver sets and enforces it.
    pub expires_in: Option<Duration>,
}

/// The action in words. `complete` means the sentence says everything the request carries.
struct Sentence {
    heading: String,
    lead: String,
    complete: bool,
}

/// A name a program chose, safe to draw inside a sentence. Letters and digits of scripts
/// written left to right are kept, so names in other languages stay readable; everything else
/// outside printable ASCII is dropped, including the characters that reverse text.
fn name(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = 0;
    let mut space = false;
    for character in spelled_out(text).chars() {
        if character.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        // Straight and curly quotes would let a name end its own quotation.
        let kept = match character {
            '"' => false,
            '!'..='~' => true,
            other => other.is_alphanumeric() && !reorders(other) && !blank(other),
        };
        if !kept {
            continue;
        }
        if count >= MAX_NAME_CHARS {
            out.push_str("...");
            break;
        }
        if std::mem::take(&mut space) {
            out.push(' ');
            count += 1;
        }
        out.push(character);
        count += 1;
    }
    (!out.is_empty()).then_some(out)
}

/// Many menus and buttons end in one ellipsis character; three dots say the same.
fn spelled_out(text: &str) -> String {
    text.replace('\u{2026}', "...")
}

/// Whether [`name`] left out or cut anything other than spaces, so the sentence cannot stand
/// for the original.
fn altered(text: &str) -> bool {
    let letters = |text: &str| -> String {
        text.chars()
            .filter(|character| !character.is_whitespace())
            .collect()
    };
    letters(&spelled_out(text)) != letters(&name(text).unwrap_or_default())
}

/// The application a typed driver works in: `driver:blender` is Blender.
fn driver_program(backend: &str) -> Option<String> {
    let id = name(backend.strip_prefix("driver:")?)?;
    let mut letters = id.chars();
    let first = letters.next()?;
    Some(first.to_uppercase().chain(letters).collect())
}

/// What the broker put before the request in the summary. Only the very start counts, so nothing
/// in the request can pass for it.
struct Opening<'a> {
    part: Option<&'a str>,
    notices: Vec<&'static str>,
    request: &'a str,
}

fn opening(summary: &str) -> Opening<'_> {
    let (part, mut request) = match part_question(summary) {
        Some((part, rest)) => (Some(part), rest),
        None => (None, summary),
    };
    let mut notices = Vec::new();
    for notice in [REPLACE_NOTICE, UNSEEN_NOTICE, SAVE_OVER_NOTICE] {
        if let Some(rest) = request.strip_prefix(notice) {
            notices.push(notice);
            request = rest.trim_start();
        }
    }
    Opening {
        part,
        notices,
        request,
    }
}

/// The question about the task's part, or about a save in it that may not open again, and what
/// follows it. It ends at the first full stop after its opening and outside a quoted name.
fn part_question(summary: &str) -> Option<(&str, &str)> {
    let names = [PART_OUTSIDE, PART_UNKNOWN, SAVE_TOO_HEAVY, SAVE_NOT_TRIED]
        .iter()
        .find_map(|start| summary.strip_prefix(start))
        .filter(|names| names.starts_with('"'))?;
    let opening = summary.len() - names.len();
    let (mut quoted, mut escape) = (false, false);
    for (index, character) in names.char_indices() {
        match character {
            _ if escape => escape = false,
            '\\' if quoted => escape = true,
            '"' => quoted = !quoted,
            '.' if !quoted => {
                let (part, rest) = summary.split_at(opening + index + 1);
                return Some((part, rest.trim_start()));
            }
            _ => {}
        }
    }
    None
}

/// The question about the part, safe to draw. Its names keep their own quotes.
fn part_text(part: &str) -> String {
    shown(part).replace("\\\"", "\"")
}

/// The arguments the broker put in the summary: the command name, then a JSON object.
fn arguments(approval: &Approval) -> Option<Map<String, Value>> {
    let command = serde_json::to_string(&approval.command).ok()?;
    let request = opening(&approval.summary).request;
    let text = request.strip_prefix(&command).unwrap_or(request);
    match serde_json::from_str(text.trim()).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The last part of a path from the request, safe to draw inside a sentence.
fn file_name(arguments: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    let path = arguments?.get(key)?.as_str()?;
    name(path.rsplit(['/', '\\']).next()?)
}

fn sentence(approval: &Approval, program: Option<&str>, control: Option<&str>) -> Sentence {
    let arguments = arguments(approval);
    // Whether the request carries nothing beyond `known`; a reference is what the broker
    // resolved the names from.
    let only = |known: &[&str]| {
        arguments.as_ref().is_some_and(|map| {
            map.keys()
                .all(|key| key == "ref" || known.contains(&key.as_str()))
        })
    };
    let flag = |key: &str| {
        arguments
            .as_ref()
            .and_then(|map| map.get(key))
            .and_then(Value::as_bool)
    };
    let place = program.unwrap_or("an app");
    let known_program = program.is_some();
    let known_control = known_program && control.is_some();
    let target = |unnamed: &str| match control {
        Some(control) => format!("\"{control}\""),
        None => unnamed.to_string(),
    };
    let say = |heading: String, lead: &str, complete: bool| Sentence {
        heading,
        lead: lead.to_string(),
        complete,
    };
    let notices = opening(&approval.summary).notices;
    if !notices.is_empty() {
        let file = file_name(arguments.as_ref(), "destination_path")
            .or_else(|| file_name(arguments.as_ref(), "path"))
            .map_or("a file".to_string(), |file| format!("\"{file}\""));
        let action = if notices.contains(&REPLACE_NOTICE) {
            "Replace"
        } else {
            "Save over"
        };
        return say(format!("{action} {file}?"), &notices.join(" "), false);
    }
    match approval.command.as_str() {
        "ui.find" | "ui.snapshot" => match program {
            Some(program) => say(
                format!("Look at {program}?"),
                "The agent wants to read the buttons and text in this program. It won't change anything.",
                true,
            ),
            None => say(
                "Look at open windows?".into(),
                "The agent wants to read the names of buttons and text on the screen. It won't change anything.",
                false,
            ),
        },
        "ui.inspect" | "ui.get_value" | "ui.hit_test" => say(
            format!("Look at {} in {place}?", target("one item")),
            "The agent wants to read what this item is. It won't change anything.",
            known_program && only(&[]),
        ),
        "ui.read_text" => say(
            format!("Read the text of {} in {place}?", target("one item")),
            "The agent will see all the text in it.",
            known_control && only(&["max_chars"]),
        ),
        "ui.invoke" => say(
            format!("Press {} in {place}?", target("a control without a name")),
            "The agent wants to press this for you.",
            known_control && only(&["action"]),
        ),
        "ui.toggle" => say(
            format!("Switch {} in {place}?", target("an option without a name")),
            "The agent wants to turn this option on or off.",
            known_control && only(&[]),
        ),
        "ui.expand" => say(
            format!("Open {} in {place}?", target("a list without a name")),
            "The agent wants to open or close this menu or list.",
            known_control && only(&[]),
        ),
        "ui.select" => say(
            format!("Choose {} in {place}?", target("an item without a name")),
            "The agent wants to select this item.",
            known_control && only(&[]),
        ),
        "ui.set_value" => say(
            format!("Change {} in {place}?", target("a value")),
            "The agent wants to set the value shown below.",
            false,
        ),
        "ui.set_text" => say(
            format!("Write in {} in {place}?", target("a text box")),
            "The agent wants to replace the text there. Semwright does not show the new text here.",
            known_control && only(&["text"]),
        ),
        "input.type" => say(
            match program {
                Some(program) => format!("Type text in {program}?"),
                None => "Type text with your keyboard?".into(),
            },
            "It goes wherever the cursor is. Semwright does not show the text here.",
            false,
        ),
        "input.key" => say(
            match program {
                Some(program) => format!("Press keys in {program}?"),
                None => "Press keys on your keyboard?".into(),
            },
            "The agent wants to press the keys shown below.",
            false,
        ),
        "pointer.move" | "pointer.click" | "pointer.click_at" | "pointer.drag"
        | "pointer.scroll" => say(
            match program {
                Some(program) => format!("Use your mouse in {program}?"),
                None => "Use your mouse?".into(),
            },
            "The agent acts at a position on the screen, so check the details.",
            false,
        ),
        "window.focus" => say(
            format!("Bring {place} to the front?"),
            "What you type next would go to that window.",
            known_program && only(&[]),
        ),
        "window.move" | "window.resize" => say(
            format!("Move or resize {place}?"),
            "Only the window changes, not what is in it.",
            known_program && only(&["x", "y", "width", "height"]),
        ),
        "window.close" | "app.close" => say(
            format!("Close {place}?"),
            "Work that is not saved there could be lost.",
            known_program && only(&[]),
        ),
        "app.launch" => say(
            "Open a program?".into(),
            "The agent wants to start the program shown below.",
            false,
        ),
        "screen.capture_window" if flag("include_image") == Some(false) => say(
            format!("Take a picture of {place}?"),
            "The picture stays in Semwright. The agent does not get it.",
            false,
        ),
        "screen.capture_window" => say(
            format!("Show {place} to the agent?"),
            "The agent will get a picture of everything in this window.",
            known_program && only(&["max_edge", "include_image"]),
        ),
        "screen.capture" => say(
            "Show your whole screen to the agent?".into(),
            "The agent will get a picture of everything you can see now.",
            false,
        ),
        "screen.read_elements" => say(
            format!("Read the text in {place}?"),
            "Semwright looks at the window and gives the agent the words it finds.",
            false,
        ),
        "clipboard.read" => say(
            "Read what you copied?".into(),
            "The agent will see the text in your clipboard.",
            only(&["max_bytes"]),
        ),
        "clipboard.write" => say(
            "Replace what you copied?".into(),
            "The agent wants to put its own text in your clipboard. Semwright does not show it here.",
            only(&["text"]),
        ),
        // The details list every change by object, so they always start open.
        "driver.blender.effect.apply" => {
            let file = file_name(arguments.as_ref(), "file")
                .or_else(|| file_name(arguments.as_ref(), "path"))
                .map_or("a Blender file".to_string(), |file| format!("\"{file}\""));
            let count = arguments
                .as_ref()
                .and_then(|map| map.get("changes"))
                .and_then(Value::as_u64);
            say(
                match count {
                    Some(1) => format!("Make 1 change in {file}?"),
                    Some(count) => format!("Make {count} changes in {file}?"),
                    None => format!("Change {file}?"),
                },
                "The agent wants to make the changes listed below and save the file.",
                false,
            )
        }
        "driver.blender.file.save" | "driver.blender.file.save_current" => say(
            format!(
                "Save {}?",
                file_name(arguments.as_ref(), "path")
                    .map_or("a Blender file".to_string(), |file| format!("\"{file}\""))
            ),
            "The agent wants to save the open scene in this file.",
            false,
        ),
        "governed.blender.adopt" | "governed.adopt" => say(
            format!(
                "Replace {}?",
                file_name(arguments.as_ref(), "replace")
                    .map_or("a file".to_string(), |file| format!("\"{file}\""))
            ),
            "The agent changed a copy of this file and wants to put the copy in its place.",
            false,
        ),
        other => say(
            format!("Allow {}?", escaped(other)),
            &match driver_program(&approval.backend) {
                Some(program) => format!("The agent wants to do this in {program}."),
                None => "The agent wants to run this action.".to_string(),
            },
            false,
        ),
    }
}

fn warning(risk: Risk) -> Option<&'static str> {
    match risk {
        Risk::ReadOnly | Risk::MutatingReversible | Risk::Mutating => None,
        Risk::Destructive => Some("This may not be undone"),
        Risk::SecretAccess => Some("It may show private information"),
        Risk::CodeExecution => Some("This runs a program on your computer"),
        Risk::PrivilegeSensitive => Some("This changes what agents may do"),
    }
}

/// The request as the broker described it, one argument to a line.
fn details(approval: &Approval) -> String {
    let mut lines = format!(
        "Command: {}\nThrough: {}\nRisk: {:?}",
        escaped(&approval.command),
        escaped(&approval.backend),
        approval.risk
    );
    for (label, original) in altered_names(approval) {
        lines.push_str(&format!("\n{label}: {}", escaped(original)));
    }
    if let Some(file) = subject_file(approval) {
        lines.push_str(&format!("\nProgram file: {}", escaped(&file)));
    }
    if let Some(part) = opening(&approval.summary).part {
        let label = if [SAVE_TOO_HEAVY, SAVE_NOT_TRIED]
            .iter()
            .any(|start| part.starts_with(start))
        {
            "Check"
        } else {
            "Part"
        };
        lines.push_str(&format!("\n{label}: {}", part_text(part)));
    }
    match arguments(approval) {
        Some(map) => {
            for (key, value) in map {
                // The changes of an adopted plan are grouped by object: one line for each.
                if matches!(
                    approval.command.as_str(),
                    "governed.blender.adopt" | "governed.adopt"
                ) && key == "typed"
                    && let Value::Object(changes) = &value
                {
                    for (object, change) in changes {
                        lines.push_str(&format!(
                            "\n{}: {}",
                            escaped(object),
                            escaped(&change.to_string())
                        ));
                    }
                    continue;
                }
                lines.push_str(&format!(
                    "\n{}: {}",
                    escaped(&key),
                    escaped(&value.to_string())
                ));
            }
        }
        None => lines.push_str(&format!("\n{}", escaped(&approval.summary))),
    }
    lines
}

/// The names the sentence had to shorten or clean, as the program wrote them.
fn altered_names(approval: &Approval) -> impl Iterator<Item = (&'static str, &str)> {
    let subject = approval.subject.as_ref();
    [
        (
            "Program name",
            subject.and_then(|subject| subject.program.as_deref()),
        ),
        (
            "Control name",
            subject.and_then(|subject| subject.control.as_deref()),
        ),
    ]
    .into_iter()
    .filter_map(|(label, original)| Some((label, original.filter(|text| altered(text))?)))
}

fn subject_file(approval: &Approval) -> Option<String> {
    let path = approval.subject.as_ref()?.executable.as_ref()?;
    Some(path.to_string_lossy().into_owned())
}

fn expiry() -> String {
    format!(
        "No answer in {} minutes declines.",
        APPROVAL_TIMEOUT.as_secs() / 60
    )
}

/// The card for an action or a pairing question, with the labels its buttons will carry.
pub fn approval_text(approval: &Approval, labels: &[&str]) -> CardText {
    if let Some(pairing) = &approval.pairing {
        let (heading, lead) = describe(approval);
        return CardText {
            heading,
            lead,
            program: name(&pairing.client),
            usual: true,
            ..CardText::default()
        };
    }
    let subject = approval.subject.clone().unwrap_or_default();
    let program = subject
        .program
        .as_deref()
        .and_then(name)
        .or_else(|| driver_program(&approval.backend));
    let control = subject.control.as_deref().and_then(name);
    let mut sentence = sentence(approval, program.as_deref(), control.as_deref());
    if let Some(part) = opening(&approval.summary).part {
        let mut part = part_text(part);
        if let Some((cut, _)) = part.char_indices().nth(MAX_PART_CHARS) {
            part.truncate(cut);
            part.push_str("... The details have all of it.");
        }
        sentence.lead = format!("{part}\n\n{}", sentence.lead);
        sentence.complete = false;
    }
    if let Some(offer) = &approval.application {
        let place = program.as_deref().unwrap_or("this app");
        return CardText {
            heading: format!("Let the agent work in {place}?"),
            lead: application_scope(offer).into(),
            warning: warning(approval.risk),
            notes: String::new(),
            details: format!(
                "First step: {}.\n\n{} {APPLICATION_TRUST}\n\n{}\n\n{APPLICATION_LIMITS} {}\n\n{}",
                sentence.heading.trim_end_matches('?'),
                application_caution(offer),
                only_look_note(offer),
                expiry(),
                details(approval),
            ),
            details_open: false,
            program,
            executable: subject.executable,
            // When looking is all it needs now, neither level is set apart.
            usual: offer.needs == ApprovedAccess::Work && !approval.risk.sensitive(),
            expires_in: None,
        };
    }
    let mut notes = String::new();
    if let Some(reason) = approval.escalation {
        notes.push_str(&format!("Asked because: {reason}\n\n"));
    }
    let mut details = details(approval);
    if let Some(offer) = &approval.grant_offer
        && labels.contains(&APPROVE_SESSION)
    {
        details.push_str("\n\n");
        details.push_str(&session_note(offer));
    }
    if let Some(offer) = &approval.remember {
        // The rule a yes would keep stays in sight; what surrounds it is in the details.
        notes.push_str(&format!(
            "\"{REMEMBER}\" saves: {}",
            shown(&offer.rule.describe())
        ));
        details.push_str("\n\n");
        details.push_str(&offer_note(offer, labels));
    }
    details.push_str("\n\n");
    details.push_str(&expiry());
    notes.truncate(notes.trim_end().len());
    CardText {
        heading: sentence.heading,
        lead: sentence.lead,
        warning: warning(approval.risk),
        notes,
        details,
        details_open: !sentence.complete || altered_names(approval).next().is_some(),
        program,
        executable: subject.executable,
        usual: !approval.risk.sensitive(),
        expires_in: None,
    }
}

/// The first card for a project.
///
/// The agent's client chose the folder and the project name, and confirming is what relaxes
/// the rules inside that folder. So the card leads with the folder as the broker resolved it,
/// and shows the name only as the client's label for it.
pub fn first_run_text(intro: &ProjectIntro) -> CardText {
    let apps = shown(&intro.driver_apps.join(", "));
    let allowed = if apps.is_empty() {
        "create files here".to_string()
    } else {
        format!("work in {apps}, and create files here")
    };
    CardText {
        heading: "Let agents work in this folder?".into(),
        lead: format!(
            "{}\n\nThey can {allowed}. Other changes ask you first, and deleting, running code and leaving the folder stay blocked.",
            shown_folder(&intro.root)
        ),
        details: format!(
            "The agent asked for this folder and named it \"{}\". The rules apply to everything inside it.\n\n\"{START_WORKING}\"\n\u{2022} Allowed: look at and edit applications with a driver ({}), and create files here.\n\u{2022} Asks first: change existing files, give the agent an image, use the mouse or keyboard, or use any other program.\n\u{2022} Blocked: delete, leave the folder, run code, publish, install.\n\n\"{SET_UP}\" opens the permissions window. Nothing applies until you confirm it there.\n\n{INTEGRATED_NOTICE} You can change this later. {}",
            shown(&intro.name),
            if apps.is_empty() { "none yet" } else { &apps },
            expiry(),
        ),
        usual: true,
        ..CardText::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_dialog::{APPROVE_ONCE, DECLINE};
    use semwright_core::ApprovalSubject;
    use semwright_policy::confirmation_summary;
    use serde_json::json;

    fn text(command: &str, risk: Risk, args: Value, subject: Option<ApprovalSubject>) -> CardText {
        approval_text(
            &Approval {
                subject,
                session: "s".into(),
                request_id: "r".into(),
                command: command.into(),
                summary: confirmation_summary(command, &args),
                backend: "windows-uia".into(),
                risk,
                grant_offer: None,
                escalation: None,
                pairing: None,
                remember: None,
                application: None,
                shown: Default::default(),
            },
            &[APPROVE_ONCE, DECLINE],
        )
    }

    fn notepad(control: Option<&str>) -> Option<ApprovalSubject> {
        Some(ApprovalSubject {
            program: Some("Notepad".into()),
            executable: None,
            control: control.map(Into::into),
        })
    }

    #[test]
    fn a_known_action_is_one_sentence_with_its_details_closed() {
        let shown = text(
            "ui.invoke",
            Risk::Mutating,
            json!({"ref": "ui:1", "action": "invoke"}),
            notepad(Some("Save")),
        );
        assert_eq!(shown.heading, "Press \"Save\" in Notepad?");
        assert!(!shown.details_open && shown.usual && shown.warning.is_none());
        assert!(shown.details.contains("Command: ui.invoke"));
        assert!(shown.details.contains("action: \"invoke\""));
    }

    #[test]
    fn details_start_open_when_the_sentence_leaves_something_out() {
        // No resolved program, no control name, an argument the sentence does not mention, and
        // a command without a sentence.
        for (command, args, subject) in [
            ("ui.invoke", json!({"ref": "ui:1"}), None),
            ("ui.invoke", json!({"ref": "ui:1"}), notepad(None)),
            (
                "ui.invoke",
                json!({"ref": "ui:1", "extra": 1}),
                notepad(Some("Save")),
            ),
            ("driver.x.render", json!({}), notepad(None)),
        ] {
            assert!(text(command, Risk::Mutating, args, subject).details_open);
        }
        // Arguments never become the program or control named in the sentence.
        let claimed = text(
            "ui.invoke",
            Risk::Mutating,
            json!({"ref": "ui:1", "program": "Calculator", "control": "Cancel"}),
            None,
        );
        assert!(!claimed.heading.contains("Calculator") && !claimed.heading.contains("Cancel"));
    }

    #[test]
    fn risky_actions_carry_a_warning_and_no_usual_answer() {
        for risk in [
            Risk::Destructive,
            Risk::SecretAccess,
            Risk::CodeExecution,
            Risk::PrivilegeSensitive,
        ] {
            let shown = text("window.close", risk, json!({"ref": "w"}), notepad(None));
            assert!(shown.warning.is_some() && !shown.usual);
        }
    }

    #[test]
    fn replacing_a_file_says_so_before_the_details() {
        let question = |command: &str, notice: &str, args: Value| {
            approval_text(
                &Approval {
                    subject: None,
                    session: "s".into(),
                    request_id: "r".into(),
                    command: command.into(),
                    summary: format!("{notice} {}", confirmation_summary(command, &args)),
                    backend: "semwright".into(),
                    risk: Risk::Destructive,
                    grant_offer: None,
                    escalation: None,
                    pairing: None,
                    remember: None,
                    application: None,
                    shown: Default::default(),
                },
                &[APPROVE_ONCE, DECLINE],
            )
        };
        let write = question(
            "filesystem.write",
            REPLACE_NOTICE,
            json!({"root": "work", "path": "notes/theirs.txt", "content": "x"}),
        );
        assert_eq!(write.heading, "Replace \"theirs.txt\"?");
        assert_eq!(write.lead, REPLACE_NOTICE);
        assert_eq!(write.warning, Some("This may not be undone"));
        assert!(write.details_open);
        assert!(write.details.contains("\npath: \"notes/theirs.txt\""));

        // The policy itself puts the other notice before a Blender save.
        for command in ["driver.blender.file.save", "blender.file.save"] {
            let save = text(
                command,
                Risk::Mutating,
                json!({"path": "art/scene.blend", "replace": true}),
                None,
            );
            assert_eq!(save.heading, "Save over \"scene.blend\"?");
            assert_eq!(save.lead, SAVE_OVER_NOTICE);
            assert!(save.details_open);
            assert!(save.details.contains("\npath: \"art/scene.blend\""));
            assert!(save.details.contains("\nreplace: true"));
        }
        // A request cannot write a notice of its own.
        let claimed = text(
            "filesystem.write",
            Risk::Mutating,
            json!({"path": REPLACE_NOTICE}),
            None,
        );
        assert_eq!(claimed.heading, "Allow filesystem.write?");

        let copy = question(
            "artifact.handoff",
            &format!("{REPLACE_NOTICE} {UNSEEN_NOTICE}"),
            json!({"source_root": "work", "source_path": "mine.txt",
                "destination_root": "drop", "destination_path": "theirs.txt"}),
        );
        assert_eq!(copy.heading, "Replace \"theirs.txt\"?");
        assert!(copy.lead.ends_with(UNSEEN_NOTICE));
        assert!(copy.details.contains("\nsource_path: \"mine.txt\""));
    }

    #[test]
    fn a_change_outside_the_part_says_so_before_the_details() {
        let question = |command: &str, before: &str, request: String| {
            approval_text(
                &Approval {
                    subject: None,
                    session: "s".into(),
                    request_id: "r".into(),
                    command: command.into(),
                    summary: format!("{before} {request}"),
                    backend: "driver:blender".into(),
                    risk: Risk::Mutating,
                    grant_offer: None,
                    escalation: None,
                    pairing: None,
                    remember: None,
                    application: None,
                    shown: Default::default(),
                },
                &[APPROVE_ONCE, DECLINE],
            )
        };
        let outside = format!(
            r#"{PART_OUTSIDE}"Attic", the part this task was given: Object "a. \"b\"" in "Study"; and 7 more."#
        );
        let unknown = format!(r#"{PART_UNKNOWN}"Attic", the part this task was given."#);
        for part in [outside.as_str(), unknown.as_str()] {
            let moved = question(
                "driver.blender.object.move",
                part,
                confirmation_summary("driver.blender.object.move", &json!({"name": "Lamp"})),
            );
            assert_eq!(moved.heading, "Allow driver.blender.object.move?");
            assert!(
                moved.lead.starts_with(&format!("{part}\n\n")),
                "{}",
                moved.lead
            );
            assert!(moved.details_open && moved.details.contains(&format!("\nPart: {part}")));
            assert!(moved.details.contains("\nname: \"Lamp\""));

            // A notice about a file still counts after it, from the broker or from the policy.
            let args = json!({"path": "art/scene.blend", "replace": true});
            let save = question(
                "driver.blender.file.save",
                part,
                confirmation_summary("driver.blender.file.save", &args),
            );
            assert_eq!(save.heading, "Save over \"scene.blend\"?");
            assert_eq!(save.lead, format!("{part}\n\n{SAVE_OVER_NOTICE}"));
            let write = question(
                "filesystem.write",
                &format!("{part} {REPLACE_NOTICE} {UNSEEN_NOTICE}"),
                confirmation_summary("filesystem.write", &json!({"path": "a/theirs.txt"})),
            );
            assert_eq!(write.heading, "Replace \"theirs.txt\"?");
            assert_eq!(
                write.lead,
                format!("{part}\n\n{REPLACE_NOTICE} {UNSEEN_NOTICE}")
            );
            assert!(write.details.contains("\npath: \"a/theirs.txt\""));

            // The summary of an adoption has no command name.
            let adopt = question(
                "governed.blender.adopt",
                part,
                json!({"replace": "art/scene.blend"}).to_string(),
            );
            assert_eq!(adopt.heading, "Replace \"scene.blend\"?");
        }

        // A save that may not open again says so whole, also when it is two sentences.
        for check in [
            format!(r#"{SAVE_TOO_HEAVY}"art/hall. v2.blend" may not open any more."#),
            format!(r#"{SAVE_NOT_TRIED}"art/hall. v2.blend" would still open after this save."#),
        ] {
            let args = json!({"path": "art/hall. v2.blend"});
            let request = confirmation_summary("driver.blender.file.save_current", &args);
            let save = question("driver.blender.file.save_current", &check, request.clone());
            assert_eq!(save.heading, "Save \"hall. v2.blend\"?");
            assert_eq!(
                save.lead,
                format!("{check}\n\nThe agent wants to save the open scene in this file.")
            );
            assert!(save.details_open && save.details.contains(&format!("\nCheck: {check}")));
            assert!(save.details.contains("\npath: \"art/hall. v2.blend\""));
            // The notice about the changes of others still follows it.
            let over = format!("{check} {SAVE_OVER_NOTICE}");
            let save = question("driver.blender.file.save_current", &over, request);
            assert_eq!(save.heading, "Save over \"hall. v2.blend\"?");
            assert_eq!(save.lead, format!("{check}\n\n{SAVE_OVER_NOTICE}"));
        }

        // A long list is cut in sight and whole in the details; hidden characters are escaped.
        let long = format!(
            "This changes something outside \"Attic\", the part this task was given: Object \"{}\u{202e}\".",
            "x".repeat(400)
        );
        let cut = question("driver.blender.object.move", &long, "{}".into());
        assert!(!cut.lead.contains(&"x".repeat(400)) && cut.lead.contains("The details have all"));
        assert!(
            cut.details
                .contains(&format!("{}\\u{{202e}}\".", "x".repeat(400)))
        );
    }

    #[test]
    fn blender_plans_name_the_file_and_list_each_object() {
        let card = text(
            "driver.blender.effect.apply",
            Risk::Mutating,
            json!({
                "file": "C:\\Users\\user\\scene.blend",
                "changes": 2,
                "objects/Cube": {"set": {"location": [1.0, 0.0, 0.0]}},
                "meshes/Old": {"remove": true}
            }),
            None,
        );
        assert_eq!(card.heading, "Make 2 changes in \"scene.blend\"?");
        assert!(card.details_open);
        assert!(
            card.details
                .contains("\nobjects/Cube: {\"set\":{\"location\":[1.0,0.0,0.0]}}")
        );
        assert!(card.details.contains("\nmeshes/Old: {\"remove\":true}"));

        // A plan the broker could not group arrives as its raw arguments.
        let raw = text(
            "driver.blender.effect.apply",
            Risk::Mutating,
            json!({"path": "art/scene.blend", "typed": [{"op": "other"}]}),
            None,
        );
        assert_eq!(raw.heading, "Change \"scene.blend\"?");
        assert!(raw.details_open && raw.details.contains("other"));

        for command in ["governed.blender.adopt", "governed.adopt"] {
            let adopt = text(
                command,
                Risk::Destructive,
                json!({
                    "replace": "art/scene.blend",
                    "typed_changes": 1,
                    "typed_listed": true,
                    "typed": {"objects/Cube": {"set": {"hide_render": true}}},
                    "opaque_changes": 1
                }),
                None,
            );
            assert_eq!(adopt.heading, "Replace \"scene.blend\"?");
            assert_eq!(adopt.warning, Some("This may not be undone"));
            assert!(adopt.details_open);
            assert!(
                adopt
                    .details
                    .contains("\nobjects/Cube: {\"set\":{\"hide_render\":true}}")
            );
            assert!(adopt.details.contains("\nopaque_changes: 1"));
        }
    }

    #[test]
    fn a_name_that_was_cut_or_cleaned_opens_the_details_with_the_original() {
        let press = |program: &str, control: &str| {
            text(
                "ui.invoke",
                Risk::Mutating,
                json!({"ref": "ui:1"}),
                Some(ApprovalSubject {
                    program: Some(program.into()),
                    executable: None,
                    control: Some(control.into()),
                }),
            )
        };
        let long = "Save a copy of this document to the archive and delete the original";
        let cut = press("Notepad", long);
        assert!(!cut.heading.contains("delete") && cut.details_open);
        assert!(cut.details.contains(&format!("\nControl name: {long}")));

        let mixed = press("Notepad", "Save \u{5de}\u{5d7}\u{5e7}");
        assert_eq!(mixed.heading, "Press \"Save\" in Notepad?");
        assert!(mixed.details_open);
        assert!(
            mixed
                .details
                .contains("\nControl name: Save \\u{5de}\\u{5d7}\\u{5e7}")
        );

        let program = press("Note\u{202e}pad", "Save");
        assert!(program.details_open);
        assert!(program.details.contains("\nProgram name: Note\\u{202e}pad"));

        // Spaces and an ellipsis change nothing the person needs to know.
        let plain = press("Notepad", " Save  As\u{2026}");
        assert_eq!(plain.heading, "Press \"Save As...\" in Notepad?");
        assert!(!plain.details_open && !plain.details.contains("Control name"));
    }

    #[test]
    fn hidden_text_is_said_to_be_hidden() {
        let shown = text(
            "ui.set_text",
            Risk::Mutating,
            json!({"ref": "ui:1", "text": "private words"}),
            notepad(Some("Editor")),
        );
        assert!(shown.lead.contains("does not show the new text"));
        assert!(!format!("{shown:?}").contains("private words"));
    }

    #[test]
    fn names_from_programs_cannot_restyle_the_sentence() {
        assert_eq!(
            name("Configuración avanzada").unwrap(),
            "Configuración avanzada"
        );
        assert_eq!(name("設定").unwrap(), "設定");
        assert_eq!(
            name("Save\" in Paint?\n\nSafe").unwrap(),
            "Save in Paint? Safe"
        );
        assert_eq!(name("a\u{202e}b\u{200b}c\u{5d0}").unwrap(), "abc");
        assert_eq!(name(" \u{202e}\n"), None);
        assert_eq!(name(&"x".repeat(500)).unwrap().len(), MAX_NAME_CHARS + 3);
    }

    #[test]
    fn first_run_leads_with_the_resolved_folder() {
        let shown = first_run_text(&ProjectIntro {
            id: "robot-game".into(),
            name: "RobotGame".into(),
            root: "/home/owner/RobotGame".into(),
            driver_apps: vec!["blender".into()],
        });
        assert!(shown.lead.starts_with("/home/owner/RobotGame\n"));
        assert!(shown.lead.contains("work in blender") && shown.lead.contains("stay blocked"));
        assert!(!shown.lead.contains("RobotGame\""));
        assert!(shown.details.contains("named it \"RobotGame\""));
        assert!(shown.details.contains(START_WORKING) && shown.details.contains(SET_UP));
        assert!(shown.details.contains("can still"));
    }

    #[test]
    fn an_application_question_says_what_a_yes_covers() {
        let approval = |needs, typing_asks| Approval {
            subject: notepad(Some("Save")),
            application: Some(semwright_core::ApplicationOffer { needs, typing_asks }),
            session: "s".into(),
            request_id: "r".into(),
            command: "ui.invoke".into(),
            summary: confirmation_summary("ui.invoke", &json!({"ref": "ui:1"})),
            backend: "windows-uia".into(),
            risk: Risk::Mutating,
            grant_offer: None,
            escalation: None,
            pairing: None,
            remember: None,
            shown: Default::default(),
        };
        let ask = |needs, typing_asks| approval_text(&approval(needs, typing_asks), &[]);
        let shown = ask(ApprovedAccess::Work, false);
        assert_eq!(shown.heading, "Let the agent work in Notepad?");
        assert!(shown.lead.contains("type in it") && shown.notes.is_empty());
        assert!(
            shown
                .details
                .starts_with("First step: Press \"Save\" in Notepad.")
        );
        for told in ["this one too", "trust the agent", "8 hours", "5 minutes"] {
            assert!(shown.details.contains(told), "{told}");
        }
        assert!(shown.usual && !shown.details_open);
        // The first step's own name is there in full when the sentence had to cut it.
        let long = "Save a copy of this document to the archive and delete the original";
        let mut question = approval(ApprovedAccess::Work, false);
        question.subject = notepad(Some(long));
        let cut = approval_text(&question, &[]);
        assert!(!cut.details_open && cut.details.contains(long));
        let shown = ask(ApprovedAccess::Look, true);
        assert!(!shown.lead.contains("type in it") && !shown.lead.contains("press"));
        assert!(shown.details.contains("Pressing a button or typing here"));
        assert!(!shown.details.contains("this one too") && !shown.usual);
    }
}
