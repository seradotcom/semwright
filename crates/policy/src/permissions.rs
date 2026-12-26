//! Questions about a project permission policy: check, explain and list.
//!
//! These are pure reports over decisions the broker already made: each step carries the
//! [`StepDecision`] that execution itself would reach, and nothing here evaluates a policy again,
//! so a report cannot disagree with execution. They grant nothing, record
//! nothing and change nothing, so an agent may ask them freely. The only way they point at more
//! authority is in words (`resolve`, `proposal`), for the owner to act on in a Semwright window;
//! no report carries a value that can be handed back to the broker to widen a policy.
//!
//! Revoking and suspending rules is a broker operation (it must also end session permissions
//! issued under a rule), so it is not here; [`narrowing_targets`] only checks the request.
use crate::Decision;
use crate::guarantee::{Guarantee, INTEGRATED_NOTICE};
use crate::project::{
    Effect, Outcome, ProjectPolicy, ProjectRequest, Rule, RuleState, Setting, Source, Verdict,
};
use semwright_types::{Error, Result, Risk};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A remembered rule unused for this many days is listed for review.
pub const REVIEW_AFTER_DAYS: u64 = 60;
/// Upper bound for steps in one check.
pub const MAX_CHECK_STEPS: usize = 64;

/// Who can widen a policy, repeated in every report that suggests a wider one.
pub const OWNER_ONLY: &str = "Only the owner can give this project more permissions, in a Semwright window. An agent can check, explain and narrow, never widen.";

/// The state of the project policy a report was made against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PolicyState {
    /// No project policy: only the global policy applies.
    Missing,
    /// The confirmed policy, identified by its digest. `held` is set while the policy is on
    /// hold, for example after the project folder moved; everything then asks.
    Confirmed {
        id: String,
        digest: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        held: Option<String>,
    },
    /// The working file proposes more authority. Reports use the confirmed copy (or none) until
    /// the owner confirms `changes`.
    Pending {
        id: String,
        digest: Option<String>,
        changes: Vec<String>,
    },
}

/// Broker-resolved identity of one operation, owned so it can travel in a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationFacts {
    pub command: String,
    pub risk: Risk,
    pub app: Option<String>,
    pub provider: String,
    pub provider_version: Option<String>,
    pub typed: bool,
    pub path: Option<String>,
    pub effects: BTreeSet<Effect>,
}

impl OperationFacts {
    pub fn request(&self) -> ProjectRequest<'_> {
        ProjectRequest {
            command: &self.command,
            risk: self.risk,
            app: self.app.as_deref(),
            provider: &self.provider,
            provider_version: self.provider_version.as_deref(),
            typed: self.typed,
            path: self.path.as_deref(),
            effects: &self.effects,
        }
    }

    /// Copy a broker-resolved request.
    pub fn from_request(request: &ProjectRequest<'_>) -> Self {
        Self {
            command: request.command.to_string(),
            risk: request.risk,
            app: request.app.map(str::to_string),
            provider: request.provider.to_string(),
            provider_version: request.provider_version.map(str::to_string),
            typed: request.typed,
            path: request.path.map(str::to_string),
            effects: request.effects.clone(),
        }
    }
}

/// Whether running an operation needs a real, unlocked desktop with nobody else using it:
/// accessibility and pixel routes, and effects that move input, focus or read the screen.
pub fn needs_interactive_desktop(route_level: Option<&str>, effects: &BTreeSet<Effect>) -> bool {
    matches!(route_level, Some("accessibility" | "pixel_input"))
        || effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::PointerInput
                    | Effect::KeyboardInput
                    | Effect::TakeFocus
                    | Effect::Clipboard
                    | Effect::HandOverImage
            )
        })
}

/// What Semwright can promise about a step, with the words shown to the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GuaranteeReport {
    pub level: Guarantee,
    pub label: &'static str,
    pub explanation: &'static str,
}

impl From<Guarantee> for GuaranteeReport {
    fn from(level: Guarantee) -> Self {
        Self {
            level,
            label: level.label(),
            explanation: level.explanation(),
        }
    }
}

/// The broker's decision for one operation, exactly as execution takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDecision {
    pub global: Decision,
    /// The project layer, when the session works in a project.
    pub project: Option<Outcome>,
    pub combined: Decision,
}

/// One step of a plan, as the broker resolved it without executing anything.
#[derive(Debug, Clone)]
pub struct PlannedStep {
    pub index: usize,
    pub command: String,
    /// An alternative or a step the caller marked optional. It never makes a plan incompatible.
    pub optional: bool,
    /// What the project policy sees of the step, when the session works in a project.
    pub facts: Option<OperationFacts>,
    /// The decision execution would reach. `None` when the broker cannot decide before
    /// execution, for example because the route still needs a live reference.
    pub decision: Option<StepDecision>,
    /// Why `decision` is missing.
    pub unresolved: Option<String>,
    /// What Semwright can promise about the step, when the broker resolved it.
    pub guarantee: Option<Guarantee>,
    /// Route level name from route planning, when the step was planned.
    pub route_level: Option<String>,
}

/// Where a step lands in a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    /// Runs without a question under the current policies.
    Allowed,
    /// A required step that would ask the owner. Only these are proposed by default.
    Needed,
    /// An optional step or alternative that would ask the owner.
    Optional,
    /// Refused by the global or the project policy. No approval lets it through.
    Forbidden,
    /// Cannot be decided before execution.
    Unknown,
}

/// How a step that asks could stop asking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    /// The owner may remember this decision for the project.
    pub rememberable: bool,
    /// The exact scope of the rule that would be saved, as the approval card shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Why it cannot be remembered, when it cannot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asks_every_time: Option<String>,
}

/// The result for one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub command: String,
    pub bucket: Bucket,
    pub optional: bool,
    pub reason: String,
    /// The part of the project policy that decided, when it had a say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The remembered rule that allows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guarantee: Option<GuaranteeReport>,
    pub interactive_desktop: bool,
}

/// Whether a plan can run as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Compatible {
    /// Every required step runs without a question.
    Yes,
    /// No required step is refused, but some ask or cannot be decided yet.
    Partially,
    /// A required step is refused.
    No,
}

/// What `permissions check` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckReport {
    pub policy: PolicyState,
    pub compatible: Compatible,
    pub needed: Vec<usize>,
    pub optional: Vec<usize>,
    pub forbidden: Vec<usize>,
    pub unknown: Vec<usize>,
    pub allowed: Vec<usize>,
    /// Some step needs a real, unlocked desktop.
    pub needs_interactive_desktop: bool,
    /// Steps that need it.
    pub interactive_steps: Vec<usize>,
    pub steps: Vec<StepReport>,
    pub note: &'static str,
    /// Semwright governs only what goes through it.
    pub integrated_notice: &'static str,
}

fn proposal(facts: Option<&OperationFacts>) -> Proposal {
    let Some(facts) = facts else {
        return Proposal {
            rememberable: false,
            rule: None,
            asks_every_time: Some(
                "This project has no permission policy yet, so nothing can be remembered for it"
                    .into(),
            ),
        };
    };
    match Rule::from_request(&facts.request(), "proposed", "permissions check", 0) {
        Ok(rule) => Proposal {
            rememberable: true,
            rule: Some(rule.describe()),
            asks_every_time: None,
        },
        Err(error) => Proposal {
            rememberable: false,
            rule: None,
            asks_every_time: Some(error.message),
        },
    }
}

fn global_reason(decision: &Decision) -> &'static str {
    match decision {
        Decision::Allow => "The global policy allows it",
        Decision::Deny(reason) => reason,
        Decision::RequireConfirmation => "The global policy asks before this operation",
    }
}

/// Sort the steps of a plan by what they need. Pure: same inputs, same report.
pub fn check(state: PolicyState, steps: &[PlannedStep]) -> Result<CheckReport> {
    if steps.is_empty() || steps.len() > MAX_CHECK_STEPS {
        return Err(Error::invalid(format!(
            "A permissions check takes between 1 and {MAX_CHECK_STEPS} steps"
        )));
    }
    let mut reports = Vec::with_capacity(steps.len());
    for step in steps {
        let interactive = needs_interactive_desktop(
            step.route_level.as_deref(),
            step.facts
                .as_ref()
                .map(|facts| &facts.effects)
                .unwrap_or(&BTreeSet::new()),
        );
        let mut report = StepReport {
            index: step.index,
            command: step.command.clone(),
            bucket: Bucket::Unknown,
            optional: step.optional,
            reason: String::new(),
            source: None,
            rule: None,
            proposal: None,
            guarantee: step.guarantee.map(GuaranteeReport::from),
            interactive_desktop: interactive,
        };
        match &step.decision {
            Some(decision) => {
                let outcome = decision.project.as_ref();
                report.source = outcome.map(|outcome| outcome.source.clone());
                report.rule = outcome.and_then(Outcome::rule).map(str::to_string);
                let project_reason = outcome.map(|outcome| outcome.reason.clone());
                match &decision.combined {
                    Decision::Allow => {
                        report.bucket = Bucket::Allowed;
                        report.reason = project_reason
                            .unwrap_or_else(|| global_reason(&decision.global).into());
                    }
                    Decision::Deny(reason) => {
                        report.bucket = Bucket::Forbidden;
                        report.reason = match &decision.global {
                            Decision::Deny(global) => (*global).to_string(),
                            _ => project_reason.unwrap_or_else(|| (*reason).into()),
                        };
                    }
                    Decision::RequireConfirmation => {
                        report.bucket = if step.optional {
                            Bucket::Optional
                        } else {
                            Bucket::Needed
                        };
                        report.reason = match outcome {
                            Some(outcome) if outcome.verdict == Verdict::Ask => {
                                outcome.reason.clone()
                            }
                            _ => global_reason(&decision.global).into(),
                        };
                        report.proposal = Some(proposal(step.facts.as_ref()));
                    }
                }
            }
            None => {
                report.reason = step.unresolved.clone().unwrap_or_else(|| {
                    "What this step would touch is only known when it runs".into()
                });
            }
        }
        reports.push(report);
    }
    let pick = |bucket: Bucket| {
        reports
            .iter()
            .filter(|report| report.bucket == bucket)
            .map(|report| report.index)
            .collect::<Vec<_>>()
    };
    let required = |bucket: Bucket| {
        reports
            .iter()
            .any(|report| !report.optional && report.bucket == bucket)
    };
    let compatible = if required(Bucket::Forbidden) {
        Compatible::No
    } else if required(Bucket::Needed) || required(Bucket::Unknown) {
        Compatible::Partially
    } else {
        Compatible::Yes
    };
    let interactive_steps: Vec<usize> = reports
        .iter()
        .filter(|report| report.interactive_desktop)
        .map(|report| report.index)
        .collect();
    Ok(CheckReport {
        policy: state,
        compatible,
        needed: pick(Bucket::Needed),
        optional: pick(Bucket::Optional),
        forbidden: pick(Bucket::Forbidden),
        unknown: pick(Bucket::Unknown),
        allowed: pick(Bucket::Allowed),
        needs_interactive_desktop: !interactive_steps.is_empty(),
        interactive_steps,
        steps: reports,
        note: OWNER_ONLY,
        integrated_notice: INTEGRATED_NOTICE,
    })
}

/// One layer of a decision, for `permissions explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Layer {
    pub layer: &'static str,
    pub verdict: Verdict,
    pub reason: String,
}

/// What `permissions explain` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Explanation {
    pub command: String,
    pub policy: PolicyState,
    /// What would happen now.
    pub decision: Verdict,
    pub reason: String,
    /// Each layer in the order the broker applies them. The strictest wins; a project can never
    /// lift a global denial.
    pub layers: Vec<Layer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// The smallest owner change that would let it through, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolve: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guarantee: Option<GuaranteeReport>,
    pub interactive_desktop: bool,
    pub note: &'static str,
    pub integrated_notice: &'static str,
}

fn verdict_of(decision: &Decision) -> Verdict {
    match decision {
        Decision::Allow => Verdict::Allow,
        Decision::Deny(_) => Verdict::Deny,
        Decision::RequireConfirmation => Verdict::Ask,
    }
}

/// Explain the broker's decision for one operation.
pub fn explain(
    state: PolicyState,
    command: &str,
    facts: Option<&OperationFacts>,
    decision: &StepDecision,
    route_level: Option<&str>,
    guarantee: Option<Guarantee>,
) -> Explanation {
    let StepDecision {
        global,
        project,
        combined,
    } = decision;
    let outcome = project.as_ref();
    let mut layers = vec![Layer {
        layer: "global",
        verdict: verdict_of(global),
        reason: global_reason(global).into(),
    }];
    match outcome {
        Some(outcome) => layers.push(Layer {
            layer: "project",
            verdict: outcome.verdict,
            reason: outcome.reason.clone(),
        }),
        None => layers.push(Layer {
            layer: "project",
            verdict: verdict_of(global),
            reason: "This session works in no project; only the global policy applies".into(),
        }),
    }
    let verdict = verdict_of(combined);
    let sensitive = facts.is_some_and(|facts| facts.risk.sensitive());
    let reason = match (combined, outcome, global) {
        (Decision::Deny(_), _, Decision::Deny(reason)) => {
            format!("{reason}. A project policy cannot lift a denial of the global policy")
        }
        (Decision::RequireConfirmation, Some(outcome), _)
            if outcome.verdict == Verdict::Allow && sensitive =>
        {
            "This class of operation asks every time, whatever the project allows".into()
        }
        // Both layers allow the command, so what asks is the file already in its place.
        (Decision::RequireConfirmation, outcome, Decision::Allow)
            if outcome.is_none_or(|outcome| outcome.verdict == Verdict::Allow) =>
        {
            "It would replace a file that already exists, and the owner decides about that".into()
        }
        (_, Some(outcome), _) if outcome.verdict != Verdict::Allow || verdict == Verdict::Allow => {
            outcome.reason.clone()
        }
        _ => global_reason(global).into(),
    };
    let resolve = match (combined, global) {
        (Decision::Allow, _) => None,
        (_, Decision::Deny(_)) => Some(
            "Only the owner's global Semwright configuration can allow this; no project setting can"
                .into(),
        ),
        _ => outcome.and_then(|outcome| outcome.resolve.clone()),
    };
    let proposal = (*combined == Decision::RequireConfirmation).then(|| proposal(facts));
    let empty = BTreeSet::new();
    Explanation {
        command: command.to_string(),
        policy: state,
        decision: verdict,
        reason,
        layers,
        source: outcome.map(|outcome| outcome.source.clone()),
        rule: outcome.and_then(Outcome::rule).map(str::to_string),
        resolve,
        proposal,
        guarantee: guarantee.map(GuaranteeReport::from),
        interactive_desktop: needs_interactive_desktop(
            route_level,
            facts.map_or(&empty, |facts| &facts.effects),
        ),
        note: OWNER_ONLY,
        integrated_notice: INTEGRATED_NOTICE,
    }
}

/// One application row in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppRow {
    pub app: String,
    pub look: Setting,
    pub edit: Setting,
    /// The approved program, when the platform can name one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

/// One effect row in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EffectRow {
    pub effect: Effect,
    pub label: &'static str,
    pub setting: Setting,
}

/// One remembered rule in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleEntry {
    pub id: String,
    pub state: RuleState,
    /// The exact scope, built from the fields that decide what the rule covers.
    pub scope: String,
    pub provider: String,
    pub commands: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub origin: String,
    pub created: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used: Option<u64>,
    pub uses: u64,
    /// Active but unused for [`REVIEW_AFTER_DAYS`] days: a candidate to revoke.
    pub unused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped_because: Option<String>,
}

/// What `permissions list` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listing {
    pub policy: PolicyState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    pub apps: Vec<AppRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_apps: Option<AppRow>,
    pub effects: Vec<EffectRow>,
    pub never: Vec<String>,
    pub rules: Vec<RuleEntry>,
    pub note: &'static str,
    pub integrated_notice: &'static str,
}

/// List a policy for review, with usage. `now` is Unix seconds.
pub fn list(state: PolicyState, policy: Option<&ProjectPolicy>, now: u64) -> Listing {
    let Some(policy) = policy else {
        return Listing {
            policy: state,
            name: None,
            root: None,
            apps: Vec::new(),
            other_apps: None,
            effects: Vec::new(),
            never: Vec::new(),
            rules: Vec::new(),
            note: OWNER_ONLY,
            integrated_notice: INTEGRATED_NOTICE,
        };
    };
    let unused: BTreeSet<&str> = policy
        .unused_rules(now, REVIEW_AFTER_DAYS)
        .into_iter()
        .map(|rule| rule.id.as_str())
        .collect();
    Listing {
        policy: state,
        name: Some(policy.name.clone()),
        root: Some(policy.root.clone()),
        apps: policy
            .apps
            .iter()
            .map(|(app, access)| AppRow {
                app: app.clone(),
                look: access.look,
                edit: access.edit,
                executable: access.executable.clone(),
            })
            .collect(),
        other_apps: Some(AppRow {
            app: "other applications".into(),
            look: policy.other_apps.look,
            edit: policy.other_apps.edit,
            executable: None,
        }),
        effects: policy
            .effects
            .iter()
            .map(|(effect, setting)| EffectRow {
                effect: *effect,
                label: effect.label(),
                setting: *setting,
            })
            .collect(),
        never: policy.never.iter().map(|never| never.label()).collect(),
        rules: policy
            .rules
            .iter()
            .map(|rule| RuleEntry {
                id: rule.id.clone(),
                state: rule.state,
                scope: rule.describe(),
                provider: rule.provider.clone(),
                commands: rule.commands.iter().cloned().collect(),
                app: rule.app.clone(),
                folder: rule.folder.clone(),
                origin: rule.origin.clone(),
                created: rule.created,
                last_used: rule.last_used,
                uses: rule.uses,
                unused: unused.contains(rule.id.as_str()),
                stopped_because: rule.stopped_because.clone(),
            })
            .collect(),
        note: OWNER_ONLY,
        integrated_notice: INTEGRATED_NOTICE,
    }
}

/// How `permissions revoke` narrows a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Narrowing {
    /// Remove the rule for good.
    #[default]
    Revoke,
    /// Keep it listed but stop it; only the owner can make it apply again.
    Suspend,
}

/// Upper bound for rules in one revoke request.
pub const MAX_REVOKE: usize = 64;

/// Check a revoke request against `policy` before the broker applies it: every rule must exist,
/// and the result must only remove authority. Returns the rules in request order, without
/// duplicates. Suspending an already stopped rule is accepted and changes nothing.
pub fn narrowing_targets<'a>(
    policy: &'a ProjectPolicy,
    rules: &[String],
    how: Narrowing,
) -> Result<Vec<&'a Rule>> {
    if rules.is_empty() || rules.len() > MAX_REVOKE {
        return Err(Error::invalid(format!(
            "Name between 1 and {MAX_REVOKE} project rules"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    for id in rules {
        if !seen.insert(id.as_str()) {
            continue;
        }
        let rule = policy
            .rules
            .iter()
            .find(|rule| &rule.id == id)
            .ok_or_else(|| Error::invalid(format!("No project rule named {id}")))?;
        targets.push(rule);
    }
    // Defence in depth: the narrowed copy must not widen anything.
    let mut narrowed = policy.clone();
    for rule in &targets {
        match how {
            Narrowing::Revoke => {
                narrowed.revoke(&rule.id)?;
            }
            Narrowing::Suspend if rule.state == RuleState::Active => {
                narrowed.suspend(&rule.id, "Suspended on request")?;
            }
            Narrowing::Suspend => {}
        }
    }
    if policy
        .changes_to(&narrowed)
        .iter()
        .any(|change| change.widens)
    {
        return Err(Error::invalid(
            "This request would add authority; only the owner can do that",
        ));
    }
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Never, TaskLimit, combine};

    fn policy() -> ProjectPolicy {
        ProjectPolicy::start_working(
            "robotgame",
            "RobotGame",
            "/projects/robotgame",
            ["org.blender.Blender".to_string()],
        )
        .unwrap()
    }

    fn state() -> PolicyState {
        PolicyState::Confirmed {
            id: "robotgame".into(),
            digest: policy().digest().unwrap(),
            held: None,
        }
    }

    fn facts(command: &str, risk: Risk, effects: &[Effect]) -> OperationFacts {
        OperationFacts {
            command: command.into(),
            risk,
            app: Some("org.blender.Blender".into()),
            provider: "driver:blender".into(),
            provider_version: Some("1.1.0".into()),
            typed: true,
            path: Some("scenes/robot.blend".into()),
            effects: effects.iter().copied().collect(),
        }
    }

    /// What the broker decides, for tests: the project layer evaluated and combined.
    fn decided(
        policy: Option<&ProjectPolicy>,
        task: Option<&TaskLimit>,
        facts: &OperationFacts,
        global: Decision,
    ) -> StepDecision {
        match policy {
            Some(policy) => {
                let outcome = policy.evaluate(&facts.request(), task);
                StepDecision {
                    combined: combine(&global, &outcome, facts.risk),
                    global,
                    project: Some(outcome),
                }
            }
            None => StepDecision {
                combined: global.clone(),
                global,
                project: None,
            },
        }
    }

    fn step_in(
        policy: Option<&ProjectPolicy>,
        task: Option<&TaskLimit>,
        index: usize,
        facts: OperationFacts,
        global: Decision,
    ) -> PlannedStep {
        PlannedStep {
            index,
            command: facts.command.clone(),
            optional: false,
            decision: Some(decided(policy, task, &facts, global)),
            facts: policy.map(|_| facts),
            unresolved: None,
            route_level: Some("native".into()),
            guarantee: Some(Guarantee::TypedOperation),
        }
    }

    fn step(index: usize, facts: OperationFacts, global: Decision) -> PlannedStep {
        step_in(Some(&policy()), None, index, facts, global)
    }

    #[test]
    fn check_sorts_steps_into_buckets() {
        let mut optional = step(
            3,
            facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]),
            Decision::Allow,
        );
        optional.optional = true;
        let steps = [
            step(
                0,
                facts("light.add", Risk::MutatingReversible, &[]),
                Decision::Allow,
            ),
            step(
                1,
                facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]),
                Decision::Allow,
            ),
            step(
                2,
                facts("scene.export", Risk::Mutating, &[Effect::OutsideProject]),
                Decision::Allow,
            ),
            optional,
            PlannedStep {
                index: 4,
                command: "ui.invoke".into(),
                optional: false,
                facts: None,
                decision: None,
                unresolved: Some("Needs a live reference".into()),
                route_level: Some("accessibility".into()),
                guarantee: None,
            },
            step(
                5,
                facts("light.add", Risk::MutatingReversible, &[]),
                Decision::Deny("Required capability is not granted to this broker session"),
            ),
        ];
        let report = check(state(), &steps).unwrap();
        assert_eq!(report.allowed, vec![0]);
        assert_eq!(report.needed, vec![1]);
        assert_eq!(report.forbidden, vec![2, 5]);
        assert_eq!(report.optional, vec![3]);
        assert_eq!(report.unknown, vec![4]);
        assert_eq!(report.compatible, Compatible::No);
        assert!(report.needs_interactive_desktop);
        assert_eq!(report.interactive_steps, vec![4]);
        let proposal = report.steps[1].proposal.as_ref().unwrap();
        assert!(proposal.rememberable);
        assert!(
            proposal
                .rule
                .as_ref()
                .unwrap()
                .contains("only inside scenes/")
        );
        assert_eq!(report.steps[4].reason, "Needs a live reference");
        assert_eq!(
            report.steps[5].reason,
            "Required capability is not granted to this broker session"
        );
    }

    #[test]
    fn a_question_both_layers_would_skip_is_explained_by_the_file_in_its_place() {
        let explanation = explain(
            PolicyState::Missing,
            "filesystem.write",
            None,
            &StepDecision {
                global: Decision::Allow,
                project: None,
                combined: Decision::RequireConfirmation,
            },
            None,
            None,
        );
        assert_eq!(explanation.decision, Verdict::Ask);
        assert!(explanation.reason.contains("already exists"));
    }

    #[test]
    fn check_reports_the_broker_decision_without_evaluating_again() {
        // The broker may be stricter than the policy rows, for example when it cannot place a
        // change inside the project. The report must follow the broker, not the rows.
        let facts = facts("light.add", Risk::MutatingReversible, &[]);
        let capped = PlannedStep {
            index: 0,
            command: facts.command.clone(),
            optional: false,
            decision: Some(StepDecision {
                global: Decision::Allow,
                project: Some(Outcome {
                    verdict: Verdict::Ask,
                    source: Source::Effect(Effect::OutsideProject),
                    reason: "Semwright cannot confirm that this change stays inside the project"
                        .into(),
                    resolve: None,
                }),
                combined: Decision::RequireConfirmation,
            }),
            facts: Some(facts),
            unresolved: None,
            route_level: Some("native".into()),
            guarantee: None,
        };
        let report = check(state(), &[capped]).unwrap();
        assert_eq!(report.needed, vec![0]);
        assert!(report.steps[0].reason.contains("inside the project"));
    }

    #[test]
    fn check_reports_partial_and_full_compatibility() {
        let allowed = step(
            0,
            facts("light.add", Risk::MutatingReversible, &[]),
            Decision::Allow,
        );
        let report = check(state(), std::slice::from_ref(&allowed)).unwrap();
        assert_eq!(report.compatible, Compatible::Yes);
        assert!(!report.needs_interactive_desktop);
        let asks = step(
            1,
            facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]),
            Decision::Allow,
        );
        let report = check(state(), &[allowed, asks]).unwrap();
        assert_eq!(report.compatible, Compatible::Partially);
    }

    #[test]
    fn sensitive_and_non_delegable_steps_are_not_rememberable() {
        let mut open = policy();
        open.effects.clear();
        let steps = [
            step_in(
                Some(&open),
                None,
                0,
                facts("object.delete", Risk::Destructive, &[]),
                Decision::RequireConfirmation,
            ),
            step_in(
                Some(&open),
                None,
                1,
                facts("script.run", Risk::Mutating, &[Effect::RunCode]),
                Decision::Allow,
            ),
        ];
        let report = check(state(), &steps).unwrap();
        assert_eq!(report.needed, vec![0, 1]);
        for step in &report.steps {
            let proposal = step.proposal.as_ref().unwrap();
            assert!(!proposal.rememberable, "{}", step.command);
            assert!(proposal.rule.is_none());
            assert!(proposal.asks_every_time.is_some());
        }
    }

    #[test]
    fn a_project_never_turns_a_global_question_on_a_sensitive_step_into_allow() {
        let mut open = policy();
        open.effects.clear();
        let facts = facts("secret.read", Risk::SecretAccess, &[]);
        let decision = decided(Some(&open), None, &facts, Decision::RequireConfirmation);
        let explanation = explain(
            state(),
            &facts.command,
            Some(&facts),
            &decision,
            Some("native"),
            Some(Guarantee::TypedOperation),
        );
        assert_eq!(explanation.decision, Verdict::Ask);
    }

    #[test]
    fn check_without_a_project_uses_the_global_decision() {
        let steps = [
            step_in(
                None,
                None,
                0,
                facts("light.add", Risk::MutatingReversible, &[]),
                Decision::Allow,
            ),
            step_in(
                None,
                None,
                1,
                facts("light.add", Risk::MutatingReversible, &[]),
                Decision::RequireConfirmation,
            ),
        ];
        let report = check(PolicyState::Missing, &steps).unwrap();
        assert_eq!(report.allowed, vec![0]);
        assert_eq!(report.needed, vec![1]);
        let proposal = report.steps[1].proposal.as_ref().unwrap();
        assert!(!proposal.rememberable);
    }

    #[test]
    fn check_reports_a_task_limit_refusal() {
        let limit = TaskLimit {
            read_only: true,
            ..TaskLimit::default()
        };
        let policy = policy();
        let steps = [step_in(
            Some(&policy),
            Some(&limit),
            0,
            facts("light.add", Risk::MutatingReversible, &[]),
            Decision::Allow,
        )];
        let report = check(state(), &steps).unwrap();
        assert_eq!(report.forbidden, vec![0]);
        assert_eq!(report.steps[0].source, Some(Source::TaskLimit));
    }

    #[test]
    fn check_bounds_its_input() {
        assert!(check(state(), &[]).is_err());
        let one = step(
            0,
            facts("light.add", Risk::MutatingReversible, &[]),
            Decision::Allow,
        );
        let many = vec![one; MAX_CHECK_STEPS + 1];
        assert!(check(state(), &many).is_err());
    }

    #[test]
    fn explain_names_every_layer_and_who_can_resolve() {
        let policy = policy();
        let ask = facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]);
        let decision = decided(Some(&policy), None, &ask, Decision::Allow);
        let explanation = explain(
            state(),
            &ask.command,
            Some(&ask),
            &decision,
            Some("native"),
            None,
        );
        assert_eq!(explanation.decision, Verdict::Ask);
        assert_eq!(explanation.layers.len(), 2);
        assert_eq!(explanation.layers[0].verdict, Verdict::Allow);
        assert_eq!(explanation.layers[1].verdict, Verdict::Ask);
        assert_eq!(explanation.source, Some(Source::Effect(Effect::ModifyFile)));
        assert!(explanation.resolve.is_some());
        assert!(explanation.proposal.unwrap().rememberable);
        assert_eq!(explanation.note, OWNER_ONLY);

        let light = facts("light.add", Risk::MutatingReversible, &[]);
        let denied = decided(
            Some(&policy),
            None,
            &light,
            Decision::Deny("Required capability is not granted to this broker session"),
        );
        let global_deny = explain(state(), &light.command, Some(&light), &denied, None, None);
        assert_eq!(global_deny.decision, Verdict::Deny);
        assert!(global_deny.reason.contains("cannot lift"));
        assert!(global_deny.resolve.unwrap().contains("global"));
        assert!(global_deny.proposal.is_none());
    }

    #[test]
    fn explain_names_the_rule_that_allows() {
        let mut policy = policy();
        let ask = facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]);
        policy
            .remember(Rule::from_request(&ask.request(), "r1", "card", 10).unwrap())
            .unwrap();
        let decision = decided(Some(&policy), None, &ask, Decision::Allow);
        let explanation = explain(
            state(),
            &ask.command,
            Some(&ask),
            &decision,
            Some("native"),
            None,
        );
        assert_eq!(explanation.decision, Verdict::Allow);
        assert_eq!(explanation.rule.as_deref(), Some("r1"));
        assert!(explanation.resolve.is_none());
        assert!(
            explanation
                .reason
                .starts_with("Remembered for this project")
        );
    }

    #[test]
    fn explain_without_a_project_and_on_the_interactive_desktop() {
        let pointer = facts("pointer.click", Risk::Mutating, &[Effect::PointerInput]);
        let decision = decided(Some(&policy()), None, &pointer, Decision::Allow);
        let explanation = explain(
            state(),
            &pointer.command,
            Some(&pointer),
            &decision,
            Some("pixel_input"),
            Some(Guarantee::VisualInteraction),
        );
        assert!(explanation.interactive_desktop);
        assert_eq!(explanation.guarantee.unwrap().label, "Visual interaction");
        let global = decided(None, None, &pointer, Decision::RequireConfirmation);
        let outside = explain(
            PolicyState::Missing,
            "ui.invoke",
            None,
            &global,
            Some("accessibility"),
            None,
        );
        assert_eq!(outside.decision, Verdict::Ask);
        assert!(outside.interactive_desktop);
        assert!(!outside.proposal.unwrap().rememberable);
    }

    #[test]
    fn list_shows_scope_usage_and_unused_rules() {
        let mut policy = policy();
        policy.never.insert(Never::Publish);
        let used = facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]);
        policy
            .remember(Rule::from_request(&used.request(), "used", "card", 0).unwrap())
            .unwrap();
        policy
            .remember(
                Rule::from_request(
                    &facts("light.add", Risk::MutatingReversible, &[]).request(),
                    "idle",
                    "card",
                    0,
                )
                .unwrap(),
            )
            .unwrap();
        let now = REVIEW_AFTER_DAYS * 86_400 + 5;
        policy.record_use("used", now - 1);
        let listing = list(state(), Some(&policy), now);
        assert_eq!(listing.apps.len(), 1);
        assert_eq!(listing.never, vec!["never publish".to_string()]);
        let entry = listing.rules.iter().find(|rule| rule.id == "used").unwrap();
        assert!(!entry.unused);
        assert_eq!(entry.uses, 1);
        assert_eq!(
            entry.scope,
            policy
                .rules
                .iter()
                .find(|rule| rule.id == "used")
                .unwrap()
                .describe()
        );
        assert!(
            listing
                .rules
                .iter()
                .find(|rule| rule.id == "idle")
                .unwrap()
                .unused
        );

        let empty = list(PolicyState::Missing, None, now);
        assert!(empty.rules.is_empty() && empty.name.is_none());
    }

    #[test]
    fn narrowing_requires_existing_rules_and_never_widens() {
        let mut policy = policy();
        let used = facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]);
        policy
            .remember(Rule::from_request(&used.request(), "r1", "card", 0).unwrap())
            .unwrap();
        let targets =
            narrowing_targets(&policy, &["r1".into(), "r1".into()], Narrowing::Revoke).unwrap();
        assert_eq!(targets.len(), 1);
        assert!(narrowing_targets(&policy, &["missing".into()], Narrowing::Revoke).is_err());
        assert!(narrowing_targets(&policy, &[], Narrowing::Suspend).is_err());
        policy.suspend("r1", "owner").unwrap();
        // Suspending a stopped rule again is accepted and changes nothing; it never resumes it.
        assert!(narrowing_targets(&policy, &["r1".into()], Narrowing::Suspend).is_ok());
    }

    #[test]
    fn reports_serialize_as_words_only() {
        let report = check(
            state(),
            &[step(
                0,
                facts("scene.save", Risk::Mutating, &[Effect::ModifyFile]),
                Decision::Allow,
            )],
        )
        .unwrap();
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["policy"]["state"], "confirmed");
        assert_eq!(value["steps"][0]["bucket"], "needed");
        // A proposal is words only: no rule object that could be submitted back.
        assert!(value["steps"][0]["proposal"]["rule"].is_string());
        assert_eq!(value["steps"][0]["guarantee"]["level"], "typed_operation");
        assert_eq!(value["integrated_notice"], INTEGRATED_NOTICE);
    }
}
