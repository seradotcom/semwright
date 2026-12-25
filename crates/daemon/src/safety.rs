//! Safety controls the person at the desktop holds over agent work: a stop that cancels and
//! revokes everything, and a pause that holds back desktop control while the person is using
//! the computer. Both are driven only by broker-owned desktop surfaces (tray, hotkey, real
//! keyboard and mouse input); nothing here is reachable over IPC or MCP.
use semwright_types::{Error, ErrorCode, Result, Risk};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How long after the person's last real keyboard or mouse input desktop control stays held.
pub const USER_QUIET_PERIOD: Duration = Duration::from_secs(3);

/// Commands that act through the shared keyboard, pointer or window manager, and so would
/// fight the person for the desktop. Driver and file operations keep running while paused.
const DESKTOP_COMMAND_FAMILIES: [&str; 4] = ["input.", "pointer.", "window.", "ui."];

/// Whether a request must wait while the person is using the computer or work is paused.
pub fn waits_for_person(command: &str, risk: Risk) -> bool {
    risk.mutates()
        && DESKTOP_COMMAND_FAMILIES
            .iter()
            .any(|family| command.starts_with(family))
}

/// What the desktop indicator shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status {
    /// The person paused agent desktop control from the tray.
    pub paused_by_person: bool,
    /// The person is using the keyboard or mouse right now.
    pub person_active: bool,
    /// Approval cards open or waiting.
    pub approvals_waiting: usize,
    /// Requests the broker is running.
    pub running: usize,
}

impl Status {
    /// Whether agent desktop control is being held back right now. The person's own typing
    /// only matters while there is agent work to hold back.
    pub fn holding(&self) -> bool {
        self.paused_by_person || (self.person_active && self.running > 0)
    }

    /// One line for the tray tooltip. Windows truncates tooltips at 127 characters.
    pub fn summary(&self) -> String {
        let state = if self.paused_by_person {
            "Paused"
        } else if self.holding() {
            "Waiting while you use the computer"
        } else if self.running > 0 {
            "Agent working"
        } else {
            "Idle"
        };
        match self.approvals_waiting {
            0 => format!("Semwright: {state}"),
            1 => format!("Semwright: {state}, 1 approval waiting"),
            count => format!("Semwright: {state}, {count} approvals waiting"),
        }
    }
}

type StopHook = Box<dyn Fn() + Send + Sync>;

struct State {
    paused_by_person: bool,
    last_person_input: Option<Instant>,
    approvals_waiting: usize,
    running: usize,
    /// Replaced on every stop, so everything waiting on the previous one ends.
    stop: CancellationToken,
}

pub struct Safety {
    state: Mutex<State>,
    status: watch::Sender<Status>,
    hooks: Mutex<Vec<StopHook>>,
    quiet: Duration,
}

impl Default for Safety {
    fn default() -> Self {
        Self::with_quiet_period(USER_QUIET_PERIOD)
    }
}

fn poisoned() -> Error {
    Error::new(ErrorCode::Internal, "Safety control lock poisoned")
}

/// Decrements a running or waiting count when the work it counts ends.
pub struct Counted {
    safety: Arc<Safety>,
    approval: bool,
}

impl Drop for Counted {
    fn drop(&mut self) {
        let approval = self.approval;
        self.safety.update(|state| {
            if approval {
                state.approvals_waiting = state.approvals_waiting.saturating_sub(1);
            } else {
                state.running = state.running.saturating_sub(1);
            }
        });
    }
}

impl Safety {
    pub fn with_quiet_period(quiet: Duration) -> Self {
        Self {
            state: Mutex::new(State {
                paused_by_person: false,
                last_person_input: None,
                approvals_waiting: 0,
                running: 0,
                stop: CancellationToken::new(),
            }),
            status: watch::channel(Status::default()).0,
            hooks: Mutex::new(Vec::new()),
            quiet,
        }
    }

    fn snapshot(&self, state: &State, now: Instant) -> Status {
        Status {
            paused_by_person: state.paused_by_person,
            person_active: state
                .last_person_input
                .is_some_and(|at| now.saturating_duration_since(at) < self.quiet),
            approvals_waiting: state.approvals_waiting,
            running: state.running,
        }
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        change(&mut state);
        let status = self.snapshot(&state, Instant::now());
        drop(state);
        self.status.send_if_modified(|current| {
            let changed = *current != status;
            *current = status;
            changed
        });
    }

    pub fn status(&self) -> Status {
        match self.state.lock() {
            Ok(state) => self.snapshot(&state, Instant::now()),
            Err(_) => Status {
                paused_by_person: true,
                ..Status::default()
            },
        }
    }

    /// Follow status changes, for the desktop indicator.
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// The person pressed a key or a mouse button. Only real hardware input counts; the
    /// desktop surface filters out synthetic input, including Semwright's own.
    pub fn person_input(self: &Arc<Self>) {
        let was_active = self.status().person_active;
        self.update(|state| state.last_person_input = Some(Instant::now()));
        if !was_active {
            // Clear the "using the computer" state on the indicator once the person stops.
            let safety = self.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    loop {
                        tokio::time::sleep(safety.quiet).await;
                        if !safety.status().person_active {
                            safety.update(|_| ());
                            break;
                        }
                    }
                });
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.update(|state| state.paused_by_person = paused);
    }

    pub fn toggle_paused(&self) {
        self.update(|state| state.paused_by_person = !state.paused_by_person);
    }

    /// Run `hook` on every stop. The server registers cancellation and revocation here.
    pub fn on_stop(&self, hook: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.push(Box::new(hook));
        }
    }

    /// Stop everything: decline every approval card, cancel every request, revoke every grant.
    /// A pause the person set stays set, so nothing restarts until they resume.
    pub fn stop(&self) {
        let previous = match self.state.lock() {
            Ok(mut state) => std::mem::replace(&mut state.stop, CancellationToken::new()),
            Err(_) => return,
        };
        previous.cancel();
        if let Ok(hooks) = self.hooks.lock() {
            for hook in hooks.iter() {
                hook();
            }
        }
        tracing::warn!("the person stopped all agent work from the desktop");
    }

    /// Cancelled by the next stop.
    pub fn stop_token(&self) -> CancellationToken {
        match self.state.lock() {
            Ok(state) => state.stop.clone(),
            Err(_) => {
                let token = CancellationToken::new();
                token.cancel();
                token
            }
        }
    }

    /// Count a running request until the returned guard drops.
    pub fn running(self: &Arc<Self>) -> Counted {
        self.update(|state| state.running += 1);
        Counted {
            safety: self.clone(),
            approval: false,
        }
    }

    /// Count an approval card, open or queued, until the returned guard drops.
    pub fn approval_waiting(self: &Arc<Self>) -> Counted {
        self.update(|state| state.approvals_waiting += 1);
        Counted {
            safety: self.clone(),
            approval: true,
        }
    }

    /// Wait until desktop control is allowed: not paused, and the person has been away from
    /// the keyboard and mouse for the quiet period. Requests wait instead of failing.
    pub async fn wait_until_clear(&self, cancellation: &CancellationToken) -> Result<()> {
        let mut changes = self.status.subscribe();
        let stop = self.stop_token();
        loop {
            let (paused_by_person, resume_at) = {
                let state = self.state.lock().map_err(|_| poisoned())?;
                let resume_at = state
                    .last_person_input
                    .map(|at| at + self.quiet)
                    .filter(|at| *at > Instant::now());
                (state.paused_by_person, resume_at)
            };
            if !paused_by_person && resume_at.is_none() {
                return Ok(());
            }
            let sleep = async {
                match resume_at {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(Error::new(ErrorCode::Cancelled, "Cancelled while paused"));
                }
                _ = stop.cancelled() => {
                    return Err(Error::new(ErrorCode::Cancelled, "Stopped by the person at the desktop"));
                }
                _ = changes.changed() => {}
                _ = sleep => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn only_mutating_desktop_commands_wait() {
        assert!(waits_for_person("input.type", Risk::MutatingReversible));
        assert!(waits_for_person("pointer.click", Risk::Mutating));
        assert!(waits_for_person("ui.invoke", Risk::Mutating));
        assert!(!waits_for_person("ui.snapshot", Risk::ReadOnly));
        assert!(!waits_for_person("window.list", Risk::ReadOnly));
        assert!(!waits_for_person(
            "driver.blender.object.move",
            Risk::MutatingReversible
        ));
        assert!(!waits_for_person("inputs.type", Risk::Mutating));
    }

    #[tokio::test]
    async fn person_input_holds_desktop_control_for_the_quiet_period() {
        let safety = Arc::new(Safety::with_quiet_period(Duration::from_millis(80)));
        let token = CancellationToken::new();
        safety.wait_until_clear(&token).await.unwrap();
        safety.person_input();
        assert!(safety.status().person_active);
        let started = Instant::now();
        safety.wait_until_clear(&token).await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(60));
        assert!(!safety.status().person_active);
    }

    #[tokio::test]
    async fn a_pause_holds_until_resumed() {
        let safety = Arc::new(Safety::default());
        safety.set_paused(true);
        let token = CancellationToken::new();
        let waiter = {
            let safety = safety.clone();
            let token = token.clone();
            tokio::spawn(async move { safety.wait_until_clear(&token).await })
        };
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!waiter.is_finished());
        safety.toggle_paused();
        waiter.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn stop_ends_paused_waits_runs_hooks_and_keeps_the_pause() {
        let safety = Arc::new(Safety::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        safety.on_stop(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        safety.set_paused(true);
        let token = CancellationToken::new();
        let waiter = {
            let safety = safety.clone();
            let token = token.clone();
            tokio::spawn(async move { safety.wait_until_clear(&token).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let old = safety.stop_token();
        safety.stop();
        assert!(old.is_cancelled());
        assert!(!safety.stop_token().is_cancelled());
        let error = waiter.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(safety.status().paused_by_person);
    }

    #[test]
    fn counts_follow_their_guards() {
        let safety = Arc::new(Safety::default());
        let running = safety.running();
        let first = safety.approval_waiting();
        let second = safety.approval_waiting();
        assert_eq!(safety.status().approvals_waiting, 2);
        assert_eq!(
            safety.status().summary(),
            "Semwright: Agent working, 2 approvals waiting"
        );
        drop((first, second, running));
        assert_eq!(safety.status(), Status::default());
        assert_eq!(safety.status().summary(), "Semwright: Idle");
    }
}
