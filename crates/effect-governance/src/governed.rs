//! The two driver commands a governed profile's `adapter` names, in the shape the broker
//! reads them.
//!
//! `governed.propose` calls `<namespace>.effect.plan {base, target}` with two frozen
//! copies of the document and keeps the report; `governed.apply` later sends the
//! report's typed list back to `<namespace>.effect.apply` with the real document's path.
//! [`plan_report`] turns a sealed [`EffectPlan`] into that report, and [`apply_typed`]
//! implements the apply command on top of [`apply_ops`], so a driver built on an
//! [`EffectAdapter`] needs no algorithm of its own.
//!
//! Only the typed tier crosses the broker. `governed.apply` sends no target document,
//! so bulk writes and adoptions, which copy their content from the target, are listed
//! as opaque entries: the owner can still adopt the whole shadow copy, which carries them.

use crate::{
    Digest, EffectAdapter, EffectOp, EffectPlan, Evidence, NodeAddress, Result, apply_ops, check,
    invalid,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Bound on the typed and opaque lists of one report, the limit `governed.propose`
/// declares for each.
pub const MAX_GOVERNED_ENTRIES: usize = 1024;

/// Arguments of `<namespace>.effect.plan`: workspace-relative paths of the frozen base
/// and target copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GovernedPlanInput {
    pub base: String,
    pub target: String,
}

/// Output of `<namespace>.effect.plan`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GovernedPlanReport {
    pub base: String,
    pub target: String,
    /// Typed replay rounds the planner reports. A sealed [`EffectPlan`] does not record
    /// them, so reports built from one carry 0.
    pub rounds: u32,
    /// What `governed.apply` sends back, unchanged, to `<namespace>.effect.apply`.
    pub typed: Vec<EffectOp>,
    pub opaque: Vec<GovernedOpaque>,
    /// State of the base as the plan read it; apply refuses a document that reads otherwise.
    pub base_state: Digest,
    /// State after replaying `typed` alone; apply saves only when it reaches it.
    pub replay_state: Digest,
    pub target_state: Digest,
    /// True only when `typed` alone reproduces the target from complete readings.
    pub fully_typed: bool,
    /// What the adapter never reads, so a change there is invisible to every plan.
    pub not_observed: Vec<String>,
}

/// One change `typed` does not carry, as the owner sees it before adopting the shadow copy.
/// The broker reads `id`, `kind`, and the byte counts of `before` and `after` where present.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GovernedOpaque {
    pub id: OpaqueScope,
    /// The operation name, such as `write_bulk` or `adopt_subtree`.
    pub kind: String,
    pub op: EffectOp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
}

/// What an opaque entry covers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum OpaqueScope {
    Node(NodeAddress),
    Document { whole_document: bool },
}

/// Arguments of `<namespace>.effect.apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GovernedApplyInput {
    /// Workspace-relative path of the real document.
    pub path: String,
    pub typed: Vec<EffectOp>,
    /// `base_state` of the report this apply implements.
    pub expected_base: Digest,
    /// `replay_state` of the report this apply implements.
    pub expected_state: Digest,
}

/// Output of `<namespace>.effect.apply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GovernedApplyReport {
    pub path: String,
    pub applied: usize,
    /// The in-memory result read as `expected_state` before saving.
    pub verified: bool,
    /// The reopened document read as the verified result.
    pub persisted: bool,
    pub observed_state: Digest,
    /// When `persisted` is false: what reads differently after reopening, for drivers
    /// that can tell. [`apply_typed`] leaves it empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_on_save: Vec<String>,
}

fn operation_name(op: &EffectOp) -> &'static str {
    match op {
        EffectOp::SetValue { .. } => "set_value",
        EffectOp::SetRelation { .. } => "set_relation",
        EffectOp::CreateNode { .. } => "create_node",
        EffectOp::RemoveNode { .. } => "remove_node",
        EffectOp::AddMember { .. } => "add_member",
        EffectOp::RemoveMember { .. } => "remove_member",
        EffectOp::MoveMember { .. } => "move_member",
        EffectOp::WriteBulk { .. } => "write_bulk",
        EffectOp::AdoptSubtree { .. } => "adopt_subtree",
        EffectOp::AdoptDocument { .. } => "adopt_document",
    }
}

/// Operations that copy content from the target document, which `governed.apply` never sends.
fn needs_target(op: &EffectOp) -> bool {
    matches!(
        op,
        EffectOp::WriteBulk { .. } | EffectOp::AdoptSubtree { .. } | EffectOp::AdoptDocument { .. }
    )
}

/// The `<namespace>.effect.plan` report for `plan`, planned from `base` to `target`.
///
/// Bulk writes and opaque adoptions become opaque entries, and `replay_state` is the
/// plan's typed state, because that is all a governed apply can reach.
pub fn plan_report(
    plan: &EffectPlan,
    base: &str,
    target: &str,
    not_observed: Vec<String>,
) -> Result<GovernedPlanReport> {
    let mut opaque = Vec::with_capacity(plan.bulk.len() + plan.opaque.len());
    for op in &plan.bulk {
        let EffectOp::WriteBulk { node, .. } = op else {
            return Err(invalid(
                "the bulk tier holds an operation that is not a bulk write",
            ));
        };
        opaque.push(GovernedOpaque {
            id: OpaqueScope::Node(node.clone()),
            kind: operation_name(op).into(),
            op: op.clone(),
            evidence: None,
        });
    }
    for change in &plan.opaque {
        let id = match &change.op {
            EffectOp::AdoptSubtree { node, .. } => OpaqueScope::Node(node.clone()),
            EffectOp::AdoptDocument { .. } => OpaqueScope::Document {
                whole_document: true,
            },
            _ => return Err(invalid("an opaque change is not an adoption")),
        };
        opaque.push(GovernedOpaque {
            id,
            kind: operation_name(&change.op).into(),
            op: change.op.clone(),
            evidence: Some(change.evidence.clone()),
        });
    }
    check(
        plan.typed.len() <= MAX_GOVERNED_ENTRIES && opaque.len() <= MAX_GOVERNED_ENTRIES,
        format!("a governed plan carries at most {MAX_GOVERNED_ENTRIES} typed and opaque entries"),
    )?;
    check(
        !plan.typed.iter().any(needs_target),
        "the typed tier holds an operation that copies from the target",
    )?;
    let fully_typed =
        plan.coverage.complete && opaque.is_empty() && plan.typed_state == plan.target_state;
    Ok(GovernedPlanReport {
        base: base.into(),
        target: target.into(),
        rounds: 0,
        typed: plan.typed.clone(),
        opaque,
        base_state: plan.base_state.clone(),
        replay_state: plan.typed_state.clone(),
        target_state: plan.target_state.clone(),
        fully_typed,
        not_observed,
    })
}

/// `<namespace>.effect.apply`: replays `input.typed` on the document at `input.path`.
///
/// Nothing changes unless the document reads as `expected_base`, nothing is saved unless
/// the result reads as `expected_state`, and persistence is confirmed by reopening.
pub async fn apply_typed(
    adapter: &dyn EffectAdapter,
    input: &GovernedApplyInput,
) -> Result<GovernedApplyReport> {
    check(
        !input.typed.is_empty() && input.typed.len() <= MAX_GOVERNED_ENTRIES,
        format!("a governed apply carries 1..={MAX_GOVERNED_ENTRIES} typed operations"),
    )?;
    check(
        !input.typed.iter().any(needs_target),
        "a governed apply carries typed operations only",
    )?;
    // Typed operations take their values from the operation itself, so the document is its
    // own source: nothing is copied from anywhere else.
    let report = apply_ops(
        adapter,
        &input.path,
        &input.path,
        &input.typed,
        &input.expected_base,
        &input.expected_state,
    )
    .await?;
    Ok(GovernedApplyReport {
        path: input.path.clone(),
        applied: report.applied.len(),
        verified: report.verified,
        persisted: report.persisted,
        observed_state: report.observed_state,
        changed_on_save: Vec::new(),
    })
}
