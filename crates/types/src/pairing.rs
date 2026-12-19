//! A request from an in-application plugin or add-on to connect to its driver.
//!
//! The driver never hands the request to an agent. The broker asks the person at the desktop,
//! shows the same comparison code the plugin displays, and answers yes or no. On a yes the broker
//! also issues a device token: the plugin keeps it and presents it on later requests, so the
//! broker can recognise a plugin the person already approved, even after a restart, without
//! asking again. The token travels only between broker, driver and plugin, never to an agent.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

/// Digits in a comparison code.
pub const COMPARISON_CODE_DIGITS: usize = 6;

/// A bearer credential for one remembered plugin: 32 random bytes as lowercase hex. Its value is
/// never printed in logs or debug output.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceToken(String);

impl DeviceToken {
    pub fn new(hex: String) -> Result<Self> {
        let token = Self(hex);
        token.validate()?;
        Ok(token)
    }
    pub fn validate(&self) -> Result<()> {
        if self.0.len() == 64
            && self
                .0
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            Ok(())
        } else {
            Err(Error::invalid("Device token is malformed"))
        }
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for DeviceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceToken(..)")
    }
}

/// The broker's answer to one pairing request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingAnswer {
    pub approved: bool,
    /// Present on approval: the token the plugin keeps to be recognised next time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_token: Option<DeviceToken>,
}

impl PairingAnswer {
    pub fn declined() -> Self {
        Self {
            approved: false,
            device_token: None,
        }
    }
    pub fn validate(&self) -> Result<()> {
        match (&self.device_token, self.approved) {
            (Some(token), true) => token.validate(),
            (None, _) => Ok(()),
            (Some(_), false) => Err(Error::invalid("A declined pairing carries no token")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingPrompt {
    /// Driver-chosen identifier, echoed in the decision.
    pub id: String,
    /// What is asking to connect, for example "Figma plugin".
    pub client: String,
    /// What the client is working on, for example a file name. Reported by the client: untrusted.
    #[serde(default)]
    pub detail: String,
    /// Six digits that the connecting client also shows, so the person can tell this request
    /// apart from one made by another local program.
    pub comparison_code: String,
    /// The token the plugin received when the person approved it before, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remembered: Option<DeviceToken>,
}

impl PairingPrompt {
    pub fn validate(&self) -> Result<()> {
        let id_ok = !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        let client_ok = !self.client.is_empty()
            && self.client.len() <= 64
            && !self.client.chars().any(char::is_control);
        let detail_ok = self.detail.len() <= 256;
        let code_ok = self.comparison_code.len() == COMPARISON_CODE_DIGITS
            && self.comparison_code.bytes().all(|b| b.is_ascii_digit());
        let remembered_ok = self
            .remembered
            .as_ref()
            .is_none_or(|token| token.validate().is_ok());
        if id_ok && client_ok && detail_ok && code_ok && remembered_ok {
            Ok(())
        } else {
            Err(Error::invalid(
                "Pairing request exceeds its bounded contract",
            ))
        }
    }

    /// The code as people read it aloud: "482 913".
    pub fn spaced_code(&self) -> String {
        let (head, tail) = self
            .comparison_code
            .split_at(self.comparison_code.len().min(3));
        format!("{head} {tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt() -> PairingPrompt {
        PairingPrompt {
            id: "0123456789abcdef".into(),
            client: "Figma plugin".into(),
            detail: "Motionwright".into(),
            comparison_code: "482913".into(),
            remembered: None,
        }
    }

    #[test]
    fn a_bounded_prompt_validates_and_reads_in_two_groups() {
        prompt().validate().unwrap();
        assert_eq!(prompt().spaced_code(), "482 913");
    }

    #[test]
    fn device_tokens_are_bounded_and_never_printed() {
        let token = DeviceToken::new("ab".repeat(32)).unwrap();
        assert_eq!(format!("{token:?}"), "DeviceToken(..)");
        assert!(DeviceToken::new("AB".repeat(32)).is_err());
        assert!(DeviceToken::new("ab".repeat(31)).is_err());
        let mut remembered = prompt();
        remembered.remembered = Some(token.clone());
        remembered.validate().unwrap();
        assert!(!format!("{remembered:?}").contains(&"ab".repeat(32)));
        assert!(
            PairingAnswer {
                approved: false,
                device_token: Some(token)
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn malformed_prompts_are_refused() {
        let cases: [fn(&mut PairingPrompt); 6] = [
            |p| p.id.clear(),
            |p| p.id = "../x".into(),
            |p| p.client = "Figma\nApprove".into(),
            |p| p.detail = "x".repeat(257),
            |p| p.comparison_code = "48291".into(),
            |p| p.comparison_code = "48291a".into(),
        ];
        for mutate in cases {
            let mut candidate = prompt();
            mutate(&mut candidate);
            assert!(candidate.validate().is_err(), "{candidate:?}");
        }
    }
}
