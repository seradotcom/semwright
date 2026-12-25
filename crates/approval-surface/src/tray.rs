//! What the status icon says, on every system: the icon, its text and its menu.
use crate::Indicator;

/// What the caller last reported.
#[derive(Clone)]
pub(crate) struct Status {
    pub summary: String,
    pub indicator: Indicator,
    pub paused: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            summary: "Semwright".into(),
            indicator: Indicator::Idle,
            paused: false,
        }
    }
}

/// The label of the item that pauses or resumes.
pub(crate) fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Resume agent"
    } else {
        "Pause agent"
    }
}

pub(crate) const STOP_LABEL: &str = "Stop all agent work";
