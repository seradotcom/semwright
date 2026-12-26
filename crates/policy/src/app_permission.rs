//! One answer for working in one running application.
//!
//! The owner answers a single question, "let it work in this application?", instead of one per
//! step. The permission is pinned to one run of the program, lives in broker memory for one
//! session, and reaches only typed operations on that program: looking at it, acting on its
//! named controls and typing into them. It never reaches the operations listed in
//! [`crate::grants::control_caution`], web content, programs that host other programs, raw
//! input, or handing an image of the window to the client.
use crate::grants::{WINDOW_CAPTURE, WINDOW_READ_ELEMENTS, is_ui_action};
use semwright_types::unique_id;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The owner is told that the permission lasts until the application closes or the session
/// ends. This only bounds a session nobody closed.
pub const APP_PERMISSION_SECONDS: u64 = 28_800;
const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_ACTIVE: usize = 64;

/// What the owner lets a session do in one application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ApprovedAccess {
    /// Read its windows, controls and text.
    Look,
    /// Look, act on its named controls and type into them.
    Work,
}

/// The access an operation needs, when an application permission may cover it at all.
/// `discloses` marks a capture that hands the image over, which is approved on its own.
pub fn app_access(command: &str, discloses: bool) -> Option<ApprovedAccess> {
    match command {
        "ui.snapshot" | "ui.find" | "ui.inspect" | "ui.get_value" | "ui.read_text"
        | WINDOW_READ_ELEMENTS => Some(ApprovedAccess::Look),
        WINDOW_CAPTURE if !discloses => Some(ApprovedAccess::Look),
        "ui.set_text" => Some(ApprovedAccess::Work),
        command if is_ui_action(command) => Some(ApprovedAccess::Work),
        _ => None,
    }
}

/// One operation as the broker resolved it.
#[derive(Debug, Clone, Copy)]
pub struct AppRequest<'a> {
    pub session: &'a str,
    /// One run of the program: backend, process id and start time.
    pub process: &'a str,
    pub needs: ApprovedAccess,
    /// Why this operation is asked about on its own even under a permission.
    pub caution: Option<&'static str>,
}

/// What the owner is offered with a question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppOffer {
    /// What the operation being asked about needs. Answering [`ApprovedAccess::Look`] to one that
    /// needs [`ApprovedAccess::Work`] keeps the permission to look and refuses the operation.
    pub needs: ApprovedAccess,
    /// The program runs what is typed or opened in it, so typing and pressing a control there
    /// still ask.
    pub typing_asks: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAuthorization {
    Covered(String),
    /// The owner answered that the session may only look at this application.
    LookOnly,
    Escalated {
        permission: String,
        reason: &'static str,
        ended: bool,
    },
    NotCovered,
}

struct Permission {
    id: String,
    session: String,
    process: String,
    access: ApprovedAccess,
    expires: Instant,
    changes: VecDeque<Instant>,
    failures: u32,
}

#[derive(Default)]
pub(crate) struct AppPermissions {
    held: Vec<Permission>,
}
impl AppPermissions {
    pub(crate) fn authorize(
        &mut self,
        request: &AppRequest<'_>,
        per_minute: u32,
        now: Instant,
    ) -> AppAuthorization {
        self.held.retain(|held| held.expires > now);
        let Some(index) = self
            .held
            .iter()
            .position(|held| held.session == request.session && held.process == request.process)
        else {
            return AppAuthorization::NotCovered;
        };
        let held = &mut self.held[index];
        if request.needs > held.access {
            return AppAuthorization::LookOnly;
        }
        if let Some(reason) = request.caution {
            return AppAuthorization::Escalated {
                permission: held.id.clone(),
                reason,
                ended: false,
            };
        }
        if request.needs == ApprovedAccess::Work {
            while held
                .changes
                .front()
                .is_some_and(|at| now.duration_since(*at) >= RATE_WINDOW)
            {
                held.changes.pop_front();
            }
            if held.changes.len() >= per_minute as usize {
                return AppAuthorization::Escalated {
                    permission: self.held.remove(index).id,
                    reason: "operation rate exceeded",
                    ended: true,
                };
            }
            held.changes.push_back(now);
        }
        AppAuthorization::Covered(held.id.clone())
    }
    /// Keep the owner's answer. It replaces an earlier one for the same run of the program.
    pub(crate) fn issue(
        &mut self,
        request: &AppRequest<'_>,
        access: ApprovedAccess,
        now: Instant,
    ) -> String {
        self.held.retain(|held| {
            held.expires > now
                && !(held.session == request.session && held.process == request.process)
        });
        if self.held.len() >= MAX_ACTIVE {
            self.held.remove(0);
        }
        let id = unique_id()[..16].to_owned();
        self.held.push(Permission {
            id: id.clone(),
            session: request.session.into(),
            process: request.process.into(),
            access,
            expires: now + Duration::from_secs(APP_PERMISSION_SECONDS),
            changes: if request.needs == ApprovedAccess::Work && access == ApprovedAccess::Work {
                VecDeque::from([now])
            } else {
                VecDeque::new()
            },
            failures: 0,
        });
        id
    }
    /// The reason the result of a change ends the permission it ran under, if it does.
    pub(crate) fn record_outcome(
        &mut self,
        id: &str,
        ok: bool,
        outcome_known: bool,
        max_failures: u32,
    ) -> Option<&'static str> {
        let index = self.held.iter().position(|held| held.id == id)?;
        let held = &mut self.held[index];
        let reason = if !outcome_known {
            Some("operation outcome is uncertain")
        } else if ok {
            held.failures = 0;
            None
        } else {
            held.failures += 1;
            (held.failures >= max_failures).then_some("consecutive operation failures")
        };
        // A permission that only looks has nothing to lose from a failed read.
        let reason = reason.filter(|_| held.access == ApprovedAccess::Work);
        if reason.is_some() {
            self.held.remove(index);
        }
        reason
    }
    pub(crate) fn is_live(&self, id: &str, now: Instant) -> bool {
        self.held
            .iter()
            .any(|held| held.id == id && held.expires > now)
    }
    pub(crate) fn revoke_session(&mut self, session: &str) -> usize {
        let before = self.held.len();
        self.held.retain(|held| held.session != session);
        before - self.held.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "windows:proc:pid:7@1";

    fn request(needs: ApprovedAccess) -> AppRequest<'static> {
        AppRequest {
            session: "a",
            process: RUN,
            needs,
            caution: None,
        }
    }
    fn covered(held: &mut AppPermissions, request: &AppRequest<'_>, now: Instant) -> bool {
        matches!(
            held.authorize(request, 60, now),
            AppAuthorization::Covered(_)
        )
    }

    #[test]
    fn only_typed_work_in_the_application_can_be_covered() {
        for command in ["ui.find", "ui.inspect", "screen.read_elements"] {
            assert_eq!(app_access(command, false), Some(ApprovedAccess::Look));
        }
        for command in ["ui.invoke", "ui.set_text", "ui.set_value"] {
            assert_eq!(app_access(command, false), Some(ApprovedAccess::Work));
        }
        assert_eq!(
            app_access(WINDOW_CAPTURE, false),
            Some(ApprovedAccess::Look)
        );
        assert_eq!(app_access(WINDOW_CAPTURE, true), None);
        for command in [
            "input.type_text",
            "input.key",
            "pointer.click_at",
            "ui.hit_test",
            "window.close",
            "clipboard.read",
            "screen.capture",
        ] {
            assert_eq!(app_access(command, false), None, "{command}");
        }
    }

    #[test]
    fn an_answer_belongs_to_one_session_and_one_run_of_the_program() {
        let mut held = AppPermissions::default();
        let now = Instant::now();
        assert!(!covered(&mut held, &request(ApprovedAccess::Look), now));
        held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Work, now);
        assert!(covered(&mut held, &request(ApprovedAccess::Work), now));
        assert!(covered(&mut held, &request(ApprovedAccess::Look), now));
        let mut other = request(ApprovedAccess::Look);
        other.session = "b";
        assert!(!covered(&mut held, &other, now));
        let mut restarted = request(ApprovedAccess::Look);
        restarted.process = "windows:proc:pid:7@2";
        assert!(!covered(&mut held, &restarted, now));
        let later = now + Duration::from_secs(APP_PERMISSION_SECONDS);
        assert!(!covered(&mut held, &request(ApprovedAccess::Look), later));
        held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Work, now);
        assert_eq!(held.revoke_session("a"), 1);
        assert!(!covered(&mut held, &request(ApprovedAccess::Look), now));
    }

    #[test]
    fn an_answer_is_live_until_it_ends() {
        let mut held = AppPermissions::default();
        let now = Instant::now();
        let id = held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Work, now);
        assert!(held.is_live(&id, now));
        assert!(!held.is_live(&id, now + Duration::from_secs(APP_PERMISSION_SECONDS)));
        held.revoke_session("a");
        assert!(!held.is_live(&id, now));
    }

    #[test]
    fn looking_never_becomes_working() {
        let mut held = AppPermissions::default();
        let now = Instant::now();
        held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Look, now);
        assert!(covered(&mut held, &request(ApprovedAccess::Look), now));
        assert_eq!(
            held.authorize(&request(ApprovedAccess::Work), 60, now),
            AppAuthorization::LookOnly
        );
    }

    #[test]
    fn a_risky_control_asks_and_a_burst_or_repeated_failures_end_it() {
        let mut held = AppPermissions::default();
        let now = Instant::now();
        let id = held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Work, now);
        let mut risky = request(ApprovedAccess::Work);
        risky.caution = Some("risky");
        assert!(matches!(
            held.authorize(&risky, 60, now),
            AppAuthorization::Escalated { ended: false, .. }
        ));
        assert!(held.record_outcome(&id, false, true, 2).is_none());
        assert!(held.record_outcome(&id, false, true, 2).is_some());
        held.issue(&request(ApprovedAccess::Work), ApprovedAccess::Work, now);
        assert!(covered(&mut held, &request(ApprovedAccess::Work), now));
        assert!(matches!(
            held.authorize(&request(ApprovedAccess::Work), 2, now),
            AppAuthorization::Escalated { ended: true, .. }
        ));
        assert!(!covered(&mut held, &request(ApprovedAccess::Look), now));
    }
}
