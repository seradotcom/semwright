//! Human approval in a broker-owned desktop window. The question and the answer stay between
//! this process and the person at the desktop: nothing is offered over IPC or MCP, so no client
//! or agent can answer on the person's behalf.
use async_trait::async_trait;
use semwright_core::{Approval, ApprovalAnswer, Approver, GrantOffer, GrantScope};
use semwright_types::{Error, ErrorCode, PairingPrompt, Result};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long a question stays open before it counts as declined.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(semwright_types::APPROVAL_WAIT_SECONDS);
pub const TITLE: &str = "Semwright approval";
pub const APPROVE_ONCE: &str = "Approve once";
pub const APPROVE_SESSION: &str = "Approve for this session";
pub const CONNECT: &str = "Connect";
pub const DECLINE: &str = "Decline";
const MAX_FIELD_CHARS: usize = 4096;

/// The person's choice, before policy decides what it may grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Once,
    Session,
    Decline,
}

/// Buttons in display order. "Approve for this session" appears only when policy offered a grant;
/// a pairing question offers only "Connect" and "Decline".
pub fn buttons(approval: &Approval) -> Vec<&'static str> {
    if approval.pairing.is_some() {
        vec![CONNECT, DECLINE]
    } else if approval.grant_offer.is_some() {
        vec![APPROVE_ONCE, APPROVE_SESSION, DECLINE]
    } else {
        vec![APPROVE_ONCE, DECLINE]
    }
}

pub fn choice_for_label(label: &str) -> Choice {
    match label {
        APPROVE_ONCE | CONNECT => Choice::Once,
        APPROVE_SESSION => Choice::Session,
        _ => Choice::Decline,
    }
}

/// A session choice is honored only when the broker offered one, and only at command scope:
/// the narrowest grant. Provider-wide grants remain available on the approval console.
pub fn answer(choice: Choice, offered: bool) -> ApprovalAnswer {
    match choice {
        Choice::Once => ApprovalAnswer::Once,
        Choice::Session if offered => ApprovalAnswer::Session(GrantScope::Command),
        Choice::Session | Choice::Decline => ApprovalAnswer::Declined,
    }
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
    if let Some(offer) = &approval.grant_offer {
        body.push_str("\n\n");
        body.push_str(&session_note(offer));
    }
    body.push_str(&format!(
        "\n\nSemwright pauses its own desktop control while this window is open. Closing it, or no answer within {} minutes, declines.",
        APPROVAL_TIMEOUT.as_secs() / 60
    ));
    (heading, body)
}

fn session_note(offer: &GrantOffer) -> String {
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
        "\"{APPROVE_SESSION}\" lets this command run again without asking, for up to {} operations or {} minutes, for every conversation that reaches Semwright through the same app connection. Changes to more than {} items at once, and destructive, secret, code-execution and privilege-sensitive actions, always ask.",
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
        let offered = approval.grant_offer.is_some();
        let (heading, body) = question(&approval);
        approval.shown.mark("window");
        let choice = platform::ask(&heading, &body, &buttons(&approval), &cancellation).await?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        Ok(answer(choice, offered))
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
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
        if labels.contains(&APPROVE_SESSION) {
            command.arg(format!("--extra-button={APPROVE_SESSION}"));
        }
        let output = run(command, cancellation).await?;
        zenity_choice(
            output.status.code(),
            &String::from_utf8_lossy(&output.stdout),
        )
    }

    /// zenity prints an extra button's label and exits 1; Cancel also exits 1 with no output.
    pub fn zenity_choice(code: Option<i32>, stdout: &str) -> Result<Choice> {
        match code {
            Some(0) => Ok(Choice::Once),
            Some(ZENITY_TIMEOUT) => Err(expired()),
            Some(1) if stdout.trim() == APPROVE_SESSION => Ok(Choice::Session),
            _ => Ok(Choice::Decline),
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod platform {
    use super::*;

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
            shown: Default::default(),
        }
    }

    fn pairing() -> Approval {
        Approval {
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

    #[test]
    fn session_is_only_granted_when_offered_and_only_for_the_command() {
        assert_eq!(answer(Choice::Once, false), ApprovalAnswer::Once);
        assert_eq!(answer(Choice::Decline, true), ApprovalAnswer::Declined);
        assert_eq!(answer(Choice::Session, false), ApprovalAnswer::Declined);
        assert_eq!(
            answer(Choice::Session, true),
            ApprovalAnswer::Session(GrantScope::Command)
        );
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
        assert!(body.contains("every conversation that reaches Semwright through the same app"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zenity_exit_codes_map_to_choices() {
        use platform::zenity_choice;
        assert_eq!(zenity_choice(Some(0), "").unwrap(), Choice::Once);
        assert_eq!(
            zenity_choice(Some(1), &format!("{APPROVE_SESSION}\n")).unwrap(),
            Choice::Session
        );
        assert_eq!(zenity_choice(Some(1), "").unwrap(), Choice::Decline);
        assert_eq!(zenity_choice(None, "").unwrap(), Choice::Decline);
        assert_eq!(
            zenity_choice(Some(5), "").unwrap_err().code,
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
}
