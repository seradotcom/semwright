//! The effect plan engine: compare two document states, reproduce the difference with
//! typed and bulk operations on a scratch copy, name the residual as opaque adoptions,
//! and apply a sealed plan with base and digest verification.
//!
//! The algorithm lives here once; applications contribute only an [`EffectAdapter`].

use crate::{
    ApiSchema, CollectionRef, CollectionSchema, ContractError, Digest, EffectOp, EffectPlan,
    EffectTier, Evidence, EvidenceItem, MAX_EVIDENCE_ITEMS, MAX_PLAN_OPS, MemberId, NodeAddress,
    OpaqueChange, OperationKey, ParamValue, PathSegment, PlanCoverage, PlanDraft, Result,
    StateNode, StateTree, bound_evidence_value, canonical_digest, check, identifier, invalid,
};
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on typed replay rounds. Each round can only act on what the previous one
/// created, so nested structure needs a few rounds; a bound keeps a non-converging
/// adapter from looping.
pub const MAX_REPLAY_ROUNDS: usize = 4;

/// Document access an application adapter provides.
///
/// Error conventions, which the engine relies on:
/// - `ContractError::Unknown`: the outcome is uncertain. The engine stops and never
///   retries or continues on top of it.
/// - `ContractError::Stale`: the operation no longer applies to the open document.
/// - any other error: the operation was rejected with a known outcome and nothing changed.
#[async_trait]
pub trait EffectAdapter: Send + Sync {
    /// Object model of the application build behind this adapter.
    async fn schema(&self) -> Result<ApiSchema>;
    /// Opens `document` as the working copy, replacing any open one. Nothing is written
    /// to storage until [`EffectAdapter::save_and_reopen`].
    async fn open_scratch(&self, document: &str) -> Result<()>;
    /// Reads the open document. Nodes in `detail` must carry detail; others may carry
    /// digests only.
    async fn state(&self, detail: &[NodeAddress]) -> Result<StateTree>;
    /// Applies one typed or bulk operation to the open document. Bulk payloads are
    /// copied from `source` and verified against the operation's digest by the adapter;
    /// they never pass through the engine.
    async fn apply(&self, op: &EffectOp, source: &str) -> Result<()>;
    /// Adopts opaque content (`AdoptSubtree` or `AdoptDocument`) from `source` into the
    /// open document, verifying the adopted content against the operation's digest.
    async fn adopt(&self, op: &EffectOp, source: &str) -> Result<()>;
    /// Bounded, structured facts about one node of the open document, used as evidence
    /// for opaque changes. Adapters without a summary return nothing.
    async fn summarize(&self, _node: &NodeAddress) -> Result<Vec<EvidenceItem>> {
        Ok(Vec::new())
    }
    /// Saves the open document in place and reads it back from storage.
    async fn save_and_reopen(&self) -> Result<StateTree>;
}

/// What differs at one node.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChangeAspect {
    Added,
    Removed,
    Kind,
    Values,
    Relations,
    Bulk,
    Opaque,
    /// One side was not read completely; equality cannot be claimed.
    Unobserved,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeChange {
    pub address: NodeAddress,
    pub kind: String,
    pub aspect: ChangeAspect,
}

/// Differences between two states, found by walking Merkle digests and descending only
/// where they differ.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateDelta {
    pub changes: Vec<NodeChange>,
}

impl StateDelta {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Addresses whose detail translation needs.
    pub fn detail_requests(&self) -> Vec<NodeAddress> {
        let set: BTreeSet<_> = self
            .changes
            .iter()
            .filter(|c| {
                matches!(
                    c.aspect,
                    ChangeAspect::Added
                        | ChangeAspect::Values
                        | ChangeAspect::Relations
                        | ChangeAspect::Bulk
                )
            })
            .map(|c| c.address.clone())
            .collect();
        set.into_iter().collect()
    }
}

/// Compares `current` with `goal`. Subtrees with equal digests are skipped unless either
/// side was read incompletely, in which case they are reported as unobserved.
pub fn compare(current: &StateTree, goal: &StateTree) -> Result<StateDelta> {
    let mut delta = StateDelta::default();
    let index = |tree: &StateTree| -> BTreeMap<(String, String), usize> {
        tree.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| ((n.address.root.clone(), n.address.key.clone()), i))
            .collect()
    };
    let (ci, gi) = (index(current), index(goal));
    let keys: BTreeSet<_> = ci.keys().chain(gi.keys()).cloned().collect();
    for key in keys {
        walk(
            ci.get(&key).map(|i| &current.nodes[*i]),
            gi.get(&key).map(|i| &goal.nodes[*i]),
            &mut delta.changes,
        )?;
    }
    Ok(delta)
}

fn push(out: &mut Vec<NodeChange>, node: &StateNode, aspect: ChangeAspect) {
    out.push(NodeChange {
        address: node.address.clone(),
        kind: node.kind.clone(),
        aspect,
    });
}

fn walk(
    current: Option<&StateNode>,
    goal: Option<&StateNode>,
    out: &mut Vec<NodeChange>,
) -> Result<()> {
    let (c, g) = match (current, goal) {
        (None, None) => return Ok(()),
        (None, Some(g)) => {
            push(out, g, ChangeAspect::Added);
            return Ok(());
        }
        (Some(c), None) => {
            push(out, c, ChangeAspect::Removed);
            return Ok(());
        }
        (Some(c), Some(g)) => (c, g),
    };
    if c.kind != g.kind {
        push(out, g, ChangeAspect::Kind);
        return Ok(());
    }
    if c.node_digest()? == g.node_digest()? {
        if !(c.subtree_complete() && g.subtree_complete()) {
            push(out, g, ChangeAspect::Unobserved);
        }
        return Ok(());
    }
    if !(c.complete && g.complete) {
        push(out, g, ChangeAspect::Unobserved);
        return Ok(());
    }
    let (cd, gd) = (&c.digests, &g.digests);
    for (differs, aspect) in [
        (cd.values != gd.values, ChangeAspect::Values),
        (cd.relations != gd.relations, ChangeAspect::Relations),
        (cd.bulk != gd.bulk, ChangeAspect::Bulk),
        (cd.opaque != gd.opaque, ChangeAspect::Opaque),
    ] {
        if differs {
            push(out, g, aspect);
        }
    }
    if cd.children != gd.children {
        let by_path = |n: &'_ StateNode| -> BTreeMap<Vec<PathSegment>, usize> {
            n.children
                .iter()
                .enumerate()
                .map(|(i, child)| (child.address.path.clone(), i))
                .collect()
        };
        let (cp, gp) = (by_path(c), by_path(g));
        let paths: BTreeSet<_> = cp.keys().chain(gp.keys()).cloned().collect();
        for path in paths {
            walk(
                cp.get(&path).map(|i| &c.children[*i]),
                gp.get(&path).map(|i| &g.children[*i]),
                out,
            )?;
        }
    }
    Ok(())
}

fn parent_of(address: &NodeAddress) -> Option<(NodeAddress, &[PathSegment])> {
    let n = address.path.len();
    let cut = match address.path.as_slice() {
        [
            ..,
            PathSegment::Field(_),
            PathSegment::Member(_) | PathSegment::Index(_),
        ] => n - 2,
        [.., PathSegment::Field(_)] => n - 1,
        _ => return None,
    };
    Some((
        NodeAddress {
            root: address.root.clone(),
            key: address.key.clone(),
            path: address.path[..cut].to_vec(),
        },
        &address.path[cut..],
    ))
}

fn positional_count(parent: &StateNode, collection: &str) -> u32 {
    let depth = parent.address.path.len();
    parent
        .children
        .iter()
        .filter(|c| {
            matches!(
                &c.address.path[depth..],
                [PathSegment::Field(f), PathSegment::Index(_)] if f == collection
            )
        })
        .count() as u32
}

fn differing<'a, V: PartialEq>(
    current: Option<&'a BTreeMap<String, V>>,
    goal: Option<&'a BTreeMap<String, V>>,
) -> Vec<(&'a String, &'a V)> {
    match (current, goal) {
        (Some(c), Some(g)) => g.iter().filter(|(k, v)| c.get(*k) != Some(*v)).collect(),
        _ => Vec::new(),
    }
}

/// Builds the arguments of a derived constructor from the goal node's detail.
fn constructor_params(
    declared: &CollectionSchema,
    goal: &StateNode,
) -> Option<(String, BTreeMap<String, ParamValue>)> {
    'constructors: for ctor in &declared.constructors {
        let mut params = BTreeMap::new();
        for param in &ctor.params {
            let argument = if param.reference.is_some() {
                goal.relations
                    .as_ref()
                    .and_then(|r| r.get(&param.id))
                    .and_then(Option::as_ref)
                    .map(|target| ParamValue::Reference(target.clone()))
            } else {
                goal.values
                    .as_ref()
                    .and_then(|v| v.get(&param.id))
                    .map(|v| ParamValue::Value(v.clone()))
            };
            match argument {
                Some(argument) => {
                    params.insert(param.id.clone(), argument);
                }
                None if param.required => continue 'constructors,
                None => {}
            }
        }
        return Some((ctor.id.clone(), params));
    }
    None
}

/// Candidate typed operations for one round, in dependency order: creations, then
/// values and relations, then removals. Candidates failing schema validation are
/// dropped and remain in the residual.
pub fn translate_typed(
    schema: &ApiSchema,
    delta: &StateDelta,
    current: &StateTree,
    goal: &StateTree,
) -> Vec<EffectOp> {
    let mut creates = Vec::new();
    let mut appends: BTreeMap<(NodeAddress, String), Vec<(u32, EffectOp)>> = BTreeMap::new();
    let mut sets = Vec::new();
    let mut removes = Vec::new();
    let mut tail_removals: BTreeMap<(NodeAddress, String), Vec<u32>> = BTreeMap::new();
    for change in &delta.changes {
        let address = &change.address;
        match change.aspect {
            ChangeAspect::Added if address.path.is_empty() => {
                let (Some(root), Some(goal_node)) =
                    (schema.root(&address.root), goal.find(address))
                else {
                    continue;
                };
                let Some((constructor, params)) = constructor_params(root, goal_node) else {
                    continue;
                };
                creates.push(EffectOp::CreateNode {
                    root: address.root.clone(),
                    key: address.key.clone(),
                    kind: change.kind.clone(),
                    constructor: Some(constructor),
                    params,
                });
            }
            ChangeAspect::Added => {
                let Some((parent, tail)) = parent_of(address) else {
                    continue;
                };
                let (Some(goal_parent), Some(goal_node)) = (goal.find(&parent), goal.find(address))
                else {
                    continue;
                };
                let (PathSegment::Field(name), Some(member)) = (&tail[0], tail.get(1)) else {
                    continue;
                };
                let collection = CollectionRef {
                    owner: parent.clone(),
                    owner_type: goal_parent.kind.clone(),
                    collection: name.clone(),
                };
                let Some((constructor, params)) = schema
                    .collection(&collection.owner_type, &collection.collection)
                    .and_then(|declared| constructor_params(declared, goal_node))
                else {
                    continue;
                };
                match member {
                    PathSegment::Member(key) => creates.push(EffectOp::AddMember {
                        collection,
                        constructor,
                        key: Some(key.clone()),
                        params,
                    }),
                    PathSegment::Index(index) => {
                        appends.entry((parent, name.clone())).or_default().push((
                            *index,
                            EffectOp::AddMember {
                                collection,
                                constructor,
                                key: None,
                                params,
                            },
                        ))
                    }
                    PathSegment::Field(_) => {}
                }
            }
            ChangeAspect::Removed if address.path.is_empty() => {
                removes.push(EffectOp::RemoveNode {
                    root: address.root.clone(),
                    key: address.key.clone(),
                    kind: change.kind.clone(),
                });
            }
            ChangeAspect::Removed => {
                let Some((parent, tail)) = parent_of(address) else {
                    continue;
                };
                let Some(current_parent) = current.find(&parent) else {
                    continue;
                };
                let PathSegment::Field(name) = &tail[0] else {
                    continue;
                };
                let collection = CollectionRef {
                    owner: parent.clone(),
                    owner_type: current_parent.kind.clone(),
                    collection: name.clone(),
                };
                match tail.get(1) {
                    Some(PathSegment::Member(key)) => removes.push(EffectOp::RemoveMember {
                        collection,
                        member: MemberId::Key(key.clone()),
                    }),
                    Some(PathSegment::Index(index)) => tail_removals
                        .entry((parent, name.clone()))
                        .or_default()
                        .push(*index),
                    _ => {}
                }
            }
            ChangeAspect::Values | ChangeAspect::Relations => {
                let (Some(c), Some(g)) = (current.find(address), goal.find(address)) else {
                    continue;
                };
                if change.aspect == ChangeAspect::Values {
                    for (property, value) in differing(c.values.as_ref(), g.values.as_ref()) {
                        sets.push(EffectOp::SetValue {
                            node: address.clone(),
                            node_type: g.kind.clone(),
                            property: property.clone(),
                            value: value.clone(),
                        });
                    }
                } else {
                    for (property, target) in differing(c.relations.as_ref(), g.relations.as_ref())
                    {
                        sets.push(EffectOp::SetRelation {
                            node: address.clone(),
                            node_type: g.kind.clone(),
                            property: property.clone(),
                            target: target.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    // Positional members are appended only in order at the current end; anything else
    // stays in the residual rather than being guessed as a reorder.
    for ((parent, collection), mut pending) in appends {
        let Some(current_parent) = current.find(&parent) else {
            continue;
        };
        pending.sort_by_key(|(index, _)| *index);
        let end = positional_count(current_parent, &collection);
        let contiguous = pending
            .into_iter()
            .zip(end..)
            .take_while(|((index, _), expected)| index == expected)
            .map(|((_, op), _)| op);
        creates.extend(contiguous);
    }
    for ((parent, collection), mut indices) in tail_removals {
        let Some(current_parent) = current.find(&parent) else {
            continue;
        };
        let count = positional_count(current_parent, &collection);
        indices.sort_unstable_by(|a, b| b.cmp(a));
        let mut last = count;
        for index in indices {
            if index + 1 != last {
                break;
            }
            removes.push(EffectOp::RemoveMember {
                collection: CollectionRef {
                    owner: parent.clone(),
                    owner_type: current_parent.kind.clone(),
                    collection: collection.clone(),
                },
                member: MemberId::Index(index),
            });
            last = index;
        }
    }
    creates
        .into_iter()
        .chain(sets)
        .chain(removes)
        .filter(|op| op.validate(schema).is_ok())
        .collect()
}

/// Bulk channel writes for every channel the goal holds that differs from `current`.
pub fn translate_bulk(
    schema: &ApiSchema,
    delta: &StateDelta,
    current: &StateTree,
    goal: &StateTree,
) -> Vec<EffectOp> {
    let mut ops = Vec::new();
    for change in delta
        .changes
        .iter()
        .filter(|c| c.aspect == ChangeAspect::Bulk)
    {
        let (Some(c), Some(g)) = (current.find(&change.address), goal.find(&change.address)) else {
            continue;
        };
        for (channel, descriptor) in differing(c.bulk.as_ref(), g.bulk.as_ref()) {
            ops.push(EffectOp::WriteBulk {
                node: change.address.clone(),
                node_type: g.kind.clone(),
                channel: channel.clone(),
                dtype: descriptor.dtype,
                shape: descriptor.shape.clone(),
                sha256: descriptor.sha256.clone(),
            });
        }
    }
    ops.into_iter()
        .filter(|op| op.validate(schema).is_ok())
        .collect()
}

fn existing(tree: &StateTree, wanted: &[NodeAddress]) -> Vec<NodeAddress> {
    wanted
        .iter()
        .filter(|a| tree.find(a).is_some())
        .cloned()
        .collect()
}

fn uncertain(error: &ContractError) -> bool {
    matches!(error, ContractError::Unknown(_))
}

/// Applies candidates on the open scratch copy. A candidate that was accepted in an
/// earlier round, or rejected, and is proposed again did not take effect; skipping it
/// lets the loop end instead of cycling, and the difference stays in the residual.
async fn replay(
    adapter: &dyn EffectAdapter,
    candidates: Vec<EffectOp>,
    source: &str,
    accepted: &mut Vec<EffectOp>,
    rejected: &mut Vec<EffectOp>,
) -> Result<bool> {
    let mut progressed = false;
    // Only operations from earlier rounds are compared: positional appends within one
    // round are legitimately identical.
    let earlier = accepted.len();
    for op in candidates {
        if accepted[..earlier].contains(&op) || rejected.contains(&op) {
            continue;
        }
        match adapter.apply(&op, source).await {
            Ok(()) => {
                accepted.push(op);
                progressed = true;
            }
            Err(error) if uncertain(&error) => return Err(error),
            Err(_) => rejected.push(op),
        }
    }
    Ok(progressed)
}

fn document_address(address: &NodeAddress) -> NodeAddress {
    NodeAddress::document_node(address.root.clone(), address.key.clone())
}

fn subtree_sensitive(schema: &ApiSchema, node: &StateNode) -> bool {
    schema.holds_sensitive(&node.kind) || node.children.iter().any(|c| subtree_sensitive(schema, c))
}

fn describe(address: &NodeAddress) -> String {
    let mut text = String::new();
    for segment in &address.path {
        match segment {
            PathSegment::Field(name) => {
                text.push('.');
                text.push_str(name);
            }
            PathSegment::Member(key) => text.push_str(&format!("[{key:?}]")),
            PathSegment::Index(index) => text.push_str(&format!("[{index}]")),
        }
    }
    if text.is_empty() { "self".into() } else { text }
}

/// Names of the properties or channels that differ at one change, when both sides
/// carry detail. Opaque and structural aspects have no named sections.
fn sections(change: &NodeChange, current: &StateTree, goal: &StateTree) -> Vec<String> {
    fn keys<V: PartialEq>(
        a: Option<&BTreeMap<String, V>>,
        b: Option<&BTreeMap<String, V>>,
    ) -> Vec<String> {
        let (Some(a), Some(b)) = (a, b) else {
            return Vec::new();
        };
        a.keys()
            .chain(b.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|k| a.get(*k) != b.get(*k))
            .cloned()
            .collect()
    }
    let (Some(c), Some(g)) = (current.find(&change.address), goal.find(&change.address)) else {
        return Vec::new();
    };
    match change.aspect {
        ChangeAspect::Values => keys(c.values.as_ref(), g.values.as_ref()),
        ChangeAspect::Relations => keys(c.relations.as_ref(), g.relations.as_ref()),
        ChangeAspect::Bulk => keys(c.bulk.as_ref(), g.bulk.as_ref()),
        _ => Vec::new(),
    }
}

/// One item per residual change, named `change.<aspect>` and holding short text such
/// as `.layers[0] Layer: weight`, so the approval prompt shows where the subtree
/// differs and which properties are involved, and audit can count aspects without
/// parsing the text.
fn engine_evidence(
    changes: &[&NodeChange],
    current: &StateTree,
    goal: &StateTree,
) -> Vec<EvidenceItem> {
    changes
        .iter()
        .take(MAX_EVIDENCE_ITEMS / 2)
        .map(|c| {
            let mut text = format!("{} {}", describe(&c.address), c.kind);
            let named = sections(c, current, goal);
            if !named.is_empty() {
                text.push_str(": ");
                text.push_str(&named.join(", "));
            }
            let (after, _) = bound_evidence_value(Value::String(text));
            EvidenceItem {
                field: format!(
                    "{CHANGE_EVIDENCE_PREFIX}{}",
                    json!(c.aspect).as_str().unwrap_or_default()
                ),
                before: None,
                after: Some(after),
            }
        })
        .collect()
}

/// Prefix of engine evidence fields; the rest of the field names the change aspect.
pub const CHANGE_EVIDENCE_PREFIX: &str = "change.";

/// Keeps only adapter facts that fit the evidence contract. Returns whether anything
/// was dropped or cut.
fn bound_summary(items: Vec<EvidenceItem>) -> (Vec<EvidenceItem>, bool) {
    let mut cut = false;
    let mut kept = Vec::new();
    for item in items {
        // Engine change lines own their prefix; an adapter fact cannot pose as one.
        if identifier(&item.field, "evidence field").is_err()
            || item.field.starts_with(CHANGE_EVIDENCE_PREFIX)
        {
            cut = true;
            continue;
        }
        let mut bound = |value: Option<Value>| {
            value.map(|v| {
                let (v, was_cut) = bound_evidence_value(v);
                cut |= was_cut;
                v
            })
        };
        let before = bound(item.before);
        let after = bound(item.after);
        kept.push(EvidenceItem {
            field: item.field,
            before,
            after,
        });
    }
    (kept, cut)
}

fn merge_summaries(before: Vec<EvidenceItem>, after: Vec<EvidenceItem>) -> Vec<EvidenceItem> {
    let mut merged: BTreeMap<String, EvidenceItem> = BTreeMap::new();
    for item in before {
        merged.insert(
            item.field.clone(),
            EvidenceItem {
                field: item.field,
                before: item.before.or(item.after),
                after: None,
            },
        );
    }
    for item in after {
        let entry = merged
            .entry(item.field.clone())
            .or_insert_with(|| EvidenceItem {
                field: item.field.clone(),
                before: None,
                after: None,
            });
        entry.after = item.after.or(item.before);
    }
    merged.into_values().collect()
}

/// Derives the effect plan that turns `base` into `target`.
///
/// Typed candidates are replayed on a scratch copy of `base` until the state stops
/// changing (at most [`MAX_REPLAY_ROUNDS`]); bulk channels are written next. Whatever
/// still differs, or could not be observed, becomes an opaque adoption with evidence.
/// Nothing is saved. On return the adapter holds `target` open.
pub async fn plan(adapter: &dyn EffectAdapter, base: &str, target: &str) -> Result<EffectPlan> {
    let schema = adapter.schema().await?;
    schema.validate()?;
    let schema_digest = schema.digest()?;

    adapter.open_scratch(base).await?;
    let initial = adapter.state(&[]).await?;
    initial.validate(&schema)?;
    adapter.open_scratch(target).await?;
    let probe = adapter.state(&[]).await?;
    let wanted = compare(&initial, &probe)?.detail_requests();
    let goal = adapter.state(&existing(&probe, &wanted)).await?;
    goal.validate(&schema)?;
    let target_state = goal.digest()?;

    adapter.open_scratch(base).await?;
    let mut current = adapter.state(&[]).await?;
    let base_state = current.digest()?;
    check_same(
        &base_state,
        &initial.digest()?,
        "base changed while planning",
    )?;

    let mut typed = Vec::new();
    let mut rejected = Vec::new();
    for _ in 0..MAX_REPLAY_ROUNDS {
        let delta = compare(&current, &goal)?;
        if delta.is_empty() {
            break;
        }
        let detailed = adapter
            .state(&existing(&current, &delta.detail_requests()))
            .await?;
        let candidates = translate_typed(&schema, &delta, &detailed, &goal);
        if candidates.is_empty() {
            break;
        }
        let progressed = replay(adapter, candidates, target, &mut typed, &mut rejected).await?;
        current = adapter.state(&[]).await?;
        if !progressed {
            break;
        }
    }
    let typed_state = current.digest()?;

    let mut bulk = Vec::new();
    let delta = compare(&current, &goal)?;
    if !delta.is_empty() {
        let detailed = adapter
            .state(&existing(&current, &delta.detail_requests()))
            .await?;
        let candidates = translate_bulk(&schema, &delta, &detailed, &goal);
        if !candidates.is_empty() {
            replay(adapter, candidates, target, &mut bulk, &mut rejected).await?;
            current = adapter.state(&[]).await?;
        }
    }
    let replay_state = current.digest()?;

    let residual = compare(&current, &goal)?;
    let residual_detail = adapter
        .state(&existing(&current, &residual.detail_requests()))
        .await?;
    let mut scopes: BTreeMap<NodeAddress, Vec<&NodeChange>> = BTreeMap::new();
    for change in &residual.changes {
        scopes
            .entry(document_address(&change.address))
            .or_default()
            .push(change);
    }
    let unobserved = scopes
        .values()
        .filter(|changes| changes.iter().any(|c| c.aspect == ChangeAspect::Unobserved))
        .count() as u32;
    // A document node that the target no longer holds cannot be adopted as a subtree;
    // the whole document is then the only faithful adoption.
    let whole_document = scopes.keys().any(|scope| goal.find(scope).is_none());
    let mut opaque = Vec::new();
    if whole_document {
        let all: Vec<&NodeChange> = residual.changes.iter().collect();
        opaque.push(OpaqueChange {
            op: EffectOp::AdoptDocument {
                sha256: target_state.clone(),
            },
            evidence: Evidence {
                node: None,
                truncated: all.len() > MAX_EVIDENCE_ITEMS / 2,
                items: engine_evidence(&all, &residual_detail, &goal),
            },
        });
    } else {
        let mut before = BTreeMap::new();
        for scope in scopes.keys() {
            before.insert(scope.clone(), adapter.summarize(scope).await?);
        }
        adapter.open_scratch(target).await?;
        for (scope, changes) in &scopes {
            let Some(node) = goal.find(scope) else {
                return Err(invalid("residual scope vanished from the goal state"));
            };
            let mut items = engine_evidence(changes, &residual_detail, &goal);
            let (summary, cut) = bound_summary(merge_summaries(
                before.remove(scope).unwrap_or_default(),
                adapter.summarize(scope).await?,
            ));
            let room = MAX_EVIDENCE_ITEMS - items.len();
            let truncated = cut || summary.len() > room || changes.len() > MAX_EVIDENCE_ITEMS / 2;
            items.extend(summary.into_iter().take(room));
            opaque.push(OpaqueChange {
                op: EffectOp::AdoptSubtree {
                    node: scope.clone(),
                    node_type: node.kind.clone(),
                    sha256: node.node_digest()?,
                    sensitive: subtree_sensitive(&schema, node),
                },
                evidence: Evidence {
                    node: Some(scope.clone()),
                    items,
                    truncated,
                },
            });
        }
    }
    if opaque.is_empty() {
        check_same(
            &replay_state,
            &target_state,
            "replay converged without residual but does not match the target",
        )?;
    }
    let coverage = PlanCoverage {
        typed: typed.len() as u32,
        bulk: bulk.len() as u32,
        opaque: opaque.len() as u32,
        unobserved,
        complete: unobserved == 0,
    };
    let plan_id = format!(
        "effect-{}",
        &canonical_digest(&(&schema_digest, &base_state, &target_state))?.as_str()[..24]
    );
    EffectPlan::seal(
        PlanDraft {
            plan_id,
            app: schema.app.clone(),
            schema_digest,
            base_state,
            typed_state,
            replay_state,
            target_state,
            typed,
            bulk,
            opaque,
            coverage,
        },
        &schema,
    )
}

fn check_same(a: &Digest, b: &Digest, message: &str) -> Result<()> {
    if a == b {
        Ok(())
    } else {
        Err(ContractError::Stale(message.into()))
    }
}

/// Which plan tiers an apply carries. Typed operations are always applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplySelection {
    pub bulk: bool,
    pub adopt: AdoptSelection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AdoptSelection {
    None,
    /// Every opaque change in the plan, including a whole-document adoption.
    All,
    /// The listed `AdoptSubtree` scopes only.
    Nodes(Vec<NodeAddress>),
}

impl ApplySelection {
    pub fn everything() -> Self {
        Self {
            bulk: true,
            adopt: AdoptSelection::All,
        }
    }

    pub fn typed_only() -> Self {
        Self {
            bulk: false,
            adopt: AdoptSelection::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyReport {
    /// The sealed plan this apply implemented, when it came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    pub applied: Vec<OperationKey>,
    /// Plan operations the selection left out.
    pub discarded: Vec<OperationKey>,
    /// The in-memory result matched the plan before saving.
    pub verified: bool,
    /// The reopened file matched the verified result.
    pub persisted: bool,
    pub observed_state: Digest,
}

fn node_digests(tree: &StateTree) -> Result<BTreeMap<NodeAddress, Digest>> {
    tree.nodes
        .iter()
        .map(|n| Ok((n.address.clone(), n.node_digest()?)))
        .collect()
}

/// Applies `plan` to `document`, adopting opaque content from `source` (the target the
/// plan was derived from).
///
/// Nothing is changed unless `document` reads exactly as the plan's base. Nothing is
/// saved unless the in-memory result matches the plan's digests for the selected tiers.
/// Persistence is confirmed by reopening.
pub async fn apply(
    adapter: &dyn EffectAdapter,
    plan: &EffectPlan,
    document: &str,
    source: &str,
    selection: &ApplySelection,
) -> Result<ApplyReport> {
    let schema = adapter.schema().await?;
    plan.validate(&schema)?;
    let chosen: Vec<&OpaqueChange> = match &selection.adopt {
        AdoptSelection::None => Vec::new(),
        AdoptSelection::All => plan.opaque.iter().collect(),
        AdoptSelection::Nodes(nodes) => {
            let mut chosen = Vec::new();
            for node in nodes {
                let change = plan
                    .opaque
                    .iter()
                    .find(|c| matches!(&c.op, EffectOp::AdoptSubtree { node: n, .. } if n == node))
                    .ok_or_else(|| invalid("selected node is not an adoption in this plan"))?;
                chosen.push(change);
            }
            chosen
        }
    };
    let mut discarded = Vec::new();
    for op in &plan.bulk {
        if !selection.bulk {
            discarded.push(op.validate(&schema)?);
        }
    }
    for change in &plan.opaque {
        if !chosen.iter().any(|c| std::ptr::eq(*c, change)) {
            discarded.push(change.op.validate(&schema)?);
        }
    }

    let ops: Vec<&EffectOp> = plan
        .typed
        .iter()
        .chain(plan.bulk.iter().filter(|_| selection.bulk))
        .collect();
    let mut applied =
        replay_ops(adapter, &schema, document, source, &ops, &plan.base_state).await?;
    let replayed = adapter.state(&[]).await?;
    let expected = if selection.bulk {
        &plan.replay_state
    } else {
        &plan.typed_state
    };
    let mut verified = replayed.digest()? == *expected;
    let mut observed = replayed;
    if verified && !chosen.is_empty() {
        let before = node_digests(&observed)?;
        let mut whole = false;
        for change in &chosen {
            match adapter.adopt(&change.op, source).await {
                Ok(()) => applied.push(change.op.validate(&schema)?),
                Err(error) if uncertain(&error) => return Err(error),
                Err(error) => {
                    return Err(ContractError::Stale(format!(
                        "adoption no longer applies; nothing was saved: {error}"
                    )));
                }
            }
            whole |= matches!(change.op, EffectOp::AdoptDocument { .. });
        }
        observed = adapter.state(&[]).await?;
        for change in &chosen {
            check_adopted(&schema, &observed, &change.op)?;
        }
        let after = node_digests(&observed)?;
        verified = if whole {
            observed.digest()? == plan.target_state
        } else {
            let adopted: BTreeMap<&NodeAddress, &Digest> = chosen
                .iter()
                .filter_map(|c| match &c.op {
                    EffectOp::AdoptSubtree { node, sha256, .. } => Some((node, sha256)),
                    _ => None,
                })
                .collect();
            let scopes: BTreeSet<&NodeAddress> = before.keys().chain(after.keys()).collect();
            // Adopted scopes must equal the target; everything else must be untouched.
            scopes.into_iter().all(|scope| match adopted.get(scope) {
                Some(sha256) => after.get(scope) == Some(*sha256),
                None => after.get(scope) == before.get(scope),
            })
        };
        if verified && selection.bulk && chosen.len() == plan.opaque.len() {
            verified = observed.digest()? == plan.target_state;
        }
    }
    finish(
        adapter,
        Some(plan.plan_id.clone()),
        applied,
        discarded,
        verified,
        &observed,
    )
    .await
}

/// Opens `document`, refuses unless it reads as `expected_base`, and applies `ops` in
/// order. Nothing is saved. A rejected operation is reported as a conflict.
async fn replay_ops(
    adapter: &dyn EffectAdapter,
    schema: &ApiSchema,
    document: &str,
    source: &str,
    ops: &[&EffectOp],
    expected_base: &Digest,
) -> Result<Vec<OperationKey>> {
    let keys = ops
        .iter()
        .map(|op| {
            if op.tier() == EffectTier::Opaque {
                return Err(invalid("adoptions are applied through a plan selection"));
            }
            op.validate(schema)
        })
        .collect::<Result<Vec<_>>>()?;
    if ops.len() > MAX_PLAN_OPS {
        return Err(ContractError::Limit("too many operations".into()));
    }
    adapter.open_scratch(document).await?;
    let initial = adapter.state(&[]).await?;
    check_same(
        &initial.digest()?,
        expected_base,
        "the document no longer reads as the plan's base; nothing was changed or saved",
    )?;
    initial.validate(schema)?;
    bind_declared_types(&initial, ops)?;
    for (index, op) in ops.iter().enumerate() {
        match adapter.apply(op, source).await {
            Ok(()) => {}
            Err(error) if uncertain(&error) => return Err(error),
            Err(error) => {
                return Err(ContractError::Stale(format!(
                    "operation {index} no longer applies; nothing was saved: {error}"
                )));
            }
        }
    }
    Ok(keys)
}

/// Checks every type an operation declares against the node it names. Validation and
/// operation keys trust the declared type, so declaring a base type for a node whose
/// kind is a sensitive subtype would otherwise pass. Nodes the base holds must match
/// exactly; a node the base lacks is accepted only at or below content an earlier
/// operation in the same list creates.
fn bind_declared_types(base: &StateTree, ops: &[&EffectOp]) -> Result<()> {
    // Created document nodes with their kind, and collection owners whose new members
    // the base cannot show.
    let mut created: Vec<(NodeAddress, Option<&str>)> = Vec::new();
    for op in ops {
        match op {
            EffectOp::SetValue {
                node, node_type, ..
            }
            | EffectOp::SetRelation {
                node, node_type, ..
            }
            | EffectOp::WriteBulk {
                node, node_type, ..
            }
            | EffectOp::AdoptSubtree {
                node, node_type, ..
            } => expect_kind(base, &created, node, node_type)?,
            EffectOp::AddMember { collection, .. } => {
                expect_kind(base, &created, &collection.owner, &collection.owner_type)?;
                created.push((collection.owner.clone(), None));
            }
            EffectOp::RemoveMember { collection, .. } | EffectOp::MoveMember { collection, .. } => {
                expect_kind(base, &created, &collection.owner, &collection.owner_type)?
            }
            EffectOp::CreateNode {
                root, key, kind, ..
            } => created.push((
                NodeAddress::document_node(root.clone(), key.clone()),
                Some(kind.as_str()),
            )),
            EffectOp::RemoveNode { root, key, kind } => expect_kind(
                base,
                &created,
                &NodeAddress::document_node(root.clone(), key.clone()),
                kind,
            )?,
            EffectOp::AdoptDocument { .. } => {}
        }
    }
    Ok(())
}

fn expect_kind(
    base: &StateTree,
    created: &[(NodeAddress, Option<&str>)],
    node: &NodeAddress,
    declared: &str,
) -> Result<()> {
    // A node created by an earlier operation replaces whatever the base held there.
    if let Some(kind) = created
        .iter()
        .rev()
        .find_map(|(address, kind)| kind.filter(|_| address == node))
    {
        return check(
            kind == declared,
            format!(
                "{} is created as a {kind}, not the declared {declared}",
                describe_node(node)
            ),
        );
    }
    if let Some(found) = base.find(node) {
        return check(
            found.kind == declared,
            format!(
                "{} is a {}, not the declared {declared}",
                describe_node(node),
                found.kind
            ),
        );
    }
    if created.iter().any(|(address, _)| node.is_below(address)) {
        return Ok(());
    }
    Err(invalid(format!(
        "{} is not in the observed base, so its declared type cannot be bound",
        describe_node(node)
    )))
}

fn describe_node(node: &NodeAddress) -> String {
    format!("{}/{}{}", node.root, node.key, describe(node))
}

/// An adopted subtree must be of the declared kind, and must not hold sensitive
/// content unless the adoption declared it, whatever the plan claimed.
fn check_adopted(schema: &ApiSchema, observed: &StateTree, op: &EffectOp) -> Result<()> {
    let EffectOp::AdoptSubtree {
        node,
        node_type,
        sensitive,
        ..
    } = op
    else {
        return Ok(());
    };
    let found = observed.find(node).ok_or_else(|| {
        invalid(format!(
            "adopted {} cannot be read back; nothing was saved",
            describe_node(node)
        ))
    })?;
    check(
        &found.kind == node_type,
        format!(
            "adopted {} is a {}, not the declared {node_type}; nothing was saved",
            describe_node(node),
            found.kind
        ),
    )?;
    check(
        *sensitive || !subtree_sensitive(schema, found),
        format!(
            "adopted {} holds sensitive content the adoption did not declare; nothing was saved",
            describe_node(node)
        ),
    )
}

/// Saves only a verified result and confirms persistence by reopening.
async fn finish(
    adapter: &dyn EffectAdapter,
    plan_id: Option<String>,
    applied: Vec<OperationKey>,
    discarded: Vec<OperationKey>,
    verified: bool,
    observed: &StateTree,
) -> Result<ApplyReport> {
    let verified_state = observed.digest()?;
    if !verified {
        return Ok(ApplyReport {
            plan_id,
            applied,
            discarded,
            verified: false,
            persisted: false,
            observed_state: verified_state,
        });
    }
    let reopened = adapter.save_and_reopen().await?.digest()?;
    Ok(ApplyReport {
        plan_id,
        applied,
        discarded,
        verified: true,
        persisted: reopened == verified_state,
        observed_state: reopened,
    })
}

/// Applies typed and bulk operations to `document` without a sealed plan: refuses
/// unless the document reads as `expected_base`, saves only if the result reads as
/// `expected_state`, and confirms persistence by reopening. Drivers whose apply command
/// predates sealed plans keep their command shape on top of this.
pub async fn apply_ops(
    adapter: &dyn EffectAdapter,
    document: &str,
    source: &str,
    ops: &[EffectOp],
    expected_base: &Digest,
    expected_state: &Digest,
) -> Result<ApplyReport> {
    let schema = adapter.schema().await?;
    let refs: Vec<&EffectOp> = ops.iter().collect();
    let applied = replay_ops(adapter, &schema, document, source, &refs, expected_base).await?;
    let observed = adapter.state(&[]).await?;
    let verified = observed.digest()? == *expected_state;
    finish(adapter, None, applied, Vec::new(), verified, &observed).await
}
