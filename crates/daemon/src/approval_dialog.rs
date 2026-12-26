//! Human approval in a broker-owned desktop window. The question and the answer stay between
//! this process and the person at the desktop: nothing is offered over IPC or MCP, so no client
//! or agent can answer on the person's behalf.
use crate::project_card::{APPROVE_TASK, REMEMBER, offer_note};
use async_trait::async_trait;
use semwright_core::{
    ApplicationOffer, Approval, ApprovalAnswer, ApprovedAccess, Approver, GrantOffer, GrantScope,
};
use semwright_types::{Error, ErrorCode, PairingPrompt, Result};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long a question stays open before it counts as declined.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(semwright_types::APPROVAL_WAIT_SECONDS);
pub const TITLE: &str = "Semwright approval";
pub const APPROVE_ONCE: &str = "Approve once";
pub const APPROVE_SESSION: &str = "Approve for this session";
pub const CONNECT: &str = "Connect";
/// Button that ends a pause.
pub const RESUME: &str = "Resume";
pub const DECLINE: &str = "Decline";
/// Heading of the question that ends a pause.
pub const RESUME_HEADING: &str = "Resume the agent?";
/// Answers to a question about a whole application.
pub const WORK_IN_APP: &str = "For this task";
pub const ONLY_LOOK: &str = "Only look";
const MAX_FIELD_CHARS: usize = 4096;

/// The person's choice, before policy decides what it may grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Once,
    Session,
    Task,
    Remember,
    WorkInApp,
    OnlyLook,
    Decline,
}

/// Buttons in display order. Each extra choice appears only when the broker offered it: "Approve
/// for this task" and "Remember for this project" with a project rule, "Approve for this session"
/// with a session grant when no task choice replaces it. A pairing question offers only
/// "Connect" and "Decline", and a question about a whole application only how far it may go.
pub fn buttons(approval: &Approval) -> Vec<&'static str> {
    if approval.pairing.is_some() {
        return vec![CONNECT, DECLINE];
    }
    if approval.application.is_some() {
        return vec![WORK_IN_APP, ONLY_LOOK, DECLINE];
    }
    let mut labels = vec![APPROVE_ONCE];
    match &approval.remember {
        Some(offer) if offer.task_available => labels.push(APPROVE_TASK),
        _ if approval.grant_offer.is_some() => labels.push(APPROVE_SESSION),
        _ => {}
    }
    if approval.remember.is_some() {
        labels.push(REMEMBER);
    }
    labels.push(DECLINE);
    labels
}

pub fn choice_for_label(label: &str) -> Choice {
    match label {
        APPROVE_ONCE | CONNECT | RESUME => Choice::Once,
        APPROVE_SESSION => Choice::Session,
        APPROVE_TASK => Choice::Task,
        REMEMBER => Choice::Remember,
        WORK_IN_APP => Choice::WorkInApp,
        ONLY_LOOK => Choice::OnlyLook,
        _ => Choice::Decline,
    }
}

/// A choice is honored only when the broker offered it; anything else declines. A session grant
/// is issued at command scope, the narrowest. Provider-wide grants remain available on the
/// approval console. The broker saves or keeps only the rule it offered.
pub fn answer(choice: Choice, approval: &Approval) -> ApprovalAnswer {
    let task = approval
        .remember
        .as_ref()
        .is_some_and(|offer| offer.task_available);
    if approval.application.is_some() {
        // Only the answers this question showed: never a wider or narrower one by mistake.
        return match choice {
            Choice::WorkInApp => ApprovalAnswer::Application(ApprovedAccess::Work),
            Choice::OnlyLook => ApprovalAnswer::Application(ApprovedAccess::Look),
            _ => ApprovalAnswer::Declined,
        };
    }
    match choice {
        Choice::Once => ApprovalAnswer::Once,
        Choice::Session if approval.grant_offer.is_some() => {
            ApprovalAnswer::Session(GrantScope::Command)
        }
        Choice::Task if task => ApprovalAnswer::Task,
        Choice::Remember if approval.remember.is_some() => ApprovalAnswer::Remember,
        Choice::Session
        | Choice::Task
        | Choice::Remember
        | Choice::WorkInApp
        | Choice::OnlyLook
        | Choice::Decline => ApprovalAnswer::Declined,
    }
}

/// The notes below the description: what each offered choice covers.
pub fn offer_notes(approval: &Approval, labels: &[&str]) -> String {
    let mut notes = String::new();
    if let Some(offer) = &approval.application {
        return format!(
            "\n\n\"{WORK_IN_APP}\": {} {APPLICATION_TRUST} {}\n\n{} {APPLICATION_LIMITS}",
            application_scope(offer),
            application_caution(offer),
            only_look_note(offer),
        );
    }
    if let Some(offer) = &approval.grant_offer
        && labels.contains(&APPROVE_SESSION)
    {
        notes.push_str("\n\n");
        notes.push_str(&session_note(offer));
    }
    if let Some(offer) = &approval.remember {
        notes.push_str("\n\n");
        notes.push_str(&offer_note(offer, labels));
    }
    notes
}

/// Limits of an application permission beyond the application closing or the session ending.
pub const APPLICATION_LIMITS: &str = "The permission lasts 8 hours at most. Too many changes in a minute ask again, and repeated failures end it.";

/// What the person should weigh before "For this task".
pub const APPLICATION_TRUST: &str = "Only say yes if you trust the agent inside this app.";

/// What "For this task" allows.
pub fn application_scope(offer: &ApplicationOffer) -> &'static str {
    if offer.typing_asks {
        "It can read this app and move around in it until the app closes or this session ends."
    } else {
        "It can read this app, press its buttons and type in it until the app closes or this session ends."
    }
}

/// What still asks after "For this task".
pub fn application_caution(offer: &ApplicationOffer) -> &'static str {
    if offer.typing_asks {
        "Pressing a button or typing here can run something, so it still asks each time."
    } else {
        "It still asks before anything named like delete, send, pay or run."
    }
}

/// What "Only look" does, including to the operation that raised the question.
pub fn only_look_note(offer: &ApplicationOffer) -> String {
    let refused = match offer.needs {
        ApprovedAccess::Look => "every change",
        ApprovedAccess::Work => "every change, this one too",
    };
    format!("\"{ONLY_LOOK}\" lets it read this app and refuses {refused}, without asking again.")
}

/// Requester-controlled text is shown verbatim only for printable ASCII. Everything else,
/// including line breaks and bidirectional overrides, is escaped so it cannot restyle or
/// reorder the question.
pub fn escaped(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if out.len() >= MAX_FIELD_CHARS {
            out.push_str("...");
            break;
        }
        match character {
            ' '..='~' => out.push(character),
            other => out.extend(other.escape_default()),
        }
    }
    out
}

/// The heading and the description of the action, shared by the window and client questions.
/// Every interpolated value is broker-owned or escaped.
pub fn describe(approval: &Approval) -> (String, String) {
    if let Some(pairing) = &approval.pairing {
        return describe_pairing(pairing, &approval.backend);
    }
    let heading = format!("Allow {}?", escaped(&approval.command));
    let mut body = format!(
        "An agent asked Semwright to run this action.\n\nCommand: {}\nApplication: {}\nRisk: {:?}\n\n{}",
        escaped(&approval.command),
        escaped(&approval.backend),
        approval.risk,
        escaped(&approval.summary),
    );
    if let Some(reason) = approval.escalation {
        body.push_str(&format!("\n\nAsked because: {reason}"));
    }
    (heading, body)
}

/// A plugin, not an agent, asks to connect. The code lets the person tell their own plugin apart
/// from another program on this computer that connected to the same local port.
fn describe_pairing(pairing: &PairingPrompt, backend: &str) -> (String, String) {
    let client = escaped(&pairing.client);
    let mut body = format!("{client} is asking to connect to Semwright.\n\n");
    if !pairing.detail.is_empty() {
        body.push_str(&format!("File: {}\n", escaped(&pairing.detail)));
    }
    body.push_str(&format!(
        "Code: {}\nApplication: {}\n\nConnect only if {client} shows the same code. Once connected, agents can work in it through Semwright, and every change still follows your approval settings. Semwright remembers this approval on this computer until you press Disconnect in {client}.",
        pairing.spaced_code(),
        escaped(backend),
    ));
    (format!("Connect {client}?"), body)
}

/// The heading and body shown in the window.
pub fn question(approval: &Approval) -> (String, String) {
    let (heading, mut body) = describe(approval);
    body.push_str(&offer_notes(approval, &platform::fit(buttons(approval))));
    body.push_str(&format!(
        "\n\nSemwright pauses its own desktop control while this window is open. Closing it, or no answer within {} minutes, declines.",
        APPROVAL_TIMEOUT.as_secs() / 60
    ));
    (heading, body)
}

/// What \"Approve for this session\" covers, shared by the window and the card.
pub fn session_note(offer: &GrantOffer) -> String {
    if offer.window_capture {
        return format!(
            "\"{APPROVE_SESSION}\" lets Semwright {} without asking, for up to {} uses, {} minutes or {} minutes without use in this session. Other windows and every other action still ask.",
            semwright_core::window_permission_scope(offer),
            offer.max_operations,
            offer.ttl_seconds.div_ceil(60),
            offer.idle_seconds.div_ceil(60),
        );
    }
    if offer.app_actions {
        return format!(
            "\"{APPROVE_SESSION}\" lets Semwright {} without asking, for up to {} uses, {} minutes or {} minutes without use in this session. {}",
            semwright_core::APP_PERMISSION_SCOPE,
            offer.max_operations,
            offer.ttl_seconds.div_ceil(60),
            offer.idle_seconds.div_ceil(60),
            semwright_core::APP_PERMISSION_CAUTION,
        );
    }
    format!(
        "\"{APPROVE_SESSION}\" lets this command run again without asking, for up to {} operations or {} minutes. Changes to more than {} items at once, and destructive, secret, code-execution and privilege-sensitive actions, always ask.",
        offer.max_operations,
        offer.ttl_seconds.div_ceil(60),
        offer.max_items_per_operation,
    )
}

fn cancelled() -> Error {
    Error::new(
        ErrorCode::Cancelled,
        "Approval request cancelled before dispatch",
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn expired() -> Error {
    Error::new(
        ErrorCode::ConsentRequired,
        "Approval expired before dispatch",
    )
}

pub struct DesktopDialog;

impl DesktopDialog {
    /// Refuse to start when this host cannot show the window, instead of failing every approval.
    pub fn validate() -> Result<()> {
        platform::validate()
    }

    /// Ask whether to end the person's pause, where the card cannot.
    pub async fn ask_to_resume(cancellation: &CancellationToken) -> Result<bool> {
        let body = "It can use your windows, mouse and keyboard again, within its permissions. Closing this window keeps it paused.";
        let labels = [RESUME, DECLINE];
        let choice = platform::ask(RESUME_HEADING, body, &labels, cancellation).await?;
        Ok(choice == Choice::Once && !cancellation.is_cancelled())
    }
}

#[async_trait]
impl Approver for DesktopDialog {
    async fn approve(
        &self,
        approval: Approval,
        cancellation: CancellationToken,
    ) -> Result<ApprovalAnswer> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let (heading, body) = question(&approval);
        approval.shown.mark("window");
        let labels = platform::fit(buttons(&approval));
        let choice = platform::ask(&heading, &body, &labels, &cancellation).await?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        Ok(answer(choice, &approval))
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;

    /// The task dialog shows every offered button.
    pub fn fit(labels: Vec<&'static str>) -> Vec<&'static str> {
        labels
    }
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    pub fn validate() -> Result<()> {
        Ok(())
    }

    pub async fn ask(
        heading: &str,
        body: &str,
        labels: &[&'static str],
        cancellation: &CancellationToken,
    ) -> Result<Choice> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (heading, body, labels) = (heading.to_owned(), body.to_owned(), labels.to_vec());
        let decline = labels.len() - 1;
        let mut worker = tokio::task::spawn_blocking(move || {
            semwright_platform_services::ask_on_desktop(
                TITLE,
                &heading,
                &body,
                &labels,
                decline,
                APPROVAL_TIMEOUT,
                &worker_stop,
            )
            .map(|pressed| pressed.and_then(|index| labels.get(index).copied()))
        });
        let outcome = tokio::select! {
            outcome = &mut worker => outcome,
            _ = cancellation.cancelled() => {
                // The window closes itself on its next timer tick; wait so no dialog outlives the request.
                stop.store(true, Ordering::Release);
                let _ = worker.await;
                return Err(cancelled());
            }
        };
        let pressed = outcome
            .map_err(|_| Error::new(ErrorCode::Internal, "Approval window worker failed"))??;
        Ok(pressed.map(choice_for_label).unwrap_or(Choice::Decline))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    /// `display dialog` shows at most three buttons. With a project rule offered, the task or
    /// session choice gives way to "Remember for this project".
    pub fn fit(labels: Vec<&'static str>) -> Vec<&'static str> {
        if labels.len() <= 3 {
            return labels;
        }
        labels
            .into_iter()
            .filter(|label| *label != APPROVE_TASK && *label != APPROVE_SESSION)
            .collect()
    }

    const OSASCRIPT: &str = "/usr/bin/osascript";
    /// The question arrives as arguments, never as script text, so no requester-controlled
    /// value is parsed as AppleScript. Cancel (Escape) and the timeout raise or report decline.
    const SCRIPT: [&str; 6] = [
        "on run argv",
        "set answer to display dialog (item 3 of argv) with title (item 1 of argv) buttons (items 4 thru -1 of argv) default button \"Decline\" cancel button \"Decline\" with icon caution giving up after 300",
        "if gave up of answer then return \"\"",
        "return button returned of answer",
        "end run",
        "",
    ];

    pub fn validate() -> Result<()> {
        if std::path::Path::new(OSASCRIPT).is_file() {
            Ok(())
        } else {
            Err(Error::unavailable(
                "The approval window needs /usr/bin/osascript",
            ))
        }
    }

    pub async fn ask(
        heading: &str,
        body: &str,
        labels: &[&'static str],
        cancellation: &CancellationToken,
    ) -> Result<Choice> {
        let mut command = tokio::process::Command::new(OSASCRIPT);
        for line in SCRIPT.iter().filter(|line| !line.is_empty()) {
            command.arg("-e").arg(line);
        }
        command
            .arg(TITLE)
            .arg(heading)
            .arg(format!("{heading}\n\n{body}"))
            .args(labels);
        let output = run(command, cancellation).await?;
        if !output.status.success() {
            return Ok(Choice::Decline);
        }
        let pressed = String::from_utf8_lossy(&output.stdout);
        match pressed.trim() {
            "" => Err(expired()),
            label => Ok(choice_for_label(label)),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;

    /// zenity shows every offered button: the first as OK, the others as extra buttons.
    pub fn fit(labels: Vec<&'static str>) -> Vec<&'static str> {
        labels
    }

    /// Fixed system locations only: a program earlier on PATH must not be able to answer.
    const ZENITY: [&str; 2] = ["/usr/bin/zenity", "/bin/zenity"];
    /// zenity exits with 5 when its own timeout elapses.
    const ZENITY_TIMEOUT: i32 = 5;

    fn zenity() -> Option<&'static str> {
        ZENITY
            .into_iter()
            .find(|path| std::path::Path::new(path).is_file())
    }

    pub fn validate() -> Result<()> {
        if zenity().is_none() {
            return Err(Error::unavailable(
                "The approval window needs zenity (install the zenity package) or use --approval-console",
            ));
        }
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
            return Err(Error::unavailable(
                "The approval window needs a graphical session (WAYLAND_DISPLAY or DISPLAY); use --approval-console instead",
            ));
        }
        Ok(())
    }

    pub async fn ask(
        heading: &str,
        body: &str,
        labels: &[&'static str],
        cancellation: &CancellationToken,
    ) -> Result<Choice> {
        let program = zenity().ok_or_else(|| Error::unavailable("zenity is not installed"))?;
        let mut command = tokio::process::Command::new(program);
        command
            .arg("--question")
            .arg("--no-markup")
            .arg("--default-cancel")
            .arg("--width=520")
            .arg(format!("--title={TITLE}"))
            .arg(format!("--text={heading}\n\n{body}"))
            .arg(format!(
                "--ok-label={}",
                labels.first().copied().unwrap_or(APPROVE_ONCE)
            ))
            .arg(format!("--cancel-label={DECLINE}"))
            .arg(format!("--timeout={}", APPROVAL_TIMEOUT.as_secs()));
        for label in labels.iter().skip(1).filter(|label| **label != DECLINE) {
            command.arg(format!("--extra-button={label}"));
        }
        let output = run(command, cancellation).await?;
        zenity_choice(
            labels.first().copied().unwrap_or(DECLINE),
            output.status.code(),
            &String::from_utf8_lossy(&output.stdout),
        )
    }

    /// zenity prints an extra button's label and exits 1; Cancel also exits 1 with no output.
    /// OK carries the first offered label.
    pub fn zenity_choice(first: &str, code: Option<i32>, stdout: &str) -> Result<Choice> {
        match code {
            Some(0) => Ok(choice_for_label(first)),
            Some(ZENITY_TIMEOUT) => Err(expired()),
            Some(1) if !stdout.trim().is_empty() => Ok(choice_for_label(stdout.trim())),
            _ => Ok(Choice::Decline),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;

    pub fn fit(labels: Vec<&'static str>) -> Vec<&'static str> {
        labels
    }

    pub fn validate() -> Result<()> {
        Err(Error::unavailable(
            "The approval window is not available on this platform",
        ))
    }

    pub async fn ask(
        _: &str,
        _: &str,
        _: &[&'static str],
        _: &CancellationToken,
    ) -> Result<Choice> {
        Err(Error::unavailable(
            "The approval window is not available on this platform",
        ))
    }
}

/// Run a dialog helper with no stdin, killing it if the request is cancelled or it outlives the
/// approval window, so a stale question can never be answered later.
#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn run(
    mut command: tokio::process::Command,
    cancellation: &CancellationToken,
) -> Result<std::process::Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|_| Error::unavailable("The approval window could not be opened"))?;
    tokio::select! {
        output = tokio::time::timeout(APPROVAL_TIMEOUT + Duration::from_secs(5), child.wait_with_output()) => {
            output.map_err(|_| expired())?.map_err(Error::from)
        }
        _ = cancellation.cancelled() => Err(cancelled()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semwright_types::Risk;

    fn approval(offer: Option<GrantOffer>) -> Approval {
        Approval {
            subject: None,
            session: String::new(),
            request_id: String::new(),
            command: "driver.figma.frame.delete".into(),
            summary: "Delete frame \u{202e}gnp.exe\nApprove once".into(),
            backend: "driver:figma".into(),
            risk: Risk::Destructive,
            grant_offer: offer,
            escalation: None,
            pairing: None,
            remember: None,
            application: None,
            shown: Default::default(),
        }
    }

    fn pairing() -> Approval {
        Approval {
            subject: None,
            command: semwright_core::PAIRING_COMMAND.into(),
            risk: Risk::PrivilegeSensitive,
            pairing: Some(PairingPrompt {
                id: "0123456789abcdef".into(),
                client: "Figma plugin".into(),
                detail: "Brand \u{202e}kit\nApprove".into(),
                comparison_code: "482913".into(),
                remembered: None,
            }),
            ..approval(None)
        }
    }

    fn offer() -> GrantOffer {
        GrantOffer {
            provider: "driver:figma".into(),
            app: None,
            risk: Risk::MutatingReversible,
            ttl_seconds: 900,
            max_operations: 50,
            max_operations_per_minute: 20,
            max_items_per_operation: 25,
            window_capture: false,
            app_actions: false,
            discloses_image: false,
            idle_seconds: 600,
        }
    }

    fn remember_offer(task_available: bool) -> semwright_core::project_policy::RememberOffer {
        use semwright_policy::{Effect, Guarantee, ProjectRequest, Rule};
        let effects = std::collections::BTreeSet::from([Effect::CreateFile, Effect::Export]);
        let request = ProjectRequest {
            command: "driver.blender.export.gltf",
            risk: Risk::MutatingReversible,
            app: Some("blender"),
            provider: "driver:blender",
            provider_version: Some("1.1.0"),
            typed: true,
            path: Some("outputs/robot.glb"),
            effects: &effects,
        };
        semwright_core::project_policy::RememberOffer {
            project: "robot-game".into(),
            project_name: "RobotGame".into(),
            rule: Rule::from_request(&request, "r1", "approval card", 1).unwrap(),
            guarantee: Guarantee::TypedOperation,
            task_available,
        }
    }

    fn remembering(task_available: bool) -> Approval {
        Approval {
            subject: None,
            command: "driver.blender.export.gltf".into(),
            risk: Risk::MutatingReversible,
            remember: Some(remember_offer(task_available)),
            ..approval(Some(offer()))
        }
    }

    #[test]
    fn each_choice_is_honored_only_when_offered() {
        let plain = approval(None);
        let session = approval(Some(offer()));
        assert_eq!(answer(Choice::Once, &plain), ApprovalAnswer::Once);
        assert_eq!(answer(Choice::Decline, &session), ApprovalAnswer::Declined);
        assert_eq!(answer(Choice::Session, &plain), ApprovalAnswer::Declined);
        assert_eq!(
            answer(Choice::Session, &session),
            ApprovalAnswer::Session(GrantScope::Command)
        );
        assert_eq!(answer(Choice::Task, &session), ApprovalAnswer::Declined);
        assert_eq!(answer(Choice::Remember, &session), ApprovalAnswer::Declined);
        assert_eq!(
            answer(Choice::Task, &remembering(false)),
            ApprovalAnswer::Declined
        );
        assert_eq!(
            answer(Choice::Task, &remembering(true)),
            ApprovalAnswer::Task
        );
        assert_eq!(
            answer(Choice::Remember, &remembering(false)),
            ApprovalAnswer::Remember
        );
    }

    #[test]
    fn a_rule_offer_adds_remember_and_the_task_choice_replaces_the_session_one() {
        assert_eq!(
            buttons(&remembering(false)),
            vec![APPROVE_ONCE, APPROVE_SESSION, REMEMBER, DECLINE]
        );
        assert_eq!(
            buttons(&remembering(true)),
            vec![APPROVE_ONCE, APPROVE_TASK, REMEMBER, DECLINE]
        );
        let labels = buttons(&remembering(true));
        let (decline, others) = labels.split_last().unwrap();
        assert_eq!(*decline, DECLINE);
        for label in others {
            assert_ne!(choice_for_label(label), Choice::Decline, "{label}");
        }
    }

    #[test]
    fn the_question_shows_the_exact_rule_that_remember_saves() {
        let question = remembering(true);
        let offer = question.remember.clone().unwrap();
        let (_, body) = question_text(&question);
        assert!(body.contains(&offer.rule.describe()));
        assert!(body.contains("Typed operation"));
        assert!(body.contains(APPROVE_TASK));
        // The task choice replaced the session one, so its note is not shown.
        assert!(!body.contains(APPROVE_SESSION));
    }

    #[test]
    fn the_question_explains_only_the_choices_it_shows() {
        // The macOS dialog has room for three buttons and leaves the task choice out.
        let notes = offer_notes(&remembering(true), &[APPROVE_ONCE, REMEMBER, DECLINE]);
        assert!(notes.contains(REMEMBER));
        assert!(!notes.contains(APPROVE_TASK));
    }

    fn question_text(approval: &Approval) -> (String, String) {
        let (heading, mut body) = describe(approval);
        body.push_str(&offer_notes(approval, &buttons(approval)));
        (heading, body)
    }

    #[test]
    fn session_button_appears_only_with_an_offer_and_decline_is_last() {
        assert_eq!(buttons(&approval(None)), vec![APPROVE_ONCE, DECLINE]);
        assert_eq!(
            buttons(&approval(Some(offer()))),
            vec![APPROVE_ONCE, APPROVE_SESSION, DECLINE]
        );
    }

    #[test]
    fn pairing_asks_to_connect_and_shows_the_code_the_plugin_shows() {
        let question = pairing();
        assert_eq!(buttons(&question), vec![CONNECT, DECLINE]);
        assert_eq!(choice_for_label(CONNECT), Choice::Once);
        let (heading, body) = describe(&question);
        assert_eq!(heading, "Connect Figma plugin?");
        assert!(body.contains("Code: 482 913"));
        assert!(body.contains("Application: driver:figma"));
        assert!(!body.contains('\u{202e}'));
        assert!(body.contains("File: Brand \\u{202e}kit\\nApprove"));
        assert!(!body.contains("An agent asked"));
    }

    #[test]
    fn unknown_labels_decline() {
        assert_eq!(choice_for_label(APPROVE_ONCE), Choice::Once);
        assert_eq!(choice_for_label(APPROVE_SESSION), Choice::Session);
        for label in ["", "approve once", "Approve once ", "OK", "Yes"] {
            assert_eq!(choice_for_label(label), Choice::Decline, "{label:?}");
        }
    }

    #[test]
    fn requester_text_cannot_reorder_or_restyle_the_question() {
        let (_, body) = question(&approval(None));
        assert!(!body.contains('\u{202e}'));
        assert!(body.contains("\\u{202e}gnp.exe\\nApprove once"));
        assert!(!body.contains(APPROVE_SESSION));
        assert!(escaped(&"x".repeat(9000)).len() <= MAX_FIELD_CHARS + 3);
    }

    #[test]
    fn session_terms_are_explained_only_when_offered() {
        let (heading, body) = question(&approval(Some(offer())));
        assert_eq!(heading, "Allow driver.figma.frame.delete?");
        assert!(body.contains("up to 50 operations or 15 minutes"));
        assert!(body.contains("more than 25 items"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zenity_exit_codes_map_to_choices() {
        use platform::zenity_choice;
        assert_eq!(
            zenity_choice(WORK_IN_APP, Some(0), "").unwrap(),
            Choice::WorkInApp
        );
        assert_eq!(
            zenity_choice(APPROVE_ONCE, Some(0), "").unwrap(),
            Choice::Once
        );
        assert_eq!(
            zenity_choice(APPROVE_ONCE, Some(1), &format!("{APPROVE_SESSION}\n")).unwrap(),
            Choice::Session
        );
        assert_eq!(
            zenity_choice(APPROVE_ONCE, Some(1), "").unwrap(),
            Choice::Decline
        );
        assert_eq!(
            zenity_choice(APPROVE_ONCE, None, "").unwrap(),
            Choice::Decline
        );
        assert_eq!(
            zenity_choice(APPROVE_ONCE, Some(5), "").unwrap_err().code,
            ErrorCode::ConsentRequired
        );
    }

    #[tokio::test]
    async fn a_cancelled_request_never_opens_a_window() {
        let token = CancellationToken::new();
        token.cancel();
        let error = DesktopDialog
            .approve(approval(Some(offer())), token)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }

    #[test]
    fn an_application_question_takes_only_its_own_answers() {
        let mut question = approval(Some(offer()));
        question.application = Some(ApplicationOffer {
            needs: ApprovedAccess::Work,
            typing_asks: false,
        });
        let labels = buttons(&question);
        assert_eq!(labels, [WORK_IN_APP, ONLY_LOOK, DECLINE]);
        let answers: Vec<_> = labels
            .iter()
            .map(|label| answer(choice_for_label(label), &question))
            .collect();
        assert_eq!(
            answers,
            [
                ApprovalAnswer::Application(ApprovedAccess::Work),
                ApprovalAnswer::Application(ApprovedAccess::Look),
                ApprovalAnswer::Declined,
            ]
        );
        for choice in [
            Choice::Once,
            Choice::Session,
            Choice::Task,
            Choice::Remember,
        ] {
            assert_eq!(answer(choice, &question), ApprovalAnswer::Declined);
        }
        let plain = approval(None);
        for choice in [Choice::WorkInApp, Choice::OnlyLook] {
            assert_eq!(answer(choice, &plain), ApprovalAnswer::Declined);
        }
        assert!(offer_notes(&question, &labels).contains("this one too"));
    }
}
