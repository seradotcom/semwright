//! Drives a permissions surface from [`Editor`]: opens it when the owner asks, turns real
//! presses into actions, and redraws after each one. The surface proves each press was a
//! person's click; this module only checks that the press belongs to the content on screen.
use crate::permissions_view::{Editor, LineKind, PermissionsBackend, Screen};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// What a surface draws. Implemented by the Windows panel.
pub trait PanelSurface: Send + Sync {
    /// Replace the panel's content. Presses on it report `revision`.
    fn show(&self, revision: u64, screen: &Screen, activate: bool);
    fn close(&self);
}

/// What the person or the broker did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelEvent {
    /// The owner asked for the window.
    Open,
    /// Open the window on one project, without taking focus. Sent after the owner chose to
    /// set a new project up.
    Focus(String),
    /// A real press on the content shown with `revision`.
    Pressed {
        revision: u64,
        line: usize,
        button: usize,
    },
    /// The owner closed the window; unsaved edits are dropped.
    Closed,
    /// Reread the store and redraw, when open.
    Refresh,
}

/// How long after [`PanelEvent::Focus`] the store is read again, so a proposal the broker
/// writes right after the owner's choice appears.
const FOCUS_REFRESH: Duration = Duration::from_millis(300);

/// A handle to the running controller.
#[derive(Clone)]
pub struct PermissionsWindow {
    events: mpsc::UnboundedSender<PanelEvent>,
    backend: Arc<OnceLock<Arc<dyn PermissionsBackend>>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

struct Controller {
    surface: Arc<dyn PanelSurface>,
    backend: Arc<OnceLock<Arc<dyn PermissionsBackend>>>,
    events: mpsc::UnboundedSender<PanelEvent>,
    editor: Editor,
    revision: u64,
    shown: Option<Screen>,
    wanted: Option<String>,
}

fn unavailable() -> Screen {
    let mut screen = Screen {
        title: "Semwright permissions".into(),
        lines: Vec::new(),
    };
    screen.lines.push(crate::permissions_view::Line {
        text: "Project permissions are not available in this broker.".into(),
        kind: LineKind::Text,
        buttons: Vec::new(),
    });
    screen
}

impl Controller {
    fn draw(&mut self, screen: Screen, activate: bool) {
        self.revision += 1;
        self.surface.show(self.revision, &screen, activate);
        self.shown = Some(screen);
    }

    fn build(&mut self) -> Screen {
        let Some(backend) = self.backend.get().cloned() else {
            return unavailable();
        };
        let now = now();
        let mut screen = self.editor.screen(backend.as_ref(), now);
        if let Some(wanted) = self.wanted.clone()
            && let Some(index) = self.editor.projects.iter().position(|id| *id == wanted)
        {
            self.wanted = None;
            if index != self.editor.index {
                self.editor.index = index;
                self.editor.draft = None;
                screen = self.editor.screen(backend.as_ref(), now);
            }
        }
        screen
    }

    fn handle(&mut self, event: PanelEvent) {
        match event {
            PanelEvent::Open => {
                let screen = self.build();
                self.draw(screen, true);
            }
            PanelEvent::Focus(project) => {
                self.wanted = Some(project);
                let activate = false;
                let screen = self.build();
                self.draw(screen, activate);
                if self.wanted.is_some() {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(FOCUS_REFRESH).await;
                        let _ = events.send(PanelEvent::Refresh);
                    });
                }
            }
            PanelEvent::Refresh => {
                if self.shown.is_some() {
                    let screen = self.build();
                    self.draw(screen, false);
                }
            }
            PanelEvent::Pressed {
                revision,
                line,
                button,
            } => {
                if revision != self.revision {
                    return;
                }
                let Some(action) = self
                    .shown
                    .as_ref()
                    .and_then(|screen| screen.action(line, button))
                    .cloned()
                else {
                    return;
                };
                let Some(backend) = self.backend.get().cloned() else {
                    return;
                };
                let screen = self.editor.press(backend.as_ref(), &action, now());
                self.draw(screen, false);
            }
            PanelEvent::Closed => {
                self.shown = None;
                self.wanted = None;
                self.editor.draft = None;
                self.editor.message = None;
            }
        }
    }
}

impl PermissionsWindow {
    /// Start the controller on the current Tokio runtime.
    pub fn start(surface: Arc<dyn PanelSurface>) -> Self {
        let (events, mut receiver) = mpsc::unbounded_channel();
        let backend = Arc::new(OnceLock::new());
        let mut controller = Controller {
            surface,
            backend: backend.clone(),
            events: events.clone(),
            editor: Editor::default(),
            revision: 0,
            shown: None,
            wanted: None,
        };
        tokio::spawn(async move {
            while let Some(event) = receiver.recv().await {
                controller.handle(event);
            }
            controller.surface.close();
        });
        Self { events, backend }
    }

    /// Connect the broker once it exists. Later calls are ignored.
    pub fn attach(&self, backend: Arc<dyn PermissionsBackend>) {
        let _ = self.backend.set(backend);
    }

    pub fn send(&self, event: PanelEvent) {
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions_view::tests::StoreBackend;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Recorder {
        shown: Mutex<Vec<(u64, Screen, bool)>>,
    }

    impl PanelSurface for Recorder {
        fn show(&self, revision: u64, screen: &Screen, activate: bool) {
            self.shown
                .lock()
                .unwrap()
                .push((revision, screen.clone(), activate));
        }
        fn close(&self) {}
    }

    impl Recorder {
        fn last(&self) -> (u64, Screen, bool) {
            self.shown.lock().unwrap().last().cloned().unwrap()
        }
        fn count(&self) -> usize {
            self.shown.lock().unwrap().len()
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn find(screen: &Screen, label: &str) -> Option<(usize, usize)> {
        screen.lines.iter().enumerate().find_map(|(line, item)| {
            item.buttons
                .iter()
                .position(|button| button.label == label)
                .map(|button| (line, button))
        })
    }

    #[tokio::test]
    async fn opens_without_a_broker_and_explains() {
        let recorder = Arc::new(Recorder::default());
        let window = PermissionsWindow::start(recorder.clone());
        window.send(PanelEvent::Open);
        settle().await;
        let (_, screen, activate) = recorder.last();
        assert!(activate);
        assert!(screen.lines[0].text.contains("not available"));
    }

    #[tokio::test]
    async fn stale_presses_are_ignored_and_current_ones_apply() {
        let (backend, _dir) = StoreBackend::with_pending("robot-game");
        let recorder = Arc::new(Recorder::default());
        let window = PermissionsWindow::start(recorder.clone());
        window.attach(backend.clone());
        window.send(PanelEvent::Open);
        settle().await;
        let (revision, screen, _) = recorder.last();
        let (line, button) =
            find(&screen, "Confirm changes").expect("pending policy offers confirm");
        // A press on older content does nothing.
        window.send(PanelEvent::Pressed {
            revision: revision - 1,
            line,
            button,
        });
        settle().await;
        assert_eq!(recorder.count(), 1);
        assert!(backend.confirmed("robot-game").is_none());
        window.send(PanelEvent::Pressed {
            revision,
            line,
            button,
        });
        settle().await;
        assert_eq!(recorder.count(), 2);
        assert!(backend.confirmed("robot-game").is_some());
        let (_, screen, activate) = recorder.last();
        assert!(!activate);
        assert!(find(&screen, "Confirm changes").is_none());
    }

    #[tokio::test]
    async fn focus_selects_the_new_project_without_taking_focus() {
        let (backend, _dir) = StoreBackend::with_pending("robot-game");
        backend.add_confirmed("another");
        let recorder = Arc::new(Recorder::default());
        let window = PermissionsWindow::start(recorder.clone());
        window.attach(backend.clone());
        window.send(PanelEvent::Focus("robot-game".into()));
        settle().await;
        let (_, screen, activate) = recorder.last();
        assert!(!activate);
        assert!(find(&screen, "Confirm changes").is_some());
    }

    #[tokio::test]
    async fn closing_drops_the_screen_so_presses_stop() {
        let (backend, _dir) = StoreBackend::with_pending("robot-game");
        let recorder = Arc::new(Recorder::default());
        let window = PermissionsWindow::start(recorder.clone());
        window.attach(backend.clone());
        window.send(PanelEvent::Open);
        settle().await;
        let (revision, screen, _) = recorder.last();
        let (line, button) = find(&screen, "Confirm changes").unwrap();
        window.send(PanelEvent::Closed);
        window.send(PanelEvent::Pressed {
            revision,
            line,
            button,
        });
        settle().await;
        assert!(backend.confirmed("robot-game").is_none());
    }
}
