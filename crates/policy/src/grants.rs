//! Operator-issued session grants for ordinary mutations.
//!
//! A grant is created only from an affirmative operator answer on the trusted approval
//! channel. It lives in broker memory, is bound to one broker session, one provider
//! generation, one resolved application and a risk ceiling, and it is consumed by a bounded
//! number of operations. Sensitive risk classes are never grantable, with one narrow
//! exception: looking again at one already-approved window (see [`WINDOW_VIEW_COMMANDS`]).
//! Nothing in the wire protocol can create, extend or inspect a grant.
use semwright_types::{Error, Result, Risk, unique_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The one `secret_access` command a session grant may cover, and only for the exact window
/// reference the operator approved. The broker supplies the window identity, never the client.
pub const WINDOW_CAPTURE: &str = "screen.capture_window";
/// Text recognition over a fresh capture of a window reference. It reads exactly the pixels a
/// [`WINDOW_CAPTURE`] of that window would, so the two share one window permission.
pub const WINDOW_READ_ELEMENTS: &str = "screen.read_elements";
/// The `secret_access` commands a window permission covers. Each one only looks at the one
/// broker-resolved window the operator approved.
pub const WINDOW_VIEW_COMMANDS: [&str; 2] = [WINDOW_CAPTURE, WINDOW_READ_ELEMENTS];

/// Whether `command` only looks at one broker-resolved window.
pub fn is_window_view(command: &str) -> bool {
    WINDOW_VIEW_COMMANDS.contains(&command)
}

const RATE_WINDOW: Duration = Duration::from_secs(60);
const MAX_ACTIVE_GRANTS: usize = 64;

fn default_enabled() -> bool {
    true
}
fn default_ttl_seconds() -> u64 {
    1_800
}
fn default_max_operations() -> u32 {
    200
}
fn default_max_operations_per_minute() -> u32 {
    60
}
fn default_max_consecutive_failures() -> u32 {
    3
}
fn default_max_items_per_operation() -> u32 {
    25
}
fn default_idle_seconds() -> u64 {
    600
}

/// Limits for a window permission. Looking at one window is many small, read-only steps, so it
/// gets a longer life and a larger budget than a permission to change things, and it ends sooner
/// when nobody uses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowGrantLimits {
    #[serde(default = "default_window_ttl_seconds")]
    pub ttl_seconds: u64,
    #[serde(default = "default_window_max_operations")]
    pub max_operations: u32,
    #[serde(default = "default_window_idle_seconds")]
    pub idle_seconds: u64,
}
fn default_window_ttl_seconds() -> u64 {
    7_200
}
fn default_window_max_operations() -> u32 {
    1_000
}
fn default_window_idle_seconds() -> u64 {
    900
}
impl Default for WindowGrantLimits {
    fn default() -> Self {
        Self {
            ttl_seconds: default_window_ttl_seconds(),
            max_operations: default_window_max_operations(),
            idle_seconds: default_window_idle_seconds(),
        }
    }
}

/// Owner limits for session grants. `enabled = false` restores one prompt per operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionGrantConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_ttl_seconds")]
    pub ttl_seconds: u64,
    #[serde(default = "default_max_operations")]
    pub max_operations: u32,
    #[serde(default = "default_max_operations_per_minute")]
    pub max_operations_per_minute: u32,
    #[serde(default = "default_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
    /// Largest collection one covered operation may carry in its arguments.
    #[serde(default = "default_max_items_per_operation")]
    pub max_items_per_operation: u32,
    /// A permission nobody used for this long ends, whatever its remaining time.
    #[serde(default = "default_idle_seconds")]
    pub idle_seconds: u64,
    /// Limits for window permissions (`screen.capture_window`, `screen.read_elements`).
    #[serde(default)]
    pub window: WindowGrantLimits,
}
impl Default for SessionGrantConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            ttl_seconds: default_ttl_seconds(),
            max_operations: default_max_operations(),
            max_operations_per_minute: default_max_operations_per_minute(),
            max_consecutive_failures: default_max_consecutive_failures(),
            max_items_per_operation: default_max_items_per_operation(),
            idle_seconds: default_idle_seconds(),
            window: WindowGrantLimits::default(),
        }
    }
}
impl SessionGrantConfig {
    pub fn validate(&self) -> Result<()> {
        if !(1..=28_800).contains(&self.ttl_seconds)
            || !(1..=10_000).contains(&self.max_operations)
            || !(1..=600).contains(&self.max_operations_per_minute)
            || !(1..=100).contains(&self.max_consecutive_failures)
            || !(1..=10_000).contains(&self.max_items_per_operation)
            || !(1..=28_800).contains(&self.idle_seconds)
            || !(1..=28_800).contains(&self.window.ttl_seconds)
            || !(1..=10_000).contains(&self.window.max_operations)
            || !(1..=28_800).contains(&self.window.idle_seconds)
        {
            return Err(Error::invalid(
                "Session grant limits are outside the supported range",
            ));
        }
        Ok(())
    }
    /// Only ordinary mutations may be covered by a grant.
    pub fn grantable(&self, risk: Risk) -> bool {
        self.enabled && risk.mutates() && !risk.sensitive()
    }
    /// Whether this exact operation may be covered: an ordinary mutation, or a capture of one
    /// broker-resolved window.
    pub fn grantable_request(&self, request: &GrantRequest<'_>) -> bool {
        if is_window_view(request.command) {
            return self.enabled && request.risk == Risk::SecretAccess && request.target.is_some();
        }
        request.target.is_none() && self.grantable(request.risk)
    }
}

/// How far an operator chose to extend one approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    /// The approved command only.
    Command,
    /// Every command of the approved provider at or below the approved risk.
    Provider,
}

/// Broker-resolved identity of one operation. No field is taken from client arguments
/// without passing the same resolution the policy check uses.
#[derive(Debug, Clone, Copy)]
pub struct GrantRequest<'a> {
    pub session: &'a str,
    pub provider: &'a str,
    pub generation: Option<u64>,
    pub app: Option<&'a str>,
    pub command: &'a str,
    pub risk: Risk,
    /// Size of the largest collection in the validated arguments; see [`argument_items`].
    pub items: usize,
    /// Broker-resolved target the grant is pinned to. Only [`WINDOW_VIEW_COMMANDS`] set it.
    pub target: Option<&'a str>,
    /// The operation hands the window's image to the agent, instead of only letting Semwright
    /// look at it (to find controls by their text, for example). Looking and handing over are
    /// approved separately.
    pub discloses: bool,
}

/// Size of the largest array or nested object anywhere in `args`. A typed operation names
/// the things it changes in its arguments, so this bounds how much one call can touch
/// without relying on any provider-specific field name. The top-level argument object
/// itself is not counted.
pub fn argument_items(args: &Value) -> usize {
    fn walk(value: &Value, top: bool) -> usize {
        match value {
            Value::Array(items) => items
                .iter()
                .map(|item| walk(item, false))
                .max()
                .unwrap_or(0)
                .max(items.len()),
            Value::Object(map) => map
                .values()
                .map(|item| walk(item, false))
                .max()
                .unwrap_or(0)
                .max(if top { 0 } else { map.len() }),
            _ => 0,
        }
    }
    walk(args, true)
}

/// What the operator is told a session grant would cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantOffer {
    pub provider: String,
    pub app: Option<String>,
    pub risk: Risk,
    pub ttl_seconds: u64,
    pub max_operations: u32,
    pub max_operations_per_minute: u32,
    pub max_items_per_operation: u32,
    /// The permission covers looking at the approved window only: capturing it and reading
    /// its text.
    pub window_capture: bool,
    /// The approved operation sends the window's image to the agent, and so would the ones the
    /// permission covers.
    pub discloses_image: bool,
    /// The permission ends after this long without use.
    pub idle_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Authorization {
    /// The operation consumed one unit of this grant.
    Covered(String),
    /// A matching grant exists or existed, but this operation must return to the operator.
    /// `ended` tells whether the grant was removed.
    Escalated {
        grant: String,
        reason: &'static str,
        ended: bool,
    },
    NotCovered,
}

struct Grant {
    id: String,
    session: String,
    provider: String,
    generation: Option<u64>,
    app: Option<String>,
    command: Option<String>,
    target: Option<String>,
    discloses: bool,
    ceiling: Risk,
    expires: Instant,
    idle: Duration,
    last_used: Instant,
    remaining: u32,
    window: VecDeque<Instant>,
    failures: u32,
}
impl Grant {
    fn covers(&self, request: &GrantRequest<'_>) -> bool {
        self.session == request.session
            && self.provider == request.provider
            && self.generation == request.generation
            && self.app.as_deref() == request.app
            && self
                .command
                .as_deref()
                .is_none_or(|command| command == request.command)
            && self.target.as_deref() == request.target
            && if self.target.is_some() {
                is_window_view(request.command)
                    && request.risk == self.ceiling
                    && (self.discloses || !request.discloses)
            } else {
                rank(request.risk).is_some_and(|risk| Some(risk) <= rank(self.ceiling))
            }
    }
}
impl Grant {
    /// Neither past its absolute end nor unused for longer than its idle limit. `idle_held`
    /// keeps the absolute end and drops only the idle limit.
    fn live(&self, now: Instant, idle_held: bool) -> bool {
        self.expires > now
            && (idle_held || now.saturating_duration_since(self.last_used) < self.idle)
    }
}
fn rank(risk: Risk) -> Option<u8> {
    match risk {
        Risk::MutatingReversible => Some(1),
        Risk::Mutating => Some(2),
        _ => None,
    }
}

pub struct GrantStore {
    config: SessionGrantConfig,
    grants: Vec<Grant>,
    idle_held: bool,
}
impl GrantStore {
    pub fn new(config: SessionGrantConfig) -> Self {
        Self {
            config,
            grants: Vec::new(),
            idle_held: false,
        }
    }
    /// While an owner-started unattended run is active, a long step (a render, an export)
    /// must not end the permissions the owner gave before leaving. Holding drops only the
    /// idle limit: every grant keeps its absolute end, budgets and rate. Releasing restarts
    /// each grant's idle clock at `now`, so none ends the moment the run does.
    pub fn hold_idle(&mut self, held: bool, now: Instant) {
        if self.idle_held && !held {
            for grant in &mut self.grants {
                grant.last_used = now;
            }
        }
        self.idle_held = held;
    }
    /// Time, budget and idle limits for a permission issued on `request`.
    fn limits(&self, request: &GrantRequest<'_>) -> (u64, u32, u64) {
        if request.target.is_some() {
            let window = &self.config.window;
            (
                window.ttl_seconds,
                window.max_operations,
                window.idle_seconds,
            )
        } else {
            (
                self.config.ttl_seconds,
                self.config.max_operations,
                self.config.idle_seconds,
            )
        }
    }
    pub fn offer(&self, request: &GrantRequest<'_>) -> Option<GrantOffer> {
        let (ttl_seconds, max_operations, idle_seconds) = self.limits(request);
        self.config.grantable_request(request).then(|| GrantOffer {
            provider: request.provider.into(),
            app: request.app.map(String::from),
            risk: request.risk,
            ttl_seconds,
            max_operations,
            max_operations_per_minute: self.config.max_operations_per_minute,
            max_items_per_operation: self.config.max_items_per_operation,
            window_capture: request.target.is_some(),
            discloses_image: request.target.is_some() && request.discloses,
            idle_seconds,
        })
    }
    /// Decide whether an existing grant covers `request`, consuming budget when it does.
    pub fn authorize(&mut self, request: &GrantRequest<'_>, now: Instant) -> Authorization {
        if !self.config.grantable_request(request) {
            return Authorization::NotCovered;
        }
        let idle_held = self.idle_held;
        self.grants.retain(|grant| grant.live(now, idle_held));
        let Some(index) = self.grants.iter().position(|grant| grant.covers(request)) else {
            return Authorization::NotCovered;
        };
        let per_minute = self.config.max_operations_per_minute as usize;
        let grant = &mut self.grants[index];
        // A single large change is outside what the operator agreed to, but it says nothing
        // against the grant itself: ask for this operation and keep the grant.
        if request.items > self.config.max_items_per_operation as usize {
            return Authorization::Escalated {
                grant: grant.id.clone(),
                reason: "operation changes more items at once than a session permission covers",
                ended: false,
            };
        }
        while grant
            .window
            .front()
            .is_some_and(|at| now.duration_since(*at) >= RATE_WINDOW)
        {
            grant.window.pop_front();
        }
        let reason = if grant.remaining == 0 {
            Some("operation budget exhausted")
        } else if grant.window.len() >= per_minute {
            Some("operation rate exceeded")
        } else {
            None
        };
        if let Some(reason) = reason {
            let grant = self.grants.remove(index);
            return Authorization::Escalated {
                grant: grant.id,
                reason,
                ended: true,
            };
        }
        grant.remaining -= 1;
        grant.window.push_back(now);
        grant.last_used = now;
        Authorization::Covered(grant.id.clone())
    }
    /// Record an operator decision. The approved operation is the grant's first use.
    pub fn issue(
        &mut self,
        request: &GrantRequest<'_>,
        scope: GrantScope,
        now: Instant,
    ) -> Option<String> {
        if !self.config.grantable_request(request) {
            return None;
        }
        // A window permission never widens to a provider: whatever scope the operator picked,
        // it covers only looking at this one window (capture and text recognition).
        let window = request.target.is_some();
        let scope = if window { GrantScope::Command } else { scope };
        let idle_held = self.idle_held;
        self.grants
            .retain(|grant| grant.live(now, idle_held) && !grant.covers(request));
        if self.grants.len() >= MAX_ACTIVE_GRANTS {
            self.grants.remove(0);
        }
        let (ttl_seconds, max_operations, idle_seconds) = self.limits(request);
        let id = unique_id()[..16].to_owned();
        self.grants.push(Grant {
            id: id.clone(),
            session: request.session.into(),
            provider: request.provider.into(),
            generation: request.generation,
            app: request.app.map(String::from),
            command: (scope == GrantScope::Command && !window).then(|| request.command.into()),
            target: request.target.map(String::from),
            discloses: request.discloses,
            ceiling: request.risk,
            expires: now + Duration::from_secs(ttl_seconds),
            idle: Duration::from_secs(idle_seconds),
            last_used: now,
            remaining: max_operations - 1,
            window: VecDeque::from([now]),
            failures: 0,
        });
        Some(id)
    }
    /// Feed back the result of an operation that ran under `grant`. Returns the reason
    /// when the result ends the grant.
    pub fn record_outcome(
        &mut self,
        grant: &str,
        ok: bool,
        outcome_known: bool,
    ) -> Option<&'static str> {
        let index = self.grants.iter().position(|entry| entry.id == grant)?;
        let entry = &mut self.grants[index];
        let reason = if !outcome_known {
            Some("operation outcome is uncertain")
        } else if ok {
            entry.failures = 0;
            None
        } else {
            entry.failures += 1;
            (entry.failures >= self.config.max_consecutive_failures)
                .then_some("consecutive operation failures")
        };
        if reason.is_some() {
            self.grants.remove(index);
        }
        reason
    }
    /// End every grant issued for `provider`, returning their identifiers.
    pub fn revoke_provider(&mut self, provider: &str) -> Vec<String> {
        let (ended, kept) = std::mem::take(&mut self.grants)
            .into_iter()
            .partition(|grant| grant.provider == provider);
        self.grants = kept;
        ended.into_iter().map(|grant| grant.id).collect()
    }
    pub fn revoke_session(&mut self, session: &str) -> usize {
        let before = self.grants.len();
        self.grants.retain(|grant| grant.session != session);
        before - self.grants.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: &'static str, risk: Risk) -> GrantRequest<'static> {
        GrantRequest {
            session: "session-a",
            provider: "driver:figma",
            generation: Some(1),
            app: Some("com.figma.Desktop"),
            command,
            risk,
            items: 1,
            target: None,
            discloses: false,
        }
    }
    fn store() -> GrantStore {
        GrantStore::new(SessionGrantConfig::default())
    }
    fn covered(store: &mut GrantStore, request: &GrantRequest<'_>, now: Instant) -> bool {
        matches!(store.authorize(request, now), Authorization::Covered(_))
    }

    #[test]
    fn nothing_is_covered_without_an_operator_decision() {
        let mut store = store();
        assert_eq!(
            store.authorize(
                &request("node.fill.set", Risk::MutatingReversible),
                Instant::now()
            ),
            Authorization::NotCovered
        );
    }

    #[test]
    fn sensitive_risks_are_never_grantable() {
        let mut store = store();
        let now = Instant::now();
        for risk in [
            Risk::Destructive,
            Risk::SecretAccess,
            Risk::CodeExecution,
            Risk::PrivilegeSensitive,
            Risk::ReadOnly,
        ] {
            let request = request("node.delete", risk);
            assert!(store.offer(&request).is_none());
            assert!(store.issue(&request, GrantScope::Provider, now).is_none());
            assert_eq!(store.authorize(&request, now), Authorization::NotCovered);
        }
        // A provider grant for ordinary mutations does not reach a destructive command.
        store
            .issue(
                &request("node.fill.set", Risk::Mutating),
                GrantScope::Provider,
                now,
            )
            .unwrap();
        assert_eq!(
            store.authorize(&request("node.delete", Risk::Destructive), now),
            Authorization::NotCovered
        );
    }

    #[test]
    fn window_capture_grant_covers_only_that_window_and_command() {
        let mut store = store();
        let now = Instant::now();
        let capture = GrantRequest {
            command: WINDOW_CAPTURE,
            risk: Risk::SecretAccess,
            target: Some("windows:win:aa#1"),
            ..request(WINDOW_CAPTURE, Risk::SecretAccess)
        };
        // Without a broker-resolved window there is nothing to pin the grant to.
        let untargeted = GrantRequest {
            target: None,
            ..capture
        };
        assert!(store.offer(&untargeted).is_none());
        assert!(store.issue(&untargeted, GrantScope::Command, now).is_none());
        // Other secret commands stay ungrantable even with a target.
        let clipboard = GrantRequest {
            command: "clipboard.read",
            ..capture
        };
        assert!(store.offer(&clipboard).is_none());
        let offer = store.offer(&capture).unwrap();
        assert!(offer.window_capture);
        // A provider scope is narrowed to this command and window.
        store.issue(&capture, GrantScope::Provider, now).unwrap();
        assert!(covered(&mut store, &capture, now));
        let other_window = GrantRequest {
            target: Some("windows:win:bb#1"),
            ..capture
        };
        assert!(!covered(&mut store, &other_window, now));
        assert!(!covered(&mut store, &clipboard, now));
        let other_session = GrantRequest {
            session: "session-b",
            ..capture
        };
        assert!(!covered(&mut store, &other_session, now));
        for (command, risk) in [
            ("pointer.click_at", Risk::Mutating),
            ("node.fill.set", Risk::MutatingReversible),
            ("node.delete", Risk::Destructive),
        ] {
            let mut other = request(command, risk);
            assert!(!covered(&mut store, &other, now), "{command}");
            other.target = Some("windows:win:aa#1");
            assert!(!covered(&mut store, &other, now), "{command} with target");
        }
        // Expiry still applies.
        assert!(!covered(
            &mut store,
            &capture,
            now + Duration::from_secs(SessionGrantConfig::default().ttl_seconds + 1)
        ));
    }

    #[test]
    fn one_window_permission_covers_capture_and_text_recognition_of_that_window() {
        let mut store = store();
        let now = Instant::now();
        let capture = GrantRequest {
            command: WINDOW_CAPTURE,
            risk: Risk::SecretAccess,
            target: Some("windows:win:aa#1"),
            ..request(WINDOW_CAPTURE, Risk::SecretAccess)
        };
        let read = GrantRequest {
            command: WINDOW_READ_ELEMENTS,
            ..capture
        };
        // Text recognition is offered the same window permission.
        assert!(store.offer(&read).unwrap().window_capture);
        // Approved on a text read, the permission also covers a capture of that window...
        store.issue(&read, GrantScope::Command, now).unwrap();
        assert!(covered(&mut store, &read, now));
        assert!(covered(&mut store, &capture, now));
        // ...and nothing else: not another window, not an untargeted read, not other secrets.
        let other_window = GrantRequest {
            target: Some("windows:win:bb#1"),
            ..read
        };
        assert!(!covered(&mut store, &other_window, now));
        let untargeted = GrantRequest {
            target: None,
            ..read
        };
        assert!(!covered(&mut store, &untargeted, now));
        assert!(store.offer(&untargeted).is_none());
        for command in ["screen.capture", "clipboard.read", "ui.read_text"] {
            let other = GrantRequest { command, ..read };
            assert!(!covered(&mut store, &other, now), "{command}");
        }
    }

    #[test]
    fn looking_at_a_window_does_not_cover_handing_its_image_to_the_agent() {
        let mut store = store();
        let now = Instant::now();
        let look = GrantRequest {
            command: WINDOW_CAPTURE,
            risk: Risk::SecretAccess,
            target: Some("windows:win:aa#1"),
            ..request(WINDOW_CAPTURE, Risk::SecretAccess)
        };
        let hand_over = GrantRequest {
            discloses: true,
            ..look
        };
        assert!(!store.offer(&look).unwrap().discloses_image);
        assert!(store.offer(&hand_over).unwrap().discloses_image);
        store.issue(&look, GrantScope::Command, now).unwrap();
        assert!(covered(&mut store, &look, now));
        assert!(!covered(&mut store, &hand_over, now));
        // Approving the hand-over covers looking too.
        let mut store = self::store();
        store.issue(&hand_over, GrantScope::Command, now).unwrap();
        assert!(covered(&mut store, &hand_over, now));
        assert!(covered(&mut store, &look, now));
    }

    #[test]
    fn unused_permissions_end_after_their_idle_limit() {
        let mut store = store();
        let now = Instant::now();
        let change = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&change, GrantScope::Command, now).unwrap();
        let idle = Duration::from_secs(SessionGrantConfig::default().idle_seconds);
        // Use keeps it alive past one idle period...
        assert!(covered(&mut store, &change, now + idle / 2));
        assert!(covered(&mut store, &change, now + idle));
        // ...but a full idle period without use ends it.
        assert!(!covered(
            &mut store,
            &change,
            now + idle * 2 + Duration::from_secs(1)
        ));
    }

    #[test]
    fn an_unattended_run_holds_only_the_idle_limit() {
        let mut store = store();
        let now = Instant::now();
        let change = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&change, GrantScope::Command, now).unwrap();
        let config = SessionGrantConfig::default();
        let idle = Duration::from_secs(config.idle_seconds);
        store.hold_idle(true, now);
        // A long render: no use for two idle periods, the permission stays.
        let later = now + idle * 2;
        assert!(covered(&mut store, &change, later));
        // Releasing restarts the idle clock instead of ending the permission at once.
        let released = later + Duration::from_secs(60);
        store.hold_idle(false, released);
        assert!(covered(&mut store, &change, released + idle / 2));
        // The absolute end is never held.
        let mut store = self::store();
        store.issue(&change, GrantScope::Command, now).unwrap();
        store.hold_idle(true, now);
        assert!(!covered(
            &mut store,
            &change,
            now + Duration::from_secs(config.ttl_seconds + 1)
        ));
    }

    #[test]
    fn window_permissions_use_their_own_limits() {
        let store = store();
        let limits = WindowGrantLimits::default();
        let look = GrantRequest {
            command: WINDOW_READ_ELEMENTS,
            risk: Risk::SecretAccess,
            target: Some("windows:win:aa#1"),
            ..request(WINDOW_READ_ELEMENTS, Risk::SecretAccess)
        };
        let offer = store.offer(&look).unwrap();
        assert_eq!(offer.ttl_seconds, limits.ttl_seconds);
        assert_eq!(offer.max_operations, limits.max_operations);
        assert_eq!(offer.idle_seconds, limits.idle_seconds);
        let change = store
            .offer(&request("node.fill.set", Risk::MutatingReversible))
            .unwrap();
        assert_eq!(
            change.ttl_seconds,
            SessionGrantConfig::default().ttl_seconds
        );
        assert!(
            SessionGrantConfig {
                window: WindowGrantLimits {
                    idle_seconds: 0,
                    ..limits
                },
                ..SessionGrantConfig::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn provider_grant_covers_other_commands_up_to_its_risk_ceiling() {
        let mut store = store();
        let now = Instant::now();
        store
            .issue(
                &request("node.fill.set", Risk::MutatingReversible),
                GrantScope::Provider,
                now,
            )
            .unwrap();
        assert!(covered(
            &mut store,
            &request("node.text.set", Risk::MutatingReversible),
            now
        ));
        assert!(!covered(
            &mut store,
            &request("file.publish", Risk::Mutating),
            now
        ));
    }

    #[test]
    fn command_grant_covers_only_that_command() {
        let mut store = store();
        let now = Instant::now();
        store
            .issue(
                &request("node.fill.set", Risk::MutatingReversible),
                GrantScope::Command,
                now,
            )
            .unwrap();
        assert!(covered(
            &mut store,
            &request("node.fill.set", Risk::MutatingReversible),
            now
        ));
        assert!(!covered(
            &mut store,
            &request("node.text.set", Risk::MutatingReversible),
            now
        ));
    }

    #[test]
    fn grant_is_bound_to_session_provider_generation_and_application() {
        let mut store = store();
        let now = Instant::now();
        let base = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&base, GrantScope::Provider, now).unwrap();
        for other in [
            GrantRequest {
                session: "session-b",
                ..base
            },
            GrantRequest {
                provider: "driver:blender",
                ..base
            },
            GrantRequest {
                generation: Some(2),
                ..base
            },
            GrantRequest {
                app: Some("org.blender.Blender"),
                ..base
            },
            GrantRequest { app: None, ..base },
        ] {
            assert_eq!(store.authorize(&other, now), Authorization::NotCovered);
        }
        assert!(covered(&mut store, &base, now));
    }

    #[test]
    fn grant_expires() {
        let mut store = store();
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&request, GrantScope::Provider, now).unwrap();
        assert_eq!(
            store.authorize(&request, now + Duration::from_secs(1_800)),
            Authorization::NotCovered
        );
    }

    #[test]
    fn operation_budget_escalates_and_ends_the_grant() {
        let mut store = GrantStore::new(SessionGrantConfig {
            max_operations: 3,
            ..Default::default()
        });
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        let id = store.issue(&request, GrantScope::Provider, now).unwrap();
        assert!(covered(&mut store, &request, now));
        assert!(covered(&mut store, &request, now));
        assert_eq!(
            store.authorize(&request, now),
            Authorization::Escalated {
                grant: id,
                reason: "operation budget exhausted",
                ended: true
            }
        );
        assert_eq!(store.authorize(&request, now), Authorization::NotCovered);
    }

    #[test]
    fn burst_above_the_rate_limit_escalates() {
        let mut store = GrantStore::new(SessionGrantConfig {
            max_operations_per_minute: 2,
            ..Default::default()
        });
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&request, GrantScope::Provider, now).unwrap();
        assert!(covered(&mut store, &request, now));
        assert!(matches!(
            store.authorize(&request, now + Duration::from_secs(1)),
            Authorization::Escalated {
                reason: "operation rate exceeded",
                ..
            }
        ));
    }

    #[test]
    fn steady_pace_below_the_rate_limit_stays_covered() {
        let mut store = GrantStore::new(SessionGrantConfig {
            max_operations_per_minute: 2,
            ..Default::default()
        });
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        store.issue(&request, GrantScope::Provider, now).unwrap();
        for step in 1..10 {
            assert!(covered(
                &mut store,
                &request,
                now + Duration::from_secs(step * 31)
            ));
        }
    }

    #[test]
    fn uncertain_outcome_ends_the_grant_immediately() {
        let mut store = store();
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        let id = store.issue(&request, GrantScope::Provider, now).unwrap();
        assert_eq!(
            store.record_outcome(&id, false, false),
            Some("operation outcome is uncertain")
        );
        assert_eq!(store.authorize(&request, now), Authorization::NotCovered);
    }

    #[test]
    fn consecutive_failures_end_the_grant_and_success_resets_the_streak() {
        let mut store = store();
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        let id = store.issue(&request, GrantScope::Provider, now).unwrap();
        assert_eq!(store.record_outcome(&id, false, true), None);
        assert_eq!(store.record_outcome(&id, false, true), None);
        assert_eq!(store.record_outcome(&id, true, true), None);
        assert_eq!(store.record_outcome(&id, false, true), None);
        assert_eq!(store.record_outcome(&id, false, true), None);
        assert_eq!(
            store.record_outcome(&id, false, true),
            Some("consecutive operation failures")
        );
        assert_eq!(store.authorize(&request, now), Authorization::NotCovered);
    }

    #[test]
    fn session_revocation_removes_its_grants_only() {
        let mut store = store();
        let now = Instant::now();
        let first = request("node.fill.set", Risk::MutatingReversible);
        let second = GrantRequest {
            session: "session-b",
            ..first
        };
        store.issue(&first, GrantScope::Provider, now).unwrap();
        store.issue(&second, GrantScope::Provider, now).unwrap();
        assert_eq!(store.revoke_session("session-a"), 1);
        assert_eq!(store.authorize(&first, now), Authorization::NotCovered);
        assert!(covered(&mut store, &second, now));
    }

    #[test]
    fn disabled_configuration_offers_and_covers_nothing() {
        let mut store = GrantStore::new(SessionGrantConfig {
            enabled: false,
            ..Default::default()
        });
        let now = Instant::now();
        let request = request("node.fill.set", Risk::MutatingReversible);
        assert!(store.offer(&request).is_none());
        assert!(store.issue(&request, GrantScope::Provider, now).is_none());
        assert_eq!(store.authorize(&request, now), Authorization::NotCovered);
    }

    #[test]
    fn large_operation_asks_once_and_keeps_the_grant() {
        let mut store = GrantStore::new(SessionGrantConfig {
            max_items_per_operation: 3,
            ..Default::default()
        });
        let now = Instant::now();
        let small = request("node.fill.set", Risk::MutatingReversible);
        let id = store.issue(&small, GrantScope::Provider, now).unwrap();
        let large = GrantRequest { items: 4, ..small };
        assert_eq!(
            store.authorize(&large, now),
            Authorization::Escalated {
                grant: id,
                reason: "operation changes more items at once than a session permission covers",
                ended: false
            }
        );
        assert!(covered(
            &mut store,
            &GrantRequest { items: 3, ..small },
            now
        ));
    }

    #[test]
    fn argument_items_is_the_largest_nested_collection() {
        use serde_json::json;
        assert_eq!(argument_items(&json!({})), 0);
        assert_eq!(argument_items(&json!({"a":1,"b":2,"c":3,"d":4})), 0);
        assert_eq!(argument_items(&json!({"nodeIds":["1","2","3"]})), 3);
        assert_eq!(
            argument_items(&json!({"changes":[{"ids":[1,2,3,4,5]},{"ids":[1]}]})),
            5
        );
        assert_eq!(
            argument_items(&json!({"overrides":{"a":1,"b":2,"c":3,"d":4}})),
            4
        );
        assert_eq!(
            argument_items(&json!({"name":"x","nested":{"deep":[[1,2],[3]]}})),
            2
        );
    }

    #[test]
    fn provider_revocation_ends_only_that_providers_grants() {
        let mut store = store();
        let now = Instant::now();
        let figma = request("node.fill.set", Risk::MutatingReversible);
        let blender = GrantRequest {
            provider: "driver:blender",
            ..figma
        };
        let id = store.issue(&figma, GrantScope::Provider, now).unwrap();
        store.issue(&blender, GrantScope::Provider, now).unwrap();
        assert_eq!(store.revoke_provider("driver:figma"), vec![id]);
        assert_eq!(store.authorize(&figma, now), Authorization::NotCovered);
        assert!(covered(&mut store, &blender, now));
    }

    #[test]
    fn limits_are_range_checked() {
        assert!(SessionGrantConfig::default().validate().is_ok());
        for config in [
            SessionGrantConfig {
                ttl_seconds: 0,
                ..Default::default()
            },
            SessionGrantConfig {
                ttl_seconds: 28_801,
                ..Default::default()
            },
            SessionGrantConfig {
                max_operations: 0,
                ..Default::default()
            },
            SessionGrantConfig {
                max_operations_per_minute: 0,
                ..Default::default()
            },
            SessionGrantConfig {
                max_consecutive_failures: 0,
                ..Default::default()
            },
            SessionGrantConfig {
                max_items_per_operation: 0,
                ..Default::default()
            },
        ] {
            assert!(config.validate().is_err());
        }
    }
}
