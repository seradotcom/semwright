//! Telling Semwright's own keyboard and mouse input from a person's, on systems that report that
//! the computer is in use without saying by whom.
use std::time::{Duration, Instant};

/// Activity this soon after Semwright's own input is not taken for a person's.
const WINDOW: Duration = Duration::from_millis(600);

#[derive(Default)]
pub(crate) struct OwnInput {
    active: bool,
    last: Option<Instant>,
}

impl OwnInput {
    pub fn set(&mut self, active: bool) {
        self.active = active;
        self.last = Some(Instant::now());
    }

    /// Whether activity noticed now may be Semwright's own.
    pub fn recent(&self) -> bool {
        self.active || self.last.is_some_and(|at| at.elapsed() < WINDOW)
    }
}
