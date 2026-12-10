//! Coverage: what fraction of an application's API the adapter types, and whether that
//! typing was proven against the real application.
//!
//! Static coverage comes from the schema alone. Verified coverage comes from the
//! conformance kit, which sets every managed property and exercises every constructor
//! on a disposable document, saves, reopens and observes. Per-plan coverage lives on
//! [`crate::EffectPlan`]; [`EffectPlan::opaque_records`] feeds the audit trail.

use crate::{
    ApiSchema, AppIdentity, ChangeAspect, ConstructorSchema, ContractError, Digest, EffectAdapter,
    EffectOp, EffectPlan, MemberId, MemberIdentity, NodeAddress, ParamValue, PathSegment,
    PropertyClass, Result, StateNode, StateTree, ValueKind, ValueSpec, canonical_digest,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const API_COVERAGE_FORMAT: &str = "api-coverage/v1";

/// Capability tags a driver attaches to its standard effect commands so the broker can
/// discover them without a protocol version change.
pub const EFFECT_CAPABILITY_TAGS: [&str; 5] = [
    "effect:schema",
    "effect:state",
    "effect:plan",
    "effect:apply",
    "effect:coverage",
];

/// Standard effect command name under a driver namespace, e.g. `driver.x.effect.coverage`.
pub fn effect_command(namespace: &str, verb: &str) -> String {
    format!("{namespace}.effect.{verb}")
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CoverageSubject {
    Property,
    Constructor,
    RootConstructor,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    /// Set or constructed, saved, reopened and observed as expected.
    Verified,
    /// Typed by the schema but not exercised (no instance, no distinct value, not run).
    Unverified,
    /// Exercised and the observation contradicted the schema.
    Failed,
    /// Not part of the typed surface (relations, bulk, derived, runtime, sensitive,
    /// unclassified are counted, not verified here).
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverageEntry {
    /// `Type.property`, `Type.collection:constructor` or `root:constructor`.
    pub id: String,
    pub subject: CoverageSubject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<PropertyClass>,
    pub status: VerificationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoverageTotals {
    pub types: u32,
    pub properties: BTreeMap<PropertyClass, u32>,
    pub collections_with_constructor: u32,
    pub collections_without_constructor: u32,
    pub constructors: u32,
    pub verified: u32,
    pub unverified: u32,
    pub failed: u32,
}

/// `api-coverage/v1`: the typed surface of one application build and its verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiCoverage {
    pub format: String,
    pub app: AppIdentity,
    pub schema_digest: Digest,
    pub totals: CoverageTotals,
    pub entries: Vec<CoverageEntry>,
}

/// A difference in typed surface between two coverage reports, ignoring verification.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SurfaceChange {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<(CoverageSubject, Option<PropertyClass>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<(CoverageSubject, Option<PropertyClass>)>,
}

impl ApiCoverage {
    /// Static coverage: every declared member, with managed properties and constructors
    /// `unverified` until the conformance kit runs.
    pub fn from_schema(schema: &ApiSchema) -> Result<Self> {
        schema.validate()?;
        let mut entries = Vec::new();
        let mut totals = CoverageTotals {
            types: schema.types.len() as u32,
            ..CoverageTotals::default()
        };
        for ty in &schema.types {
            for property in &ty.properties {
                *totals.properties.entry(property.class).or_default() += 1;
                let typed = property.class == PropertyClass::Managed;
                entries.push(CoverageEntry {
                    id: format!("{}.{}", ty.id, property.id),
                    subject: CoverageSubject::Property,
                    class: Some(property.class),
                    status: if typed {
                        VerificationStatus::Unverified
                    } else {
                        VerificationStatus::NotApplicable
                    },
                    reason: (!typed).then(|| {
                        property
                            .reason
                            .clone()
                            .unwrap_or_else(|| "outside the typed set-value surface".into())
                    }),
                });
            }
            for collection in &ty.collections {
                if collection.constructors.is_empty() {
                    totals.collections_without_constructor += 1;
                } else {
                    totals.collections_with_constructor += 1;
                }
                for ctor in &collection.constructors {
                    totals.constructors += 1;
                    entries.push(CoverageEntry {
                        id: format!("{}.{}:{}", ty.id, collection.id, ctor.id),
                        subject: CoverageSubject::Constructor,
                        class: None,
                        status: VerificationStatus::Unverified,
                        reason: None,
                    });
                }
            }
        }
        for root in &schema.roots {
            for ctor in &root.constructors {
                totals.constructors += 1;
                entries.push(CoverageEntry {
                    id: format!("{}:{}", root.id, ctor.id),
                    subject: CoverageSubject::RootConstructor,
                    class: None,
                    status: VerificationStatus::Unverified,
                    reason: None,
                });
            }
        }
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        let mut coverage = Self {
            format: API_COVERAGE_FORMAT.into(),
            app: schema.app.clone(),
            schema_digest: schema.digest()?,
            totals,
            entries,
        };
        coverage.recount();
        Ok(coverage)
    }

    fn recount(&mut self) {
        let count = |status| self.entries.iter().filter(|e| e.status == status).count() as u32;
        self.totals.verified = count(VerificationStatus::Verified);
        self.totals.unverified = count(VerificationStatus::Unverified);
        self.totals.failed = count(VerificationStatus::Failed);
    }

    fn mark(&mut self, id: &str, status: VerificationStatus, reason: Option<String>) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.status = status;
            entry.reason = reason;
        }
    }

    pub fn digest(&self) -> Result<Digest> {
        canonical_digest(self)
    }

    /// Typed-surface changes against a golden report. An empty result means the derived
    /// surface is unchanged; anything else needs review before it widens authority.
    pub fn surface_changes(&self, golden: &ApiCoverage) -> Vec<SurfaceChange> {
        let shape =
            |c: &ApiCoverage| -> BTreeMap<String, (CoverageSubject, Option<PropertyClass>)> {
                c.entries
                    .iter()
                    .map(|e| (e.id.clone(), (e.subject, e.class)))
                    .collect()
            };
        let (now, then) = (shape(self), shape(golden));
        let ids: BTreeSet<&String> = now.keys().chain(then.keys()).collect();
        ids.into_iter()
            .filter(|id| now.get(*id) != then.get(*id))
            .map(|id| SurfaceChange {
                id: id.clone(),
                before: then.get(id).copied(),
                after: now.get(id).copied(),
            })
            .collect()
    }
}

/// One opaque change for the audit trail: which type and which aspects fell outside
/// the typed surface. Aggregated over time, these records rank what to type next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpaqueRecord {
    pub app: String,
    pub node_type: String,
    pub aspects: Vec<ChangeAspect>,
    pub sensitive: bool,
}

impl EffectPlan {
    pub fn opaque_records(&self) -> Vec<OpaqueRecord> {
        self.opaque
            .iter()
            .map(|change| {
                let aspects: BTreeSet<ChangeAspect> = change
                    .evidence
                    .items
                    .iter()
                    .filter(|i| i.field == "changes")
                    .filter_map(|i| i.after.as_ref()?.as_array().cloned())
                    .flatten()
                    .filter_map(|c| serde_json::from_value(c.get("aspect")?.clone()).ok())
                    .collect();
                let (node_type, sensitive) = match &change.op {
                    EffectOp::AdoptSubtree {
                        node_type,
                        sensitive,
                        ..
                    } => (node_type.clone(), *sensitive),
                    _ => ("document".to_string(), false),
                };
                OpaqueRecord {
                    app: self.app.id.clone(),
                    node_type,
                    aspects: aspects.into_iter().collect(),
                    sensitive,
                }
            })
            .collect()
    }
}

fn all_addresses(nodes: &[StateNode], out: &mut Vec<NodeAddress>) {
    for node in nodes {
        out.push(node.address.clone());
        all_addresses(&node.children, out);
    }
}

fn instances<'a>(nodes: &'a [StateNode], out: &mut Vec<&'a StateNode>) {
    for node in nodes {
        out.push(node);
        instances(&node.children, out);
    }
}

fn number_matches(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        // Applications commonly store single precision; candidates are exact in f32.
        (Some(x), Some(y)) => (x - y).abs() <= 1e-6 * x.abs().max(1.0),
        _ => a == b,
    }
}

fn values_match(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| values_match(p, q))
        }
        _ => number_matches(a, b),
    }
}

fn in_range(spec: &ValueSpec, n: f64) -> bool {
    spec.min.is_none_or(|m| n >= m) && spec.max.is_none_or(|m| n <= m)
}

/// A value of `kind` under `spec` that differs from `current`, exact in single precision.
fn distinct_scalar(spec: &ValueSpec, kind: ValueKind, current: Option<&Value>) -> Option<Value> {
    let differs = |v: &Value| current.is_none_or(|c| !values_match(c, v));
    let candidates: Vec<Value> = match kind {
        ValueKind::Bool => vec![json!(true), json!(false)],
        ValueKind::Enum => spec.enum_items.iter().map(|e| json!(e)).collect(),
        ValueKind::String => vec![json!("conformance"), json!("conformance-alt")],
        ValueKind::Int => [1i64, 0, 2, -1]
            .into_iter()
            .chain(spec.min.map(|m| m as i64))
            .chain(spec.max.map(|m| m as i64))
            .filter(|n| in_range(spec, *n as f64))
            .map(|n| json!(n))
            .collect(),
        ValueKind::Float => [0.5f64, 0.25, 1.0, 0.0, 2.0, -1.0]
            .into_iter()
            .chain(spec.min)
            .chain(spec.max)
            .filter(|n| in_range(spec, *n))
            .map(|n| json!(n))
            .collect(),
        ValueKind::Array => Vec::new(),
    };
    candidates.into_iter().find(differs)
}

fn distinct_value(spec: &ValueSpec, current: Option<&Value>) -> Option<Value> {
    if spec.kind != ValueKind::Array {
        return distinct_scalar(spec, spec.kind, current);
    }
    let element = spec.element?;
    let first = current
        .and_then(|c| {
            let mut cursor = c;
            while let Value::Array(items) = cursor {
                cursor = items.first()?;
            }
            Some(cursor)
        })
        .cloned();
    let scalar = distinct_scalar(spec, element, first.as_ref())?;
    let mut value = scalar;
    for len in spec.shape.iter().rev() {
        value = Value::Array(vec![value; *len as usize]);
    }
    Some(value)
}

fn sample_argument(spec: &ValueSpec) -> Option<Value> {
    distinct_scalar(spec, spec.kind, None)
}

/// Arguments for the required parameters of `ctor`, or the first parameter for which
/// none is available.
fn sample_arguments(
    schema: &ApiSchema,
    ctor: &ConstructorSchema,
    nodes: &[&StateNode],
) -> std::result::Result<BTreeMap<String, ParamValue>, String> {
    let mut params = BTreeMap::new();
    for param in ctor.params.iter().filter(|p| p.required) {
        let argument = match (&param.value, &param.reference) {
            (Some(spec), _) => sample_argument(spec).map(ParamValue::Value),
            (None, Some(target)) => nodes
                .iter()
                .find(|n| schema.is_subtype(&n.kind, target))
                .map(|n| ParamValue::Reference(n.address.clone())),
            _ => None,
        };
        params.insert(param.id.clone(), argument.ok_or_else(|| param.id.clone())?);
    }
    Ok(params)
}

fn stop_if_uncertain(error: ContractError) -> Result<String> {
    match error {
        ContractError::Unknown(_) => Err(error),
        other => Ok(other.to_string()),
    }
}

async fn reopened_state(adapter: &dyn EffectAdapter, focus: &[NodeAddress]) -> Result<StateTree> {
    adapter.save_and_reopen().await?;
    adapter.state(focus).await
}

/// Runs the conformance kit against `document`, which must be a disposable copy: every
/// check saves into it.
///
/// For each managed property with an instance in the document: set a distinct value,
/// save, reopen, observe. For each constructor: add, save, reopen, observe; then remove
/// if removal is declared. An uncertain adapter outcome stops the kit.
pub async fn run_conformance(adapter: &dyn EffectAdapter, document: &str) -> Result<ApiCoverage> {
    let schema = adapter.schema().await?;
    let mut coverage = ApiCoverage::from_schema(&schema)?;
    adapter.open_scratch(document).await?;
    let probe = adapter.state(&[]).await?;
    let mut everything = Vec::new();
    all_addresses(&probe.nodes, &mut everything);
    let detailed = adapter.state(&everything).await?;
    let mut nodes = Vec::new();
    instances(&detailed.nodes, &mut nodes);

    for ty in &schema.types {
        for property in ty
            .properties
            .iter()
            .filter(|p| p.class == PropertyClass::Managed)
        {
            let id = format!("{}.{}", ty.id, property.id);
            let Some(spec) = &property.value else {
                continue;
            };
            let Some(node) = nodes.iter().find(|n| schema.is_subtype(&n.kind, &ty.id)) else {
                coverage.mark(
                    &id,
                    VerificationStatus::Unverified,
                    Some("no instance in the conformance document".into()),
                );
                continue;
            };
            let current = node.values.as_ref().and_then(|v| v.get(&property.id));
            let Some(value) = distinct_value(spec, current) else {
                coverage.mark(
                    &id,
                    VerificationStatus::Unverified,
                    Some("no distinct value within the declared range".into()),
                );
                continue;
            };
            let op = EffectOp::SetValue {
                node: node.address.clone(),
                node_type: node.kind.clone(),
                property: property.id.clone(),
                value: value.clone(),
            };
            adapter.open_scratch(document).await?;
            if let Err(error) = adapter.apply(&op, document).await {
                let reason = stop_if_uncertain(error)?;
                coverage.mark(&id, VerificationStatus::Failed, Some(reason));
                continue;
            }
            let after = reopened_state(adapter, std::slice::from_ref(&node.address)).await?;
            let observed = after
                .find(&node.address)
                .and_then(|n| n.values.as_ref())
                .and_then(|v| v.get(&property.id))
                .cloned();
            match observed {
                Some(observed) if values_match(&observed, &value) => {
                    coverage.mark(&id, VerificationStatus::Verified, None)
                }
                other => coverage.mark(
                    &id,
                    VerificationStatus::Failed,
                    Some(format!(
                        "set {value} but observed {} after save and reopen",
                        other.map_or_else(|| "nothing".into(), |v| v.to_string())
                    )),
                ),
            }
        }
    }

    for ty in &schema.types {
        for collection in &ty.collections {
            for ctor in &collection.constructors {
                let id = format!("{}.{}:{}", ty.id, collection.id, ctor.id);
                let Some(owner) = nodes.iter().find(|n| schema.is_subtype(&n.kind, &ty.id)) else {
                    coverage.mark(
                        &id,
                        VerificationStatus::Unverified,
                        Some("no owner instance in the conformance document".into()),
                    );
                    continue;
                };
                let params = match sample_arguments(&schema, ctor, &nodes) {
                    Ok(params) => params,
                    Err(param) => {
                        coverage.mark(
                            &id,
                            VerificationStatus::Unverified,
                            Some(format!("no argument available for {param}")),
                        );
                        continue;
                    }
                };
                let collection_ref = crate::CollectionRef {
                    owner: owner.address.clone(),
                    owner_type: owner.kind.clone(),
                    collection: collection.id.clone(),
                };
                let depth = owner.address.path.len();
                let members = |tree: &StateTree| -> Vec<PathSegment> {
                    tree.find(&owner.address)
                        .map(|n| {
                            n.children
                                .iter()
                                .filter(|c| {
                                    matches!(&c.address.path[depth..],
                                        [PathSegment::Field(f), _] if *f == collection.id)
                                })
                                .map(|c| c.address.path[depth + 1].clone())
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let key = format!("conformance_{}", ctor.id);
                let added = EffectOp::AddMember {
                    collection: collection_ref.clone(),
                    constructor: ctor.id.clone(),
                    key: (collection.identity == MemberIdentity::Keyed).then(|| key.clone()),
                    params,
                };
                adapter.open_scratch(document).await?;
                let before = members(&adapter.state(&[]).await?);
                if let Err(error) = adapter.apply(&added, document).await {
                    let reason = stop_if_uncertain(error)?;
                    coverage.mark(&id, VerificationStatus::Failed, Some(reason));
                    continue;
                }
                let after = members(&reopened_state(adapter, &[]).await?);
                let member = match collection.identity {
                    MemberIdentity::Keyed => after
                        .contains(&PathSegment::Member(key.clone()))
                        .then(|| MemberId::Key(key.clone())),
                    MemberIdentity::Positional => (after.len() == before.len() + 1)
                        .then_some(MemberId::Index(before.len() as u32)),
                };
                let Some(member) = member else {
                    coverage.mark(
                        &id,
                        VerificationStatus::Failed,
                        Some("added member was not observed after save and reopen".into()),
                    );
                    continue;
                };
                if !collection.removable {
                    coverage.mark(
                        &id,
                        VerificationStatus::Verified,
                        Some("removal not declared".into()),
                    );
                    continue;
                }
                let removed = EffectOp::RemoveMember {
                    collection: collection_ref,
                    member,
                };
                adapter.open_scratch(document).await?;
                if let Err(error) = adapter.apply(&removed, document).await {
                    let reason = stop_if_uncertain(error)?;
                    coverage.mark(
                        &id,
                        VerificationStatus::Failed,
                        Some(format!("added but not removable: {reason}")),
                    );
                    continue;
                }
                let gone = members(&reopened_state(adapter, &[]).await?);
                if gone.len() == before.len() {
                    coverage.mark(&id, VerificationStatus::Verified, None);
                } else {
                    coverage.mark(
                        &id,
                        VerificationStatus::Failed,
                        Some("removed member was still observed after save and reopen".into()),
                    );
                }
            }
        }
    }

    for root in &schema.roots {
        for ctor in &root.constructors {
            let id = format!("{}:{}", root.id, ctor.id);
            let key = format!("conformance_{}", root.id);
            let address = NodeAddress::document_node(root.id.clone(), key.clone());
            let params = match sample_arguments(&schema, ctor, &nodes) {
                Ok(params) => params,
                Err(param) => {
                    coverage.mark(
                        &id,
                        VerificationStatus::Unverified,
                        Some(format!("no argument available for {param}")),
                    );
                    continue;
                }
            };
            let create = EffectOp::CreateNode {
                root: root.id.clone(),
                key: key.clone(),
                kind: root.element_type.clone(),
                constructor: Some(ctor.id.clone()),
                params,
            };
            adapter.open_scratch(document).await?;
            if let Err(error) = adapter.apply(&create, document).await {
                let reason = stop_if_uncertain(error)?;
                coverage.mark(&id, VerificationStatus::Failed, Some(reason));
                continue;
            }
            if reopened_state(adapter, &[]).await?.find(&address).is_none() {
                coverage.mark(
                    &id,
                    VerificationStatus::Failed,
                    Some("created node was not observed after save and reopen".into()),
                );
                continue;
            }
            if !root.removable {
                coverage.mark(
                    &id,
                    VerificationStatus::Verified,
                    Some("removal not declared".into()),
                );
                continue;
            }
            let remove = EffectOp::RemoveNode {
                root: root.id.clone(),
                key,
                kind: root.element_type.clone(),
            };
            adapter.open_scratch(document).await?;
            match adapter.apply(&remove, document).await {
                Ok(()) if reopened_state(adapter, &[]).await?.find(&address).is_none() => {
                    coverage.mark(&id, VerificationStatus::Verified, None)
                }
                Ok(()) => coverage.mark(
                    &id,
                    VerificationStatus::Failed,
                    Some("removed node was still observed after save and reopen".into()),
                ),
                Err(error) => {
                    let reason = stop_if_uncertain(error)?;
                    coverage.mark(
                        &id,
                        VerificationStatus::Failed,
                        Some(format!("created but not removable: {reason}")),
                    );
                }
            }
        }
    }
    coverage.recount();
    Ok(coverage)
}
