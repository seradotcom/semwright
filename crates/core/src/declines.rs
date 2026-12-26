//! When the owner keeps saying no, stop asking for a while.
//!
//! A session that opens one question after another can wear its owner out until something gets
//! approved, and while a question is open nothing else can change. So after a few refusals in a
//! row, the questions of that session rest, and longer each time. What needs no question goes on
//! as before, and so do the questions of the other sessions. One approval starts the count again.
use semwright_types::{Error, ErrorCode, Result};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// Refusals in a row that are still followed by another question.
const PATIENCE: u32 = 3;
const FIRST_REST: Duration = Duration::from_secs(60);
const LONGEST_REST: Duration = Duration::from_secs(30 * 60);

#[derive(Debug)]
struct Refused {
    in_a_row: u32,
    until: Option<Instant>,
}

#[derive(Debug, Default)]
pub(super) struct Declines(BTreeMap<String, Refused>);

impl Declines {
    /// Whether the owner can be asked about something `session` wants to do.
    pub(super) fn may_ask(&self, session: &str, now: Instant) -> Result<()> {
        let Some((refused, until)) = self
            .0
            .get(session)
            .and_then(|refused| Some((refused, refused.until?)))
            .filter(|(_, until)| *until > now)
        else {
            return Ok(());
        };
        let left = until.duration_since(now).as_secs() + 1;
        Err(Error::new(
            ErrorCode::PolicyDenied,
            format!(
                "The owner was not asked and nothing was changed: they said no to the last {} questions of this session, so it can ask again in {left} seconds. Tell them what you need, or go on with work that needs no approval",
                refused.in_a_row
            ),
        ))
    }

    /// The owner said no. Returns how long the questions of `session` rest, if they do.
    pub(super) fn declined(&mut self, session: &str, now: Instant) -> Option<Duration> {
        let refused = self.0.entry(session.to_owned()).or_insert(Refused {
            in_a_row: 0,
            until: None,
        });
        refused.in_a_row = refused.in_a_row.saturating_add(1);
        let rests = refused.in_a_row.checked_sub(PATIENCE)?;
        let rest = FIRST_REST
            .saturating_mul(2u32.saturating_pow(rests))
            .min(LONGEST_REST);
        refused.until = Some(now + rest);
        Some(rest)
    }

    pub(super) fn approved(&mut self, session: &str) {
        self.0.remove(session);
    }

    pub(super) fn revoke_session(&mut self, session: &str) {
        self.0.remove(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_rest_longer_after_every_refusal() {
        let mut declines = Declines::default();
        let mut now = Instant::now();
        for _ in 0..2 {
            assert_eq!(declines.declined("s", now), None);
            assert!(declines.may_ask("s", now).is_ok());
        }
        for minutes in [1, 2, 4, 8, 16, 30, 30] {
            let rest = Duration::from_secs(minutes * 60);
            assert_eq!(declines.declined("s", now), Some(rest));
            let refusal = declines
                .may_ask("s", now + rest - Duration::from_secs(1))
                .unwrap_err();
            assert_eq!(refusal.code, ErrorCode::PolicyDenied);
            assert!(refusal.outcome_known);
            assert!(declines.may_ask("other", now).is_ok());
            now += rest;
            assert!(declines.may_ask("s", now).is_ok());
        }
    }

    #[test]
    fn an_approval_starts_again() {
        let mut declines = Declines::default();
        let now = Instant::now();
        for _ in 0..5 {
            for _ in 0..2 {
                assert_eq!(declines.declined("s", now), None);
            }
            declines.approved("s");
        }
        assert!(declines.may_ask("s", now).is_ok());
        for _ in 0..3 {
            declines.declined("s", now);
        }
        assert!(declines.may_ask("s", now).is_err());
        declines.revoke_session("s");
        assert!(declines.0.is_empty());
    }
}
