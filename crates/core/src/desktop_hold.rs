//! Holding desktop control back while the person needs the desktop.
//!
//! The host decides when that is (the person paused the agent, or is using the keyboard or
//! mouse); the broker applies it to every operation that would act through the shared
//! keyboard, pointer or windows, including the steps of recipes and workflows.
use async_trait::async_trait;
use semwright_types::{Result, Risk};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The host's say on whether agents may control the desktop right now.
#[async_trait]
pub trait DesktopHold: Send + Sync {
    /// Whether desktop control is allowed at this moment.
    fn clear(&self) -> bool;
    /// Wait until desktop control is allowed. Ends with an error when `cancellation` fires or
    /// the person stops all agent work.
    async fn wait_until_clear(&self, cancellation: &CancellationToken) -> Result<()>;
    /// An agent's own keyboard or pointer input starts, or ended. Some desktops report that the
    /// computer is in use without saying by whom, and the host must not take this for the person.
    fn own_input(&self, _active: bool) {}
}

/// Reports an agent's own input for as long as this value lives.
pub(crate) struct OwnInput(Arc<dyn DesktopHold>);

impl OwnInput {
    pub fn begin(hold: &Arc<dyn DesktopHold>) -> Self {
        hold.own_input(true);
        Self(hold.clone())
    }
}

impl Drop for OwnInput {
    fn drop(&mut self) {
        self.0.own_input(false);
    }
}

/// Commands that act through the shared keyboard, pointer or window manager, and so would
/// fight the person for the desktop. Driver and file operations keep running while held.
const DESKTOP_COMMAND_FAMILIES: [&str; 4] = ["input.", "pointer.", "window.", "ui."];

/// Whether an operation must wait while the person is using the computer or work is paused.
pub fn waits_for_person(command: &str, risk: Risk) -> bool {
    risk.mutates()
        && DESKTOP_COMMAND_FAMILIES
            .iter()
            .any(|family| command.starts_with(family))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
