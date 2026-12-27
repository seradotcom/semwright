//! Approval questions as a card, movable with the mouse, that never takes focus.
//!
//! Questions wait in a first-come queue and the card shows one at a time, with how many more
//! are waiting. Like the approval window, the card belongs to the broker: no client or agent
//! can see or answer it, and only real mouse clicks press its buttons (the desktop surface
//! enforces that). The person's stop declines every question at once.
use crate::card_text::{CardText, approval_text, first_run_text};
use crate::project_card::{FIRST_RUN_BUTTONS, first_run_choice};
use crate::{
    approval_dialog::{RESUME, RESUME_HEADING, answer, buttons, choice_for_label},
    safety::Safety,
};
use async_trait::async_trait;
use semwright_core::project_policy::{FirstRun, ProjectIntro, ProjectSetup};
use semwright_core::{Approval, ApprovalAnswer, Approver};
use semwright_types::{Error, ErrorCode, Result};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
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
    fn show(&self, id: u64, text: &CardText, buttons: &[&'static str], waiting: usize);
    fn set_waiting(&self, id: u64, waiting: usize);
    fn hide(&self, id: u64);
}

/// Routes button presses from the surface to the question that is shown.
#[derive(Default)]
pub struct Presses {
    pending: Mutex<Option<(u64, oneshot::Sender<usize>)>>,
    /// The surface was lost, so nobody can press anything any more.
    closed: AtomicBool,
}

impl Presses {
    fn expect(&self, id: u64) -> oneshot::Receiver<usize> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            // Checked under the lock, so a question never waits on a surface that is gone.
            if !self.is_closed() {
                *pending = Some((id, sender));
            }
        }
        receiver
    }

    /// The surface was lost. The question it shows, and any later one, ends unanswered.
    pub fn close(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            self.closed.store(true, Ordering::Release);
            *pending = None;
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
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
        text: CardText,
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
        let text = CardText {
            expires_in: Some(self.timeout),
            ..text
        };
        if !self.presses.is_closed() {
            self.surface
                .show(id, &text, labels, self.queued.load(Ordering::Acquire));
            on_shown();
        }
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(cancelled()),
            _ = stop.cancelled() => Ok(Ended::Stopped),
            _ = tokio::time::sleep(self.timeout) => Err(Error::new(
                ErrorCode::ConsentRequired,
                "Approval expired before dispatch",
            )),
            index = pressed => match index {
                Ok(index) => Ok(match labels.get(index) {
                    Some(label) => Ended::Pressed(label),
                    None => Ended::Stopped,
                }),
                Err(_) => Err(Error::unavailable("The approval card closed before an answer")),
            },
        };
        drop((shown, permit, counted));
        outcome
    }
}

/// Button that keeps a pause.
pub const STAY_PAUSED: &str = "Stay paused";

impl CardApprover {
    /// Ask whether to end the person's pause, and end it only when they press the button. For
    /// surfaces whose menu any program can use: its "Resume" item then only opens this card.
    pub async fn ask_to_resume(&self) -> Result<()> {
        if !self.safety.status().paused_by_person {
            return Ok(());
        }
        let text = CardText {
            heading: RESUME_HEADING.into(),
            lead: "It can use your windows, mouse and keyboard again, within its permissions."
                .into(),
            usual: true,
            ..CardText::default()
        };
        let stop = self.safety.stop_token();
        let ended = self
            .ask(
                text,
                &[RESUME, STAY_PAUSED],
                &CancellationToken::new(),
                &stop,
                || {},
            )
            .await?;
        if matches!(ended, Ended::Pressed(RESUME)) {
            self.safety.set_paused(false);
        }
        Ok(())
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
        let text = approval_text(&approval, &labels);
        // Recorded in the operation's audit record: the card is on screen, not just queued.
        let ended = self
            .ask(text, &labels, &cancellation, &stop, || {
                approval.shown.mark("window")
            })
            .await?;
        let answer = match ended {
            Ended::Pressed(label) => answer(choice_for_label(label), &approval),
            Ended::Stopped => ApprovalAnswer::Declined,
        };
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
        let text = first_run_text(&intro);
        let ended = self
            .ask(text, &FIRST_RUN_BUTTONS, &cancellation, &stop, || {})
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

/// What the status icon shows: one of the surface's icons for idle, working, waiting and paused.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn indicator<I>(status: &crate::safety::Status, [idle, working, waiting, paused]: [I; 4]) -> I {
    if status.approvals_waiting > 0 {
        waiting
    } else if status.holding() {
        paused
    } else if status.running > 0 {
        working
    } else {
        idle
    }
}

/// The Linux surface: card, status icon, stop shortcut and, where the desktop reports it, whether
/// a person is using the computer. `docs/approval-surface.md` says what each desktop offers.
#[cfg(target_os = "linux")]
pub mod linux {
    use super::*;
    use crate::approval_dialog::DesktopDialog;
    use semwright_approval_surface::{CardContent, ClickProof, Desktop, DesktopEvent, Indicator};
    use std::sync::{OnceLock, Weak};
    use std::{fs, io, path::Path, path::PathBuf};

    struct LinuxCard(Desktop);

    impl CardSurface for LinuxCard {
        fn show(&self, id: u64, text: &CardText, buttons: &[&'static str], waiting: usize) {
            let content = CardContent {
                heading: text.heading.clone(),
                lead: text.lead.clone(),
                warning: text.warning.map(Into::into),
                notes: text.notes.clone(),
                details: text.details.clone(),
                details_open: text.details_open,
                program: text.program.clone(),
                executable: text.executable.clone(),
                buttons: buttons.iter().map(|label| (*label).to_owned()).collect(),
                primary: text.usual.then_some(0),
                // Every question's last button is the one that says no.
                decline: buttons.len().checked_sub(1),
                expires_in: text.expires_in,
            };
            self.0.show_card(id, content, waiting);
        }
        fn set_waiting(&self, id: u64, waiting: usize) {
            self.0.set_waiting(id, waiting);
        }
        fn hide(&self, id: u64) {
            self.0.hide_card(id);
        }
    }

    /// The card, and the system's own window for questions asked after the display was lost.
    struct WithFallback {
        card: Arc<CardApprover>,
        presses: Arc<Presses>,
    }

    #[async_trait]
    impl Approver for WithFallback {
        async fn approve(
            &self,
            approval: Approval,
            cancellation: CancellationToken,
        ) -> Result<ApprovalAnswer> {
            if !self.presses.is_closed() {
                return self.card.approve(approval, cancellation).await;
            }
            DesktopDialog::validate()?;
            DesktopDialog.approve(approval, cancellation).await
        }
    }

    /// End the person's pause from the system's own window, once the card is gone.
    async fn resume_without_card(safety: &Safety) -> Result<()> {
        if !safety.status().paused_by_person {
            return Ok(());
        }
        DesktopDialog::validate()?;
        if DesktopDialog::ask_to_resume(&safety.stop_token()).await? {
            safety.set_paused(false);
        }
        Ok(())
    }

    /// How often to check that the person still has a way to stop.
    const CONTROLS_INTERVAL: Duration = Duration::from_secs(30);

    /// The name Semwright's `.desktop` file has to have; the surface introduces itself with it.
    const APPLICATION_FILE: &str = "io.github.seradotcom.Semwright.desktop";

    /// Start the desktop surface and wire it to the safety controls. Must run inside the
    /// broker's Tokio runtime.
    pub fn start(safety: Arc<Safety>) -> Result<Arc<dyn Approver>> {
        // First, because the desktop looks for it once, when the surface connects.
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && let Some(folder) = applications_folder()
            && let Err(error) = std::env::current_exe()
                .and_then(|program| introduce(&folder.join(APPLICATION_FILE), &program))
        {
            tracing::warn!(%error, "could not register with the desktop; it may refuse the stop shortcut");
        }
        let presses = Arc::new(Presses::default());
        let runtime = tokio::runtime::Handle::current();
        let card: Arc<OnceLock<Weak<CardApprover>>> = Arc::new(OnceLock::new());
        let events = {
            let presses = presses.clone();
            let safety = safety.clone();
            let card = card.clone();
            let asking = Arc::new(AtomicBool::new(false));
            move |event| {
                let _entered = runtime.enter();
                match event {
                    DesktopEvent::Pressed { card, button } => presses.pressed(card, button),
                    DesktopEvent::Stop => safety.stop(),
                    DesktopEvent::Pause => safety.set_paused(true),
                    // Any program in the session can choose this item, so a card asks first.
                    DesktopEvent::Resume => {
                        if let Some(card) = card.get().and_then(Weak::upgrade)
                            && !asking.swap(true, Ordering::AcqRel)
                        {
                            let asking = asking.clone();
                            let (presses, safety) = (presses.clone(), safety.clone());
                            tokio::spawn(async move {
                                let asked = if presses.is_closed() {
                                    resume_without_card(&safety).await
                                } else {
                                    card.ask_to_resume().await
                                };
                                if let Err(error) = asked {
                                    tracing::info!(%error, "the agent stays paused");
                                }
                                asking.store(false, Ordering::Release);
                            });
                        }
                    }
                    DesktopEvent::PersonInput => safety.person_input(),
                    DesktopEvent::Closed => {
                        tracing::warn!(
                            "the display was lost: approvals use the simple window, and agents no longer wait while a person uses the computer; restart the broker to have the card again"
                        );
                        presses.close();
                    }
                }
            }
        };
        let surface = Arc::new(LinuxCard(Desktop::start(events)?));
        if surface.0.click_proof() == ClickProof::None {
            tracing::info!(
                "this desktop does not say which program made a click; another program that controls the pointer could answer a card"
            );
        }
        let own_input = Arc::downgrade(&surface);
        safety.on_own_input(move |active| {
            if let Some(surface) = own_input.upgrade() {
                surface.0.own_input(active);
            }
        });
        let mut status = safety.watch();
        let shown = surface.clone();
        tokio::spawn(async move {
            loop {
                let current = *status.borrow_and_update();
                let icons = [
                    Indicator::Idle,
                    Indicator::Working,
                    Indicator::Waiting,
                    Indicator::Paused,
                ];
                shown.0.set_status(
                    &current.summary(),
                    indicator(&current, icons),
                    current.paused_by_person,
                );
                if status.changed().await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(keep_controls(Arc::downgrade(&surface)));
        let approver = Arc::new(CardApprover::new(surface, presses.clone(), safety));
        let _ = card.set(Arc::downgrade(&approver));
        Ok(Arc::new(WithFallback {
            card: approver,
            presses,
        }))
    }

    /// Ask a Wayland desktop for the stop shortcut, again if it ends one the person had accepted,
    /// and say so in the log when there is neither a shortcut nor a status icon to stop with.
    async fn keep_controls(surface: Weak<LinuxCard>) {
        let mut had_shortcut = true;
        // The first look comes before the desktop has had time to answer.
        let mut looks = 0u32;
        let mut warned = false;
        while let Some(surface) = surface.upgrade() {
            let has_shortcut = surface.0.shortcut_registered();
            if had_shortcut && !has_shortcut {
                surface.0.request_shortcut();
            }
            had_shortcut = has_shortcut;
            looks = looks.saturating_add(1);
            let none = !has_shortcut && !surface.0.status_icon_placed();
            if looks >= 2 && none && !warned {
                tracing::warn!(
                    "this desktop gives Semwright neither a stop shortcut nor a status icon; see docs/approval-surface.md"
                );
            }
            warned = none && looks >= 2;
            drop(surface);
            tokio::time::sleep(CONTROLS_INTERVAL).await;
        }
    }

    fn applications_folder() -> Option<PathBuf> {
        let absolute = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        absolute("XDG_DATA_HOME")
            .or_else(|| Some(absolute("HOME")?.join(".local/share")))
            .map(|data| data.join("applications"))
    }

    /// Write the entry that tells the desktop who Semwright is. It stays out of the menus, and
    /// the desktop ignores it once the program is gone.
    fn introduce(file: &Path, program: &Path) -> io::Result<()> {
        let program = program
            .to_str()
            .filter(|path| !path.contains(|c: char| c.is_control() || "\"\\`$%".contains(c)))
            .ok_or_else(|| io::Error::other("the program's path cannot be written in it"))?;
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Semwright\nComment=Approval card and stop shortcut\nExec=\"{program}\"\nTryExec={program}\nNoDisplay=true\n"
        );
        if fs::read_to_string(file).is_ok_and(|current| current == entry) {
            return Ok(());
        }
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Replaced whole, never written through a link.
        let new = file.with_extension(format!("new-{}", std::process::id()));
        fs::write(&new, entry)?;
        fs::rename(&new, file).inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_desktop_entry_follows_the_program() {
            let folder = tempfile::tempdir().unwrap();
            let file = folder.path().join("applications").join(APPLICATION_FILE);
            introduce(&file, Path::new("/opt/one/semwrightd")).unwrap();
            introduce(&file, Path::new("/opt/two words/semwrightd")).unwrap();
            let entry = fs::read_to_string(&file).unwrap();
            assert!(entry.contains("\nExec=\"/opt/two words/semwrightd\"\n"));
            assert!(entry.contains("\nNoDisplay=true\n"));
            assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
            for unsafe_path in ["/opt/a\nExec=b", "/opt/$(b)", "/opt/%f"] {
                assert!(introduce(&file, Path::new(unsafe_path)).is_err());
            }
        }
    }
}

/// The Windows surface: card, tray indicator, stop shortcut and real-input detection.
#[cfg(target_os = "windows")]
pub mod windows {
    use super::*;
    use crate::permissions_view::{LineKind, Press, Screen};
    use crate::permissions_window::{PanelEvent, PanelSurface, PermissionsWindow};
    use semwright_platform_services::{
        CardContent, DesktopEvent, DesktopSurface, Indicator, PanelButton, PanelLine, PanelPage,
        PanelPress, PanelStyle,
    };
    use std::sync::OnceLock;

    pub struct WindowsCard(DesktopSurface);

    impl CardSurface for WindowsCard {
        fn show(&self, id: u64, text: &CardText, buttons: &[&'static str], waiting: usize) {
            let content = CardContent {
                heading: text.heading.clone(),
                lead: text.lead.clone(),
                warning: text.warning.map(Into::into),
                notes: text.notes.clone(),
                details: text.details.clone(),
                details_open: text.details_open,
                program: text.program.clone(),
                executable: text.executable.clone(),
                buttons: buttons.iter().map(|label| (*label).to_owned()).collect(),
                primary: text.usual.then_some(0),
                expires_in: text.expires_in,
            };
            self.0.show_card(id, content, waiting);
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
                        LineKind::Title => PanelStyle::Title,
                        LineKind::Heading => PanelStyle::Heading,
                        LineKind::Text => PanelStyle::Text,
                        LineKind::Note => PanelStyle::Note,
                        LineKind::Row => PanelStyle::Row,
                        LineKind::Bar => PanelStyle::Bar,
                        LineKind::BarNote => PanelStyle::BarNote,
                    },
                    text: line.text.clone(),
                    detail: line.detail.clone(),
                    press: match line.press {
                        Press::Buttons => PanelPress::Buttons,
                        Press::Primary => PanelPress::Primary,
                        Press::Choices => PanelPress::Choices,
                        Press::Switch => PanelPress::Switch,
                    },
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
            let page = PanelPage {
                key: screen.page.clone(),
                title: screen.title.clone(),
                lines,
            };
            self.0.0.show_panel(revision, page, activate);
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
                let icons = [
                    Indicator::Idle,
                    Indicator::Working,
                    Indicator::Waiting,
                    Indicator::Paused,
                ];
                indicator_surface.0.set_status(
                    &current.summary(),
                    indicator(&current, icons),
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
        fn show(&self, id: u64, text: &CardText, buttons: &[&'static str], waiting: usize) {
            self.log.lock().unwrap().push(format!(
                "show {id} {} [{}] +{waiting}",
                text.heading,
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
            subject: None,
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
    async fn only_the_resume_button_ends_a_pause() {
        let (surface, presses, safety, approver) = setup(CARD_TIMEOUT);
        // Without a pause there is nothing to ask.
        approver.ask_to_resume().await.unwrap();
        assert!(surface.lines().is_empty());
        safety.set_paused(true);
        for (card, button, paused) in [(1, 1, true), (2, 0, false)] {
            let asked = {
                let approver = approver.clone();
                tokio::spawn(async move { approver.ask_to_resume().await })
            };
            settle().await;
            assert!(safety.status().paused_by_person);
            presses.pressed(card, button);
            asked.await.unwrap().unwrap();
            assert_eq!(safety.status().paused_by_person, paused);
        }
    }

    #[tokio::test]
    async fn a_lost_surface_ends_every_question_without_an_answer() {
        let (surface, presses, _, approver) = setup(CARD_TIMEOUT);
        let ask = |command| {
            spawn(
                &approver,
                approval(command, false),
                CancellationToken::new(),
            )
        };
        let (shown, queued) = (ask("a.one"), ask("a.two"));
        settle().await;
        presses.close();
        for question in [shown, queued, ask("a.three")] {
            assert_eq!(
                question.await.unwrap().unwrap_err().code,
                ErrorCode::Unavailable
            );
        }
        let lines = surface.lines();
        assert_eq!(
            lines.iter().filter(|line| line.starts_with("show")).count(),
            1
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
    fn card_text_explains_the_session_terms() {
        let approval = approval("driver.blender.light.set", true);
        let text = approval_text(&approval, &buttons(&approval));
        assert_eq!(text.heading, "Allow driver.blender.light.set?");
        assert_eq!(text.program.as_deref(), Some("Blender"));
        assert!(text.notes.is_empty());
        assert!(text.details.contains("up to 50 operations or 15 minutes"));
    }
}
