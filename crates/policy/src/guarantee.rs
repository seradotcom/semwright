//! What Semwright can promise about an operation, shown beside every rule, card and policy row.
//!
//! A driver is not the same as a safe operation: a driver may accept typed operations without
//! an independent check of their effects. And Semwright governs only what passes through its
//! broker. The labels say both plainly.
use serde::{Deserialize, Serialize};

/// How much Semwright knows about an operation and its consequences, from most to least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Guarantee {
    /// Semwright checks concrete properties of the result.
    VerifiedEffect,
    /// Semwright knows and restricts the command and its parameters.
    TypedOperation,
    /// Semwright restricts the window and the interaction, and knows little about consequences.
    VisualInteraction,
    /// Semwright does not see the operation. The agent client or the operating system decides.
    OutsideSemwright,
}

/// Shown wherever permissions are set: denying something in Semwright does not stop an agent
/// that has its own terminal or file tools.
pub const INTEGRATED_NOTICE: &str = "Semwright governs only what goes through it. If the agent also has its own terminal or file tools, it can still use them: a deletion Semwright denies can happen there.";

impl Guarantee {
    /// The route an operation takes through the broker. `typed` is a driver's typed operation;
    /// `verified` means the broker checks the operation's result. Free-form input, generic UI
    /// automation, text recognition and clicks by position are visual interaction.
    pub fn for_route(typed: bool, verified: bool) -> Self {
        match (typed, verified) {
            (true, true) => Self::VerifiedEffect,
            (true, false) => Self::TypedOperation,
            (false, _) => Self::VisualInteraction,
        }
    }

    /// Short label, as on a card or a policy row.
    pub fn label(self) -> &'static str {
        match self {
            Self::VerifiedEffect => "Verified effect",
            Self::TypedOperation => "Typed operation",
            Self::VisualInteraction => "Visual interaction",
            Self::OutsideSemwright => "Outside Semwright",
        }
    }

    /// What the label promises, in one sentence.
    pub fn explanation(self) -> &'static str {
        match self {
            Self::VerifiedEffect => "Semwright checks concrete properties of the result.",
            Self::TypedOperation => {
                "Semwright knows and restricts the command and its parameters, but does not check the result."
            }
            Self::VisualInteraction => {
                "Semwright restricts the window and the interaction, but knows little about the consequences."
            }
            Self::OutsideSemwright => {
                "Semwright does not see this. It depends on the agent client or the operating system."
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_map_to_the_label_they_can_back() {
        assert_eq!(Guarantee::for_route(true, true), Guarantee::VerifiedEffect);
        assert_eq!(Guarantee::for_route(true, false), Guarantee::TypedOperation);
        // A check of the result does not make free-form input typed.
        assert_eq!(
            Guarantee::for_route(false, true),
            Guarantee::VisualInteraction
        );
    }

    #[test]
    fn no_label_claims_protection_outside_the_broker() {
        let text = Guarantee::OutsideSemwright.explanation();
        assert!(text.contains("does not see"));
        assert!(INTEGRATED_NOTICE.contains("can still"));
    }
}
