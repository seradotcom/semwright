//! Approval questions as a card, movable with the mouse, that never takes focus.
//!
//! Questions wait in a first-come queue and the card shows one at a time, with how many more
//! are waiting. Like the approval window, the card belongs to the broker: no client or agent
//! can see or answer it, and only real mouse clicks press its buttons (the desktop surface
//! enforces that). The person's stop declines every question at once.
use crate::project_card::{FIRST_RUN_BUTTONS, first_run_choice, first_run_question};
use crate::{
    approval_dialog::{answer, buttons, choice_for_label, describe, offer_notes},
    safety::{Safety, waits_for_person},
};
use async_trait::async_trait;
use semwright_core::project_policy::{FirstRun, ProjectIntro, ProjectSetup};
use semwright_core::{Approval, ApprovalAnswer, Approver};
use semwright_types::{Error, ErrorCode, Result};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, oneshot};
use tokio_util::sync::CancellationToken;

/// How long a shown card waits for an answer. Time in the queue does not count, but the broker
/// still ends a request at its longest lifetime.
pub const CARD_TIMEOUT: Duration = crate::approval_dialog::APPROVAL_TIMEOUT;

/// Where a card is drawn. The surface reports the pressed button's index through `pressed`.
pub trait CardSurface: Send + Sync {
    fn show(&self, id: u64, heading: &str, body: &str, buttons: &[&'static str], waiting: usize);
    fn set_waiting(&self, id: u64, waiting: usize);
    fn hide(&self, id: u64);
}

/// Routes button presses from the surface to the question that is shown.
#[derive(Default)]
pub struct Presses {
    pending: Mutex<Option<(u64, oneshot::Sender<usize>)>>,
}

impl Presses {
    fn expect(&self, id: u64) -> oneshot::Receiver<usize> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some((id, sender));
        }
        receiver
    }

    fn forget(&self, id: u64) {
        if let Ok(mut pending) = self.pending.lock()
            && pending.as_ref().is_some_and(|(shown, _)| *shown == id)
        {
            *pending = None;
        }
    }

    /// A press on card `id`. Ignored unless that card is the one shown.
    pub fn pressed(&self, id: u64, button: usize) {
        if let Ok(mut pending) = self.pending.lock()
            && pending.as_ref().is_some_and(|(shown, _)| *shown == id)
            && let Some((_, sender)) = pending.take()
        {
            let _ = sender.send(button);
        }
    }
}

/// The card text: what is asked, what the session option covers, and when it expires.
pub fn card_question(approval: &Approval) -> (String, String) {
    let (heading, mut body) = describe(approval);
    body.push_str(&offer_notes(approval, &buttons(approval)));
    body.push_str(&format!(
        "\n\nThe agent waits for your answer and Semwright holds its own desktop control. No answer within {} minutes declines.",
        CARD_TIMEOUT.as_secs() / 60
    ));
    (heading, body)
}

pub struct CardApprover {
    surface: Arc<dyn CardSurface>,
    presses: Arc<Presses>,
    safety: Arc<Safety>,
    turn: Semaphore,
    queued: AtomicUsize,
    next_id: AtomicU64,
    shown: Mutex<Option<u64>>,
    timeout: Duration,
    /// Told the project id when the owner chooses to set a new project up.
    on_set_up: Mutex<Option<SetUpHook>>,
}

/// Called with the project id after the owner chose "Set up permissions".
pub type SetUpHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Decrements the queue length when a question stops waiting for its turn.
struct Queued<'a>(&'a CardApprover);

impl Drop for Queued<'_> {
    fn drop(&mut self) {
        self.0.queued.fetch_sub(1, Ordering::AcqRel);
        self.0.refresh_waiting();
    }
}

/// Hides the card however the question ends.
struct Shown<'a> {
    approver: &'a CardApprover,
    id: u64,
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        self.approver.presses.forget(self.id);
        self.approver.surface.hide(self.id);
        if let Ok(mut shown) = self.approver.shown.lock()
            && *shown == Some(self.id)
        {
            *shown = None;
        }
    }
}

fn cancelled() -> Error {
    Error::new(
        ErrorCode::Cancelled,
        "Approval request cancelled before dispatch",
    )
}

impl CardApprover {
    pub fn new(surface: Arc<dyn CardSurface>, presses: Arc<Presses>, safety: Arc<Safety>) -> Self {
        Self::with_timeout(surface, presses, safety, CARD_TIMEOUT)
    }

    pub fn with_timeout(
        surface: Arc<dyn CardSurface>,
        presses: Arc<Presses>,
        safety: Arc<Safety>,
        timeout: Duration,
    ) -> Self {
        Self {
            surface,
            presses,
            safety,
            turn: Semaphore::new(1),
            queued: AtomicUsize::new(0),
            next_id: AtomicU64::new(1),
            shown: Mutex::new(None),
            timeout,
            on_set_up: Mutex::new(None),
        }
    }

    /// Run `hook` after the owner chooses to set a new project up, for example to open the
    /// permissions window on it.
    pub fn on_set_up(&self, hook: SetUpHook) {
        *self
            .on_set_up
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    fn refresh_waiting(&self) {
        let shown = self.shown.lock().ok().and_then(|shown| *shown);
        if let Some(id) = shown {
            self.surface
                .set_waiting(id, self.queued.load(Ordering::Acquire));
        }
    }
}

/// How one shown card ended.
enum Ended {
    Pressed(&'static str),
    Stopped,
}

impl CardApprover {
    /// Wait for this question's turn, show it, and return the label the person pressed, or
    /// `Stopped` when they stopped all agent work. `on_shown` runs once the card is visible.
    async fn ask(
        &self,
        heading: &str,
        body: &str,
        labels: &[&'static str],
        cancellation: &CancellationToken,
        stop: &CancellationToken,
        on_shown: impl FnOnce(),
    ) -> Result<Ended> {
        if cancellation.is_cancelled() {
            return Err(cancelled());
        }
        let counted = self.safety.approval_waiting();
        // Wait for this question's turn. The semaphore is fair, so questions are shown in the
        // order they arrived.
        let permit = {
            self.queued.fetch_add(1, Ordering::AcqRel);
            self.refresh_waiting();
            let _queued = Queued(self);
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancelled()),
                _ = stop.cancelled() => return Ok(Ended::Stopped),
                permit = self.turn.acquire() => permit
                    .map_err(|_| Error::new(ErrorCode::Internal, "Approval queue closed"))?,
            }
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let pressed = self.presses.expect(id);
        if let Ok(mut shown) = self.shown.lock() {
            *shown = Some(id);
        }
        let shown = Shown { approver: self, id };
        self.surface.show(
            id,
            heading,
            body,
            labels,
            self.queued.load(Ordering::Acquire),
        );
        on_shown();
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(cancelled()),
            _ = stop.cancelled() => Ok(Ended::Stopped),
            _ = tokio::time::sleep(self.timeout) => Err(Error::new(
                ErrorCode::ConsentRequired,
                "Approval expired before dispatch",
            )),
            index = pressed => Ok(match index.ok().and_then(|index| labels.get(index)) {
                Some(label) => Ended::Pressed(label),
                None => Ended::Stopped,
            }),
        };
        drop((shown, permit, counted));
        outcome
    }
}

#[async_trait]
impl Approver for CardApprover {
    async fn approve(
        &self,
        approval: Approval,
        cancellation: CancellationToken,
    ) -> Result<ApprovalAnswer> {
        let stop = self.safety.stop_token();
        let labels = buttons(&approval);
        let (heading, body) = card_question(&approval);
        // Recorded in the operation's audit record: the card is on screen, not just queued.
        let ended = self
            .ask(&heading, &body, &labels, &cancellation, &stop, || {
                approval.shown.mark("window")
            })
            .await?;
        let answer = match ended {
            Ended::Pressed(label) => answer(choice_for_label(label), &approval),
            Ended::Stopped => ApprovalAnswer::Declined,
        };
        // The person kept using the computer while the card waited, or paused the agent. An
        // approved desktop action waits for them again instead of running over them.
        if answer != ApprovalAnswer::Declined && waits_for_person(&approval.command, approval.risk)
        {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(ApprovalAnswer::Declined),
                clear = self.safety.wait_until_clear(&cancellation) => clear?,
            }
        }
        Ok(answer)
    }
}

#[async_trait]
impl ProjectSetup for CardApprover {
    async fn first_run(
        &self,
        intro: ProjectIntro,
        cancellation: CancellationToken,
    ) -> Result<FirstRun> {
        let stop = self.safety.stop_token();
        let (heading, mut body) = first_run_question(&intro);
        body.push_str(&format!(
            "\n\nThe agent waits for your choice. No answer within {} minutes declines.",
            CARD_TIMEOUT.as_secs() / 60
        ));
        let ended = self
            .ask(
                &heading,
                &body,
                &FIRST_RUN_BUTTONS,
                &cancellation,
                &stop,
                || {},
            )
            .await?;
        let choice = match ended {
            Ended::Pressed(label) => first_run_choice(label),
            Ended::Stopped => FirstRun::Declined,
        };
        if choice == FirstRun::SetUp {
            let hook = self
                .on_set_up
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook(&intro.id);
            }
        }
        Ok(choice)
    }
}

/// The Windows surface: card, tray indicator, stop shortcut and real-input detection.
#[cfg(target_os = "windows")]
pub mod windows {
    use super::*;
    use crate::permissions_view::{LineKind, Screen};
    use crate::permissions_window::{PanelEvent, PanelSurface, PermissionsWindow};
    use crate::safety::Status;
    use semwright_platform_services::{
        DesktopEvent, DesktopSurface, Indicator, PanelButton, PanelLine, PanelStyle,
    };
    use std::sync::OnceLock;

    pub struct WindowsCard(DesktopSurface);

    impl CardSurface for WindowsCard {
        fn show(
            &self,
            id: u64,
            heading: &str,
            body: &str,
            buttons: &[&'static str],
            waiting: usize,
        ) {
            self.0.show_card(id, heading, body, buttons, waiting);
        }
        fn set_waiting(&self, id: u64, waiting: usize) {
            self.0.set_waiting(id, waiting);
        }
        fn hide(&self, id: u64) {
            self.0.hide_card(id);
        }
    }

    /// The permissions panel, drawn by the same desktop thread as the card.
    struct WindowsPanel(Arc<WindowsCard>);

    impl PanelSurface for WindowsPanel {
        fn show(&self, revision: u64, screen: &Screen, activate: bool) {
            let lines = screen
                .lines
                .iter()
                .map(|line| PanelLine {
                    style: match line.kind {
                        LineKind::Heading => PanelStyle::Heading,
                        LineKind::Text => PanelStyle::Text,
                        LineKind::Note => PanelStyle::Note,
                    },
                    text: line.text.clone(),
                    buttons: line
                        .buttons
                        .iter()
                        .map(|button| PanelButton {
                            label: button.label.clone(),
                            selected: button.selected,
                        })
                        .collect(),
                })
                .collect();
            self.0
                .0
                .show_panel(revision, &screen.title, lines, activate);
        }
        fn close(&self) {
            self.0.0.close_panel();
        }
    }

    /// The card and the permissions window, sharing one desktop surface.
    pub struct Started {
        pub card: Arc<CardApprover>,
        pub permissions: PermissionsWindow,
    }

    fn indicator(status: &Status) -> Indicator {
        if status.approvals_waiting > 0 {
            Indicator::Waiting
        } else if status.holding() {
            Indicator::Paused
        } else if status.running > 0 {
            Indicator::Working
        } else {
            Indicator::Idle
        }
    }

    /// Start the desktop surface and wire it to the safety controls. Must run inside the
    /// broker's Tokio runtime.
    pub fn start(safety: Arc<Safety>) -> Result<Started> {
        let presses = Arc::new(Presses::default());
        let runtime = tokio::runtime::Handle::current();
        let permissions: Arc<OnceLock<PermissionsWindow>> = Arc::new(OnceLock::new());
        let events = {
            let presses = presses.clone();
            let safety = safety.clone();
            let permissions = permissions.clone();
            move |event| {
                let _entered = runtime.enter();
                let panel = |event| {
                    if let Some(window) = permissions.get() {
                        window.send(event);
                    }
                };
                match event {
                    DesktopEvent::Pressed { card, button } => presses.pressed(card, button),
                    DesktopEvent::Stop => safety.stop(),
                    DesktopEvent::TogglePause => safety.toggle_paused(),
                    DesktopEvent::PersonInput => safety.person_input(),
                    DesktopEvent::OpenPermissions => panel(PanelEvent::Open),
                    DesktopEvent::PanelPressed {
                        revision,
                        line,
                        button,
                    } => panel(PanelEvent::Pressed {
                        revision,
                        line,
                        button,
                    }),
                    DesktopEvent::PanelClosed => panel(PanelEvent::Closed),
                }
            }
        };
        let desktop = DesktopSurface::start(events)?;
        if !desktop.shortcut_registered() {
            tracing::warn!(
                shortcut = semwright_platform_services::STOP_SHORTCUT,
                "another program owns the stop shortcut; use the tray icon to stop agent work"
            );
        }
        let surface = Arc::new(WindowsCard(desktop));
        let mut status = safety.watch();
        let indicator_surface = surface.clone();
        tokio::spawn(async move {
            loop {
                let current = *status.borrow_and_update();
                indicator_surface.0.set_status(
                    &current.summary(),
                    indicator(&current),
                    current.paused_by_person,
                );
                if status.changed().await.is_err() {
                    break;
                }
            }
        });
        let window = PermissionsWindow::start(Arc::new(WindowsPanel(surface.clone())));
        let _ = permissions.set(window.clone());
        let card = Arc::new(CardApprover::new(surface, presses, safety));
        let focus = window.clone();
        card.on_set_up(Arc::new(move |project: &str| {
            focus.send(PanelEvent::Focus(project.to_owned()));
        }));
        Ok(Started {
            card,
            permissions: window,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approval_dialog::{APPROVE_ONCE, APPROVE_SESSION, DECLINE};
    use semwright_core::{GrantOffer, GrantScope};
    use semwright_types::Risk;

    #[derive(Default)]
    struct Recorder {
        log: Mutex<Vec<String>>,
    }

    impl CardSurface for Recorder {
        fn show(&self, id: u64, heading: &str, _: &str, buttons: &[&'static str], waiting: usize) {
            self.log.lock().unwrap().push(format!(
                "show {id} {heading} [{}] +{waiting}",
                buttons.join("|")
            ));
        }
        fn set_waiting(&self, id: u64, waiting: usize) {
            self.log
                .lock()
                .unwrap()
                .push(format!("waiting {id} +{waiting}"));
        }
        fn hide(&self, id: u64) {
            self.log.lock().unwrap().push(format!("hide {id}"));
        }
    }

    impl Recorder {
        fn lines(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    fn approval(command: &str, offer: bool) -> Approval {
        Approval {
            session: "s".into(),
            request_id: command.into(),
            command: command.into(),
            summary: "{}".into(),
            backend: "driver:blender".into(),
            risk: Risk::MutatingReversible,
            grant_offer: offer.then(|| GrantOffer {
                provider: "driver:blender".into(),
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
            }),
            escalation: None,
            pairing: None,
            remember: None,
            application: None,
            subject: None,
            shown: Default::default(),
        }
    }

    fn setup(timeout: Duration) -> (Arc<Recorder>, Arc<Presses>, Arc<Safety>, Arc<CardApprover>) {
        let surface = Arc::new(Recorder::default());
        let presses = Arc::new(Presses::default());
        let safety = Arc::new(Safety::default());
        let approver = Arc::new(CardApprover::with_timeout(
            surface.clone(),
            presses.clone(),
            safety.clone(),
            timeout,
        ));
        (surface, presses, safety, approver)
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn spawn(
        approver: &Arc<CardApprover>,
        approval: Approval,
        token: CancellationToken,
    ) -> tokio::task::JoinHandle<Result<ApprovalAnswer>> {
        let approver = approver.clone();
        tokio::spawn(async move { approver.approve(approval, token).await })
    }

    #[tokio::test]
    async fn questions_are_shown_one_at_a_time_in_arrival_order() {
        let (surface, presses, safety, approver) = setup(CARD_TIMEOUT);
        let first = spawn(
            &approver,
            approval("a.first", true),
            CancellationToken::new(),
        );
        settle().await;
        let second = spawn(
            &approver,
            approval("a.second", false),
            CancellationToken::new(),
        );
        settle().await;
        assert_eq!(safety.status().approvals_waiting, 2);
        // The session option is the second button when offered.
        presses.pressed(1, 1);
        assert_eq!(
            first.await.unwrap().unwrap(),
            ApprovalAnswer::Session(GrantScope::Command)
        );
        settle().await;
        presses.pressed(2, 0);
        assert_eq!(second.await.unwrap().unwrap(), ApprovalAnswer::Once);
        assert_eq!(safety.status().approvals_waiting, 0);
        assert_eq!(
            surface.lines(),
            vec![
                format!("show 1 Allow a.first? [{APPROVE_ONCE}|{APPROVE_SESSION}|{DECLINE}] +0"),
                "waiting 1 +1".to_owned(),
                "hide 1".to_owned(),
                format!("show 2 Allow a.second? [{APPROVE_ONCE}|{DECLINE}] +0"),
                "hide 2".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn first_run_waits_its_turn_and_returns_only_the_choice() {
        let (surface, presses, _, approver) = setup(CARD_TIMEOUT);
        let question = spawn(
            &approver,
            approval("a.first", false),
            CancellationToken::new(),
        );
        settle().await;
        let setup_card = {
            let approver = approver.clone();
            tokio::spawn(async move {
                approver
                    .first_run(
                        ProjectIntro {
                            id: "robot-game".into(),
                            name: "RobotGame".into(),
                            root: "C:\\Users\\user\\RobotGame".into(),
                            driver_apps: vec!["blender".into()],
                        },
                        CancellationToken::new(),
                    )
                    .await
            })
        };
        settle().await;
        presses.pressed(1, 1);
        assert_eq!(question.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        settle().await;
        presses.pressed(2, 0);
        assert_eq!(setup_card.await.unwrap().unwrap(), FirstRun::StartWorking);
        assert!(surface.lines().contains(&format!(
            "show 2 Let agents work in this folder? [{}|{}|{DECLINE}] +0",
            crate::project_card::START_WORKING,
            crate::project_card::SET_UP,
        )));
    }

    #[tokio::test]
    async fn set_up_tells_the_hook_which_project() {
        let (_, presses, _, approver) = setup(CARD_TIMEOUT);
        let told = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = told.clone();
        approver.on_set_up(Arc::new(move |project: &str| {
            record.lock().unwrap().push(project.to_owned());
        }));
        let ask = |id: &'static str| {
            let approver = approver.clone();
            tokio::spawn(async move {
                approver
                    .first_run(
                        ProjectIntro {
                            id: id.into(),
                            name: id.into(),
                            root: "C:\\Users\\user\\P".into(),
                            driver_apps: Vec::new(),
                        },
                        CancellationToken::new(),
                    )
                    .await
            })
        };
        let started = ask("started");
        settle().await;
        presses.pressed(1, 0);
        assert_eq!(started.await.unwrap().unwrap(), FirstRun::StartWorking);
        let set_up = ask("film");
        settle().await;
        presses.pressed(2, 1);
        assert_eq!(set_up.await.unwrap().unwrap(), FirstRun::SetUp);
        assert_eq!(*told.lock().unwrap(), vec!["film".to_owned()]);
    }

    #[tokio::test]
    async fn stop_declines_a_first_run_card() {
        let (_, _, safety, approver) = setup(CARD_TIMEOUT);
        let setup_card = {
            let approver = approver.clone();
            tokio::spawn(async move {
                approver
                    .first_run(
                        ProjectIntro {
                            id: "p".into(),
                            name: "P".into(),
                            root: "C:\\Users\\user\\P".into(),
                            driver_apps: Vec::new(),
                        },
                        CancellationToken::new(),
                    )
                    .await
            })
        };
        settle().await;
        safety.stop();
        assert_eq!(setup_card.await.unwrap().unwrap(), FirstRun::Declined);
    }

    #[tokio::test]
    async fn presses_for_another_card_and_unknown_buttons_never_approve() {
        let (_, presses, _, approver) = setup(CARD_TIMEOUT);
        let question = spawn(
            &approver,
            approval("a.one", false),
            CancellationToken::new(),
        );
        settle().await;
        presses.pressed(7, 0);
        settle().await;
        assert!(!question.is_finished());
        presses.pressed(1, 9);
        assert_eq!(question.await.unwrap().unwrap(), ApprovalAnswer::Declined);
    }

    #[tokio::test]
    async fn stop_declines_the_shown_and_the_queued_questions() {
        let (surface, _, safety, approver) = setup(CARD_TIMEOUT);
        let shown = spawn(
            &approver,
            approval("a.one", false),
            CancellationToken::new(),
        );
        settle().await;
        let queued = spawn(
            &approver,
            approval("a.two", false),
            CancellationToken::new(),
        );
        settle().await;
        safety.stop();
        assert_eq!(shown.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        assert_eq!(queued.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        assert!(
            !surface
                .lines()
                .iter()
                .any(|line| line.starts_with("show 2"))
        );
        assert_eq!(safety.status().approvals_waiting, 0);
    }

    #[tokio::test]
    async fn a_cancelled_queued_question_leaves_the_queue_without_a_card() {
        let (surface, presses, _, approver) = setup(CARD_TIMEOUT);
        let shown = spawn(
            &approver,
            approval("a.one", false),
            CancellationToken::new(),
        );
        settle().await;
        let token = CancellationToken::new();
        let queued = spawn(&approver, approval("a.two", false), token.clone());
        settle().await;
        token.cancel();
        assert_eq!(
            queued.await.unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
        presses.pressed(1, 1);
        assert_eq!(shown.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        let lines = surface.lines();
        assert!(lines.contains(&"waiting 1 +0".to_owned()));
        assert!(!lines.iter().any(|line| line.starts_with("show 2")));
    }

    #[tokio::test]
    async fn only_a_visible_card_is_recorded_as_shown() {
        let (_, _, safety, approver) = setup(CARD_TIMEOUT);
        let visible = approval("a.one", false);
        let visible_record = visible.shown.clone();
        let first = spawn(&approver, visible, CancellationToken::new());
        settle().await;
        assert_eq!(visible_record.surfaces(), vec!["window".to_owned()]);
        let queued = approval("a.two", false);
        let record = queued.shown.clone();
        let second = spawn(&approver, queued, CancellationToken::new());
        settle().await;
        assert!(record.surfaces().is_empty());
        safety.stop();
        let _ = (first.await, second.await);
        assert!(record.surfaces().is_empty());
    }

    #[tokio::test]
    async fn an_approved_desktop_action_waits_for_the_pause() {
        let (surface, presses, safety, approver) = setup(CARD_TIMEOUT);
        let spawn_one = |command: &str, token| spawn(&approver, approval(command, false), token);

        let typing = spawn_one("input.type", CancellationToken::new());
        settle().await;
        safety.set_paused(true);
        presses.pressed(1, 0);
        settle().await;
        assert!(!typing.is_finished());
        // The card is gone and the next question is not held up by the wait.
        assert_eq!(surface.lines().last().unwrap(), "hide 1");
        assert_eq!(safety.status().approvals_waiting, 0);
        let driver = spawn_one("driver.blender.light.set", CancellationToken::new());
        settle().await;
        presses.pressed(2, 0);
        assert_eq!(driver.await.unwrap().unwrap(), ApprovalAnswer::Once);
        assert!(!typing.is_finished());
        safety.set_paused(false);
        assert_eq!(typing.await.unwrap().unwrap(), ApprovalAnswer::Once);

        // Declining needs no wait; a stop or a cancellation ends one.
        safety.set_paused(true);
        let declined = spawn_one("pointer.click", CancellationToken::new());
        settle().await;
        presses.pressed(3, 1);
        assert_eq!(declined.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        let stopped = spawn_one("pointer.click", CancellationToken::new());
        settle().await;
        presses.pressed(4, 0);
        settle().await;
        safety.stop();
        assert_eq!(stopped.await.unwrap().unwrap(), ApprovalAnswer::Declined);
        let token = CancellationToken::new();
        let abandoned = spawn_one("pointer.click", token.clone());
        settle().await;
        presses.pressed(5, 0);
        settle().await;
        token.cancel();
        assert_eq!(
            abandoned.await.unwrap().unwrap_err().code,
            ErrorCode::Cancelled
        );
    }

    #[tokio::test]
    async fn an_unanswered_card_expires_and_hides() {
        let (surface, _, _, approver) = setup(Duration::from_millis(30));
        let error = approver
            .approve(approval("a.one", false), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ConsentRequired);
        assert_eq!(surface.lines().last().unwrap(), "hide 1");
    }

    #[test]
    fn card_text_explains_the_wait_and_the_session_terms() {
        let (heading, body) = card_question(&approval("driver.blender.light.set", true));
        assert_eq!(heading, "Allow driver.blender.light.set?");
        assert!(body.contains("up to 50 operations or 15 minutes"));
        assert!(body.contains("No answer within 5 minutes declines."));
    }
}
