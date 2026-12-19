//! Human approval in a broker-owned desktop window. The question and the answer stay between
//! this process and the person at the desktop: nothing is offered over IPC or MCP, so no client
//! or agent can answer on the person's behalf.
use async_trait::async_trait;
use semwright_core::{Approval, ApprovalAnswer, Approver, GrantOffer, GrantScope};
use semwright_types::{Error, ErrorCode, Result};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long a question stays open by default. Long enough for a person who stepped away from
/// the screen; the owner can change it with `approval_timeout_seconds`.
pub const DEFAULT_APPROVAL_TIMEOUT: Duration = Duration::from_secs(600);
/// Bounds for `approval_timeout_seconds`. While a question is open the broker pauses its own
/// desktop control, so the upper bound keeps one unanswered question from stalling it for long.
pub const MIN_APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_APPROVAL_TIMEOUT: Duration = Duration::from_secs(3600);
pub const TITLE: &str = "Semwright approval";
pub const APPROVE_ONCE: &str = "Approve once";
pub const APPROVE_SESSION: &str = "Approve for this session";
pub const DECLINE: &str = "Decline";
const MAX_FIELD_CHARS: usize = 4096;

/// The person's choice, before policy decides what it may grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Once,
    Session,
    Decline,
}

/// Buttons in display order. "Approve for this session" appears only when policy offered a grant.
pub fn buttons(offered: bool) -> Vec<&'static str> {
    if offered {
        vec![APPROVE_ONCE, APPROVE_SESSION, DECLINE]
    } else {
        vec![APPROVE_ONCE, DECLINE]
    }
}

pub fn choice_for_label(label: &str) -> Choice {
    match label {
        APPROVE_ONCE => Choice::Once,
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

/// The heading and body shown in the window.
pub fn question(approval: &Approval, timeout: Duration) -> (String, String) {
    let (heading, mut body) = describe(approval);
    if let Some(offer) = &approval.grant_offer {
        body.push_str("\n\n");
        body.push_str(&session_note(offer));
    }
    body.push_str(&format!(
        "\n\nSemwright pauses its own desktop control while this window is open. Closing it, or no answer within {}, declines.",
        minutes(timeout)
    ));
    (heading, body)
}

fn session_note(offer: &GrantOffer) -> String {
    if offer.window_capture {
        return format!(
            "\"{APPROVE_SESSION}\" lets Semwright capture this same window again without asking, for up to {} captures or {} minutes in this session. Other windows and every other action still ask.",
            offer.max_operations,
            offer.ttl_seconds.div_ceil(60),
        );
    }
    format!(
        "\"{APPROVE_SESSION}\" lets this command run again without asking, for up to {} operations or {} minutes. Changes to more than {} items at once, and destructive, secret, code-execution and privilege-sensitive actions, always ask.",
        offer.max_operations,
        offer.ttl_seconds.div_ceil(60),
        offer.max_items_per_operation,
    )
}

fn minutes(timeout: Duration) -> String {
    match timeout.as_secs().div_ceil(60) {
        1 => "1 minute".into(),
        count => format!("{count} minutes"),
    }
}

/// The result an agent receives when nobody answered. Nothing ran, so the agent can safely ask
/// the person in its own conversation and try again.
pub fn expired(timeout: Duration) -> Error {
    Error::new(
        ErrorCode::ConsentRequired,
        format!(
            "Nobody answered the Semwright approval window within {}, so nothing ran. Ask the user to watch for the Semwright approval window (it may be behind other windows or flashing in the taskbar), then try again.",
            minutes(timeout)
        ),
    )
}

fn cancelled() -> Error {
    Error::new(
        ErrorCode::Cancelled,
        "Approval request cancelled before dispatch",
    )
}

pub struct DesktopDialog {
    timeout: Duration,
}

impl DesktopDialog {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }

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
        let (heading, body) = question(&approval, self.timeout);
        let choice = platform::ask(
            &heading,
            &body,
            &buttons(offered),
            self.timeout,
            &cancellation,
        )
        .await?;
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        Ok(answer(choice, offered))
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;
    use semwright_platform_services::DesktopAnswer;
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
        timeout: Duration,
        cancellation: &CancellationToken,
    ) -> Result<Choice> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (heading, body, shown) = (heading.to_owned(), body.to_owned(), labels.to_vec());
        let decline = labels.len() - 1;
        let mut worker = tokio::task::spawn_blocking(move || {
            semwright_platform_services::ask_on_desktop(
                TITLE,
                &heading,
                &body,
                &shown,
                decline,
                timeout,
                &worker_stop,
            )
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
        let ended = outcome
            .map_err(|_| Error::new(ErrorCode::Internal, "Approval window worker failed"))??;
        match ended {
            DesktopAnswer::Pressed(index) => Ok(labels
                .get(index)
                .copied()
                .map(choice_for_label)
                .unwrap_or(Choice::Decline)),
            DesktopAnswer::Closed => Ok(Choice::Decline),
            DesktopAnswer::Expired => Err(expired(timeout)),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    const OSASCRIPT: &str = "/usr/bin/osascript";
    /// The question arrives as arguments, never as script text, so no requester-controlled
    /// value is parsed as AppleScript. Cancel (Escape) and the timeout raise or report decline.
    /// `activate` brings the dialog in front of other applications' windows.
    const SCRIPT: [&str; 7] = [
        "on run argv",
        "activate",
        "set answer to display dialog (item 3 of argv) with title (item 1 of argv) buttons (items 5 thru -1 of argv) default button \"Decline\" cancel button \"Decline\" with icon caution giving up after ((item 4 of argv) as integer)",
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
        timeout: Duration,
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
            .arg(timeout.as_secs().to_string())
            .args(labels);
        let output = run(command, timeout, cancellation).await?;
        if !output.status.success() {
            return Ok(Choice::Decline);
        }
        let pressed = String::from_utf8_lossy(&output.stdout);
        match pressed.trim() {
            "" => Err(expired(timeout)),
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
        timeout: Duration,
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
            .arg(format!("--ok-label={APPROVE_ONCE}"))
            .arg(format!("--cancel-label={DECLINE}"))
            .arg(format!("--timeout={}", timeout.as_secs()));
        if labels.contains(&APPROVE_SESSION) {
            command.arg(format!("--extra-button={APPROVE_SESSION}"));
        }
        let output = run(command, timeout, cancellation).await?;
        zenity_choice(
            output.status.code(),
            &String::from_utf8_lossy(&output.stdout),
            timeout,
        )
    }

    /// zenity prints an extra button's label and exits 1; Cancel also exits 1 with no output.
    pub fn zenity_choice(code: Option<i32>, stdout: &str, timeout: Duration) -> Result<Choice> {
        match code {
            Some(0) => Ok(Choice::Once),
            Some(ZENITY_TIMEOUT) => Err(expired(timeout)),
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
        _: Duration,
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
    timeout: Duration,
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
        output = tokio::time::timeout(timeout + Duration::from_secs(5), child.wait_with_output()) => {
            output.map_err(|_| expired(timeout))?.map_err(Error::from)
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
        assert_eq!(buttons(false), vec![APPROVE_ONCE, DECLINE]);
        assert_eq!(buttons(true), vec![APPROVE_ONCE, APPROVE_SESSION, DECLINE]);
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
        let (_, body) = question(&approval(None), DEFAULT_APPROVAL_TIMEOUT);
        assert!(!body.contains('\u{202e}'));
        assert!(body.contains("\\u{202e}gnp.exe\\nApprove once"));
        assert!(!body.contains(APPROVE_SESSION));
        assert!(escaped(&"x".repeat(9000)).len() <= MAX_FIELD_CHARS + 3);
    }

    #[test]
    fn session_terms_are_explained_only_when_offered() {
        let (heading, body) = question(&approval(Some(offer())), DEFAULT_APPROVAL_TIMEOUT);
        assert_eq!(heading, "Allow driver.figma.frame.delete?");
        assert!(body.contains("up to 50 operations or 15 minutes"));
        assert!(body.contains("more than 25 items"));
    }

    #[test]
    fn the_window_states_the_configured_wait() {
        let (_, body) = question(&approval(None), Duration::from_secs(600));
        assert!(body.contains("no answer within 10 minutes, declines"));
        let (_, body) = question(&approval(None), Duration::from_secs(60));
        assert!(body.contains("no answer within 1 minute, declines"));
    }

    #[test]
    fn an_expired_question_tells_the_agent_to_ask_the_user() {
        let error = expired(Duration::from_secs(600));
        assert_eq!(error.code, ErrorCode::ConsentRequired);
        assert!(error.outcome_known);
        assert!(error.message.contains("within 10 minutes, so nothing ran"));
        assert!(error.message.contains("Ask the user"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zenity_exit_codes_map_to_choices() {
        use platform::zenity_choice;
        let timeout = DEFAULT_APPROVAL_TIMEOUT;
        assert_eq!(zenity_choice(Some(0), "", timeout).unwrap(), Choice::Once);
        assert_eq!(
            zenity_choice(Some(1), &format!("{APPROVE_SESSION}\n"), timeout).unwrap(),
            Choice::Session
        );
        assert_eq!(
            zenity_choice(Some(1), "", timeout).unwrap(),
            Choice::Decline
        );
        assert_eq!(zenity_choice(None, "", timeout).unwrap(), Choice::Decline);
        assert_eq!(
            zenity_choice(Some(5), "", timeout).unwrap_err().code,
            ErrorCode::ConsentRequired
        );
    }

    #[tokio::test]
    async fn a_cancelled_request_never_opens_a_window() {
        let token = CancellationToken::new();
        token.cancel();
        let error = DesktopDialog::new(DEFAULT_APPROVAL_TIMEOUT)
            .approve(approval(Some(offer())), token)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
    }
}
