use crate::{
    ApiSchema, AppIdentity, Digest, EFFECT_CONTRACT_VERSION, EffectOp, EffectTier,
    MAX_EVIDENCE_ITEMS, MAX_EVIDENCE_VALUE_BYTES, MAX_PLAN_OPS, NodeAddress, OperationKey, Result,
    canonical_digest, check, identifier, strict_decode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One bounded fact about an opaque change, such as `vertices: 8 -> 5124`. Values are
/// scalars or strings of at most [`MAX_EVIDENCE_VALUE_BYTES`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvidenceItem {
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
}

/// Structured summary of a subtree the engine could not type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeAddress>,
    pub items: Vec<EvidenceItem>,
    /// True when the adapter had more to say than the item bound allows.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpaqueChange {
    pub op: EffectOp,
    pub evidence: Evidence,
}

/// Per-plan coverage, counted in changes. `unobserved` counts subtrees the adapter
/// could not read completely; they are never reported as unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanCoverage {
    pub typed: u32,
    pub bulk: u32,
    pub opaque: u32,
    pub unobserved: u32,
    pub complete: bool,
}

/// A sealed effect plan: the typed, bulk and opaque tiers that reproduce `target_state`
/// from `base_state`, bound to one schema. `digest` covers every other field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EffectPlan {
    pub contract_version: u32,
    pub plan_id: String,
    pub app: AppIdentity,
    pub schema_digest: Digest,
    pub base_state: Digest,
    /// State reached by replaying only the typed tier on a scratch copy.
    pub typed_state: Digest,
    /// State reached by replaying the typed and bulk tiers on a scratch copy.
    pub replay_state: Digest,
    pub target_state: Digest,
    pub typed: Vec<EffectOp>,
    pub bulk: Vec<EffectOp>,
    pub opaque: Vec<OpaqueChange>,
    pub coverage: PlanCoverage,
    pub digest: Digest,
}

/// Fields of a plan before sealing.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDraft {
    pub plan_id: String,
    pub app: AppIdentity,
    pub schema_digest: Digest,
    pub base_state: Digest,
    pub typed_state: Digest,
    pub replay_state: Digest,
    pub target_state: Digest,
    pub typed: Vec<EffectOp>,
    pub bulk: Vec<EffectOp>,
    pub opaque: Vec<OpaqueChange>,
    pub coverage: PlanCoverage,
}

#[derive(Serialize)]
struct PlanDigestView<'a> {
    contract_version: u32,
    plan_id: &'a str,
    app: &'a AppIdentity,
    schema_digest: &'a Digest,
    base_state: &'a Digest,
    typed_state: &'a Digest,
    replay_state: &'a Digest,
    target_state: &'a Digest,
    typed: &'a [EffectOp],
    bulk: &'a [EffectOp],
    opaque: &'a [OpaqueChange],
    coverage: &'a PlanCoverage,
}

/// Approval line: how many operations share one key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalGroup {
    pub key: OperationKey,
    pub tier: EffectTier,
    pub count: u32,
}

impl EffectPlan {
    /// Seals a draft after validating it against `schema`.
    pub fn seal(draft: PlanDraft, schema: &ApiSchema) -> Result<Self> {
        let mut plan = Self {
            contract_version: EFFECT_CONTRACT_VERSION,
            plan_id: draft.plan_id,
            app: draft.app,
            schema_digest: draft.schema_digest,
            base_state: draft.base_state,
            typed_state: draft.typed_state,
            replay_state: draft.replay_state,
            target_state: draft.target_state,
            typed: draft.typed,
            bulk: draft.bulk,
            opaque: draft.opaque,
            coverage: draft.coverage,
            digest: Digest::of_bytes(b""),
        };
        plan.digest = plan.content_digest()?;
        plan.validate(schema)?;
        Ok(plan)
    }

    pub fn parse(bytes: &[u8], schema: &ApiSchema) -> Result<Self> {
        let plan: Self = strict_decode(bytes)?;
        plan.validate(schema)?;
        Ok(plan)
    }

    pub fn content_digest(&self) -> Result<Digest> {
        canonical_digest(&PlanDigestView {
            contract_version: self.contract_version,
            plan_id: &self.plan_id,
            app: &self.app,
            schema_digest: &self.schema_digest,
            base_state: &self.base_state,
            typed_state: &self.typed_state,
            replay_state: &self.replay_state,
            target_state: &self.target_state,
            typed: &self.typed,
            bulk: &self.bulk,
            opaque: &self.opaque,
            coverage: &self.coverage,
        })
    }

    pub fn validate(&self, schema: &ApiSchema) -> Result<()> {
        check(
            self.contract_version == EFFECT_CONTRACT_VERSION,
            "unsupported effect contract version",
        )?;
        identifier(&self.plan_id, "plan id")?;
        check(
            self.app == schema.app,
            "plan and schema describe different apps",
        )?;
        check(
            self.schema_digest == schema.digest()?,
            "plan was built against a different schema",
        )?;
        check(
            !self.bulk.is_empty() || self.typed_state == self.replay_state,
            "without bulk writes the typed and replay states must coincide",
        )?;
        check(
            self.typed.len() + self.bulk.len() + self.opaque.len() <= MAX_PLAN_OPS,
            "plan exceeds operation limit",
        )?;
        for op in &self.typed {
            check(
                op.tier() == EffectTier::Typed,
                "typed tier holds a non-typed op",
            )?;
            op.validate(schema)?;
        }
        for op in &self.bulk {
            check(
                op.tier() == EffectTier::Bulk,
                "bulk tier holds a non-bulk op",
            )?;
            op.validate(schema)?;
        }
        for change in &self.opaque {
            check(
                change.op.tier() == EffectTier::Opaque,
                "opaque tier holds a non-opaque op",
            )?;
            change.op.validate(schema)?;
            check(
                change.evidence.items.len() <= MAX_EVIDENCE_ITEMS,
                "opaque evidence exceeds item limit",
            )?;
            if let Some(node) = &change.evidence.node {
                node.validate()?;
            }
            for item in &change.evidence.items {
                identifier(&item.field, "evidence field")?;
                for value in [&item.before, &item.after].into_iter().flatten() {
                    check(
                        bounded_evidence_value(value),
                        format!("evidence {} must be a scalar or a short string", item.field),
                    )?;
                }
            }
        }
        let c = self.coverage;
        check(
            c.typed as usize == self.typed.len()
                && c.bulk as usize == self.bulk.len()
                && c.opaque as usize == self.opaque.len(),
            "coverage counts disagree with plan tiers",
        )?;
        // An incomplete read must surface as something to approve, never as a plan
        // that looks fully typed.
        check(
            c.complete == (c.unobserved == 0),
            "coverage completeness disagrees with unobserved count",
        )?;
        check(
            c.complete || !self.opaque.is_empty(),
            "an incomplete plan must carry opaque adoption for what it could not observe",
        )?;
        check(
            self.digest == self.content_digest()?,
            "plan digest does not match content",
        )?;
        Ok(())
    }

    /// The least trusted tier the plan needs. Drives route fidelity.
    pub fn worst_tier(&self) -> EffectTier {
        if !self.opaque.is_empty() || !self.coverage.complete {
            EffectTier::Opaque
        } else if !self.bulk.is_empty() {
            EffectTier::Bulk
        } else {
            EffectTier::Typed
        }
    }

    pub fn is_fully_typed(&self) -> bool {
        self.worst_tier() == EffectTier::Typed
    }

    pub fn requires_challenge(&self) -> bool {
        !self.opaque.is_empty()
    }

    /// Operations grouped by key for the approval prompt, ordered by tier then key.
    pub fn approval_groups(&self, schema: &ApiSchema) -> Result<Vec<ApprovalGroup>> {
        let mut groups: BTreeMap<(EffectTier, OperationKey), u32> = BTreeMap::new();
        let ops = self
            .typed
            .iter()
            .chain(&self.bulk)
            .chain(self.opaque.iter().map(|c| &c.op));
        for op in ops {
            *groups.entry((op.tier(), op.validate(schema)?)).or_default() += 1;
        }
        Ok(groups
            .into_iter()
            .map(|((tier, key), count)| ApprovalGroup { key, tier, count })
            .collect())
    }
}

fn bounded_evidence_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => text.len() <= MAX_EVIDENCE_VALUE_BYTES,
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// Fits an adapter-supplied evidence value into the evidence bound: scalars pass,
/// structures are rendered as compact JSON text, and text is cut at a character
/// boundary. Returns whether anything was cut, so the plan can say it was truncated.
pub fn bound_evidence_value(value: Value) -> (Value, bool) {
    let text = match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => return (value, false),
        Value::String(text) => text,
        structured => structured.to_string(),
    };
    if text.len() <= MAX_EVIDENCE_VALUE_BYTES {
        return (Value::String(text), false);
    }
    const ELLIPSIS: &str = "...";
    let mut end = MAX_EVIDENCE_VALUE_BYTES - ELLIPSIS.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (Value::String(format!("{}{ELLIPSIS}", &text[..end])), true)
}
