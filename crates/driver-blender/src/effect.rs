//! Effect comparison between two `driver.blender.semantic.state` snapshots.
//!
//! Nothing here looks at the code that produced a state. A target state (for example the result of
//! a script run against a copy of a file) is compared with a current state, and the difference is
//! expressed with the driver's existing typed mutations. Differences without a typed mutation are
//! reported as opaque, never approximated.
//!
//! Translation is one round of a fix-point. [`plan`] applies each round to an unsaved replay of the
//! base file, snapshots it again and repeats until no operation is produced; whatever still differs
//! from the target is the opaque residual. A typed plan is therefore only claimed after the replay
//! has been observed to converge, not because a rule said it should. [`apply`] reproduces the
//! replay on the real file, verifies the result before saving and confirms it after reopening.
use schemars::JsonSchema;
use semwright_types::{Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const STATE_SCHEMA: &str = "blender-semantic-state/v2";
/// Datablocks the driver can expand per `semantic.state` call.
pub const DETAIL_BATCH: usize = 8;

const SIMPLE_CREATE_ROOTS: &[&str] = &[
    "actions",
    "annotations",
    "armatures",
    "brushes",
    "cameras",
    "collections",
    "grease_pencils",
    "grease_pencils_v3",
    "hair_curves",
    "lattices",
    "linestyles",
    "masks",
    "materials",
    "meshes",
    "metaballs",
    "palettes",
    "particles",
    "pointclouds",
    "scenes",
    "speakers",
    "volumes",
    "worlds",
];
/// Roots whose creation needs a kind, and the property that reveals it on the target.
const KIND_CREATE_ROOTS: &[(&str, &str)] = &[
    ("curves", "type"),
    ("lights", "type"),
    ("lightprobes", "type"),
    ("node_groups", "bl_idname"),
    ("textures", "type"),
];

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct DatablockId {
    pub root: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateEntry {
    pub root: String,
    pub name: String,
    pub rna_type: String,
    pub values: String,
    pub relations: String,
    pub content: String,
    pub complete: bool,
}

impl StateEntry {
    pub fn id(&self) -> DatablockId {
        DatablockId {
            root: self.root.clone(),
            name: self.name.clone(),
        }
    }
}

/// Relation target as reported by the snapshot: `null`, `"external"` or a portable identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RelationTarget {
    Datablock(DatablockId),
    Marker(ExternalMarker),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExternalMarker {
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PointerDetail {
    pub target: Option<RelationTarget>,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectionDetail {
    pub members: Vec<RelationTarget>,
    pub linkable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateDetail {
    pub root: String,
    pub name: String,
    pub properties: BTreeMap<String, Value>,
    pub pointers: BTreeMap<String, PointerDetail>,
    pub collections: BTreeMap<String, CollectionDetail>,
    pub content: BTreeMap<String, String>,
}

impl StateDetail {
    pub fn id(&self) -> DatablockId {
        DatablockId {
            root: self.root.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateSnapshot {
    pub schema: String,
    pub blender_version: [u64; 3],
    pub generation: u64,
    pub complete: bool,
    pub ids: Vec<StateEntry>,
    pub details: Vec<StateDetail>,
    /// What the reading could not see: a failed read, an unrepresentable value or the budget it
    /// reached, with where. Empty on a complete snapshot.
    #[serde(default)]
    pub gaps: Vec<String>,
}

/// Gaps a snapshot may name; a reading with more is still incomplete, only less specific.
pub const MAX_STATE_GAPS: usize = 16;
const MAX_GAP_CHARS: usize = 256;

impl StateSnapshot {
    pub fn parse(value: Value) -> Result<Self> {
        let snapshot: Self = serde_json::from_value(value).map_err(|_| {
            Error::new(
                ErrorCode::PluginProtocolError,
                "Blender state snapshot has an unexpected shape",
            )
        })?;
        if snapshot.schema != STATE_SCHEMA {
            return Err(Error::new(
                ErrorCode::ProtocolMismatch,
                "Blender state snapshot schema is not supported",
            ));
        }
        if snapshot.gaps.len() > MAX_STATE_GAPS
            || snapshot
                .gaps
                .iter()
                .any(|gap| gap.is_empty() || gap.chars().count() > MAX_GAP_CHARS)
        {
            return Err(Error::new(
                ErrorCode::PluginProtocolError,
                "Blender state snapshot names its gaps outside their bounds",
            ));
        }
        let mut seen = BTreeSet::new();
        for entry in &snapshot.ids {
            if !seen.insert(entry.id()) {
                return Err(Error::new(
                    ErrorCode::PluginProtocolError,
                    "Blender state snapshot repeats a datablock identity",
                ));
            }
        }
        Ok(snapshot)
    }

    fn index(&self) -> BTreeMap<DatablockId, &StateEntry> {
        self.ids.iter().map(|entry| (entry.id(), entry)).collect()
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Aspect {
    Values,
    Relations,
    Content,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangedDatablock {
    pub id: DatablockId,
    pub rna_type: String,
    pub aspects: BTreeSet<Aspect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct StateDelta {
    pub added: Vec<DatablockId>,
    pub removed: Vec<DatablockId>,
    pub changed: Vec<ChangedDatablock>,
    /// False when either snapshot hit a traversal budget: an empty delta then proves nothing.
    pub complete: bool,
    /// What the two readings could not see, as the snapshots named it.
    pub gaps: Vec<String>,
}

impl StateDelta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }

    /// Datablocks whose details are needed on both sides to translate this delta.
    pub fn detail_requests(&self) -> Vec<DatablockId> {
        self.changed
            .iter()
            .filter(|change| {
                change.aspects.contains(&Aspect::Values)
                    || change.aspects.contains(&Aspect::Relations)
                    || change.aspects.contains(&Aspect::Content)
            })
            .map(|change| change.id.clone())
            .chain(self.added.iter().cloned())
            .collect()
    }
}

/// Compare `current` with `target`. Both must come from the same Blender version, since digests
/// are only comparable under the same RNA definitions.
pub fn compare(current: &StateSnapshot, target: &StateSnapshot) -> Result<StateDelta> {
    if current.blender_version != target.blender_version {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Blender state snapshots come from different Blender versions",
        ));
    }
    let before = current.index();
    let after = target.index();
    let mut delta = StateDelta {
        complete: current.complete
            && target.complete
            && current.ids.iter().all(|entry| entry.complete)
            && target.ids.iter().all(|entry| entry.complete),
        gaps: current
            .gaps
            .iter()
            .chain(&target.gaps)
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_STATE_GAPS)
            .collect(),
        ..StateDelta::default()
    };
    for (id, entry) in &after {
        match before.get(id) {
            None => delta.added.push(id.clone()),
            Some(old) => {
                let mut aspects = BTreeSet::new();
                if old.rna_type != entry.rna_type {
                    // Same name, different type: not the same datablock in any useful sense.
                    delta.removed.push(id.clone());
                    delta.added.push(id.clone());
                    continue;
                }
                if old.values != entry.values {
                    aspects.insert(Aspect::Values);
                }
                if old.relations != entry.relations {
                    aspects.insert(Aspect::Relations);
                }
                if old.content != entry.content {
                    aspects.insert(Aspect::Content);
                }
                if !aspects.is_empty() {
                    delta.changed.push(ChangedDatablock {
                        id: id.clone(),
                        rna_type: entry.rna_type.clone(),
                        aspects,
                    });
                }
            }
        }
    }
    for id in before.keys() {
        if !after.contains_key(id) {
            delta.removed.push(id.clone());
        }
    }
    delta.added.sort();
    delta.removed.sort();
    Ok(delta)
}

/// One typed mutation, addressed by portable identity. A caller resolves identities to the
/// driver's generation-bound refs immediately before each call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum TypedChange {
    CreateDatablock {
        id: DatablockId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
    },
    CreateObject {
        name: String,
        data: Option<DatablockId>,
    },
    SetProperty {
        id: DatablockId,
        property: String,
        value: Value,
    },
    SetPointer {
        id: DatablockId,
        property: String,
        target: Option<DatablockId>,
    },
    Link {
        id: DatablockId,
        property: String,
        member: DatablockId,
    },
    Unlink {
        id: DatablockId,
        property: String,
        member: DatablockId,
    },
    RemoveDatablock {
        id: DatablockId,
    },
}

/// A driver call template: `None` entries in `refs` are null targets, others must be resolved to
/// current semantic refs and written into `args[key]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DriverCall {
    pub command: &'static str,
    pub args: Value,
    pub refs: Vec<(&'static str, Option<DatablockId>)>,
}

impl TypedChange {
    pub fn destructive(&self) -> bool {
        matches!(self, Self::RemoveDatablock { .. })
    }

    /// Datablocks that must exist before this change can be resolved.
    pub fn dependencies(&self) -> Vec<DatablockId> {
        match self {
            Self::CreateDatablock { .. } => vec![],
            Self::CreateObject { data, .. } => data.iter().cloned().collect(),
            Self::SetProperty { id, .. } | Self::RemoveDatablock { id } => vec![id.clone()],
            Self::SetPointer { id, target, .. } => std::iter::once(id.clone())
                .chain(target.iter().cloned())
                .collect(),
            Self::Link { id, member, .. } | Self::Unlink { id, member, .. } => {
                vec![id.clone(), member.clone()]
            }
        }
    }

    pub fn driver_call(&self) -> DriverCall {
        match self {
            Self::CreateDatablock { id, kind } => {
                let mut args = json!({"root":id.root,"name":id.name});
                if let Some(kind) = kind {
                    args["kind"] = json!(kind);
                }
                DriverCall {
                    command: "driver.blender.semantic.datablock.create",
                    args,
                    refs: vec![],
                }
            }
            Self::CreateObject { name, data } => DriverCall {
                command: "driver.blender.semantic.object.create",
                args: json!({"name":name}),
                refs: vec![("data_ref", data.clone())],
            },
            Self::SetProperty {
                id,
                property,
                value,
            } => DriverCall {
                command: "driver.blender.semantic.property.set",
                args: json!({"property":property,"value":value,"allow_shared":true}),
                refs: vec![("ref", Some(id.clone()))],
            },
            Self::SetPointer {
                id,
                property,
                target,
            } => DriverCall {
                command: "driver.blender.semantic.relation.set",
                args: json!({"property":property,"allow_shared":true}),
                refs: vec![("ref", Some(id.clone())), ("target_ref", target.clone())],
            },
            Self::Link {
                id,
                property,
                member,
            } => DriverCall {
                command: "driver.blender.semantic.relation.link",
                args: json!({"property":property,"allow_shared":true}),
                refs: vec![
                    ("ref", Some(id.clone())),
                    ("target_ref", Some(member.clone())),
                ],
            },
            Self::Unlink {
                id,
                property,
                member,
            } => DriverCall {
                command: "driver.blender.semantic.relation.unlink",
                args: json!({"property":property,"allow_shared":true}),
                refs: vec![
                    ("ref", Some(id.clone())),
                    ("target_ref", Some(member.clone())),
                ],
            },
            Self::RemoveDatablock { id } => DriverCall {
                command: "driver.blender.semantic.datablock.remove",
                args: json!({}),
                refs: vec![("ref", Some(id.clone()))],
            },
        }
    }

    fn order(&self) -> (u8, u8) {
        match self {
            Self::CreateDatablock { id, .. } => (0, u8::from(id.root == "collections")),
            Self::CreateObject { .. } => (1, 0),
            Self::SetProperty { .. } => (2, 0),
            Self::SetPointer { .. } => (3, 0),
            Self::Unlink { .. } => (4, 0),
            Self::Link { .. } => (5, 0),
            // Objects go before the data they use, so removing data never strands a user.
            Self::RemoveDatablock { id } => (6, u8::from(id.root != "objects")),
        }
    }
}

fn details_by_id(details: &[StateDetail]) -> BTreeMap<DatablockId, &StateDetail> {
    details.iter().map(|detail| (detail.id(), detail)).collect()
}

/// One translation round. `current` and `target` must include details for every datablock in
/// `delta.detail_requests()` that exists on their side. Missing details yield no operation for
/// that datablock, which leaves it in the residual rather than guessing.
pub fn translate_round(
    delta: &StateDelta,
    current: &[StateDetail],
    target: &[StateDetail],
) -> Vec<TypedChange> {
    let current = details_by_id(current);
    let target = details_by_id(target);
    let mut changes = Vec::new();
    for id in &delta.added {
        if delta.removed.contains(id) {
            // Type changed under the same name: creation would collide with the old datablock and
            // removal alone would lose data. The replay cannot converge, so it stays opaque.
            continue;
        }
        let Some(after) = target.get(id) else {
            continue;
        };
        if id.root == "objects" {
            let data = match after.pointers.get("data").map(|pointer| &pointer.target) {
                Some(Some(RelationTarget::Datablock(data))) => Some(data.clone()),
                Some(None) | None => None,
                Some(Some(RelationTarget::Marker(_))) => continue,
            };
            changes.push(TypedChange::CreateObject {
                name: id.name.clone(),
                data,
            });
        } else if SIMPLE_CREATE_ROOTS.contains(&id.root.as_str()) {
            changes.push(TypedChange::CreateDatablock {
                id: id.clone(),
                kind: None,
            });
        } else if let Some((_, property)) = KIND_CREATE_ROOTS
            .iter()
            .find(|(root, _)| *root == id.root.as_str())
            && let Some(Value::String(kind)) = after.properties.get(*property)
        {
            changes.push(TypedChange::CreateDatablock {
                id: id.clone(),
                kind: Some(kind.clone()),
            });
        }
    }
    for change in &delta.changed {
        let (Some(before), Some(after)) = (current.get(&change.id), target.get(&change.id)) else {
            continue;
        };
        for (property, value) in &after.properties {
            if before.properties.get(property) != Some(value)
                && before.properties.contains_key(property)
            {
                changes.push(TypedChange::SetProperty {
                    id: change.id.clone(),
                    property: property.clone(),
                    value: value.clone(),
                });
            }
        }
        for (property, pointer) in &after.pointers {
            let Some(old) = before.pointers.get(property) else {
                continue;
            };
            if old.target == pointer.target || !old.writable || !pointer.writable {
                continue;
            }
            let target = match &pointer.target {
                None => None,
                Some(RelationTarget::Datablock(id)) => Some(id.clone()),
                Some(RelationTarget::Marker(_)) => continue,
            };
            changes.push(TypedChange::SetPointer {
                id: change.id.clone(),
                property: property.clone(),
                target,
            });
        }
        for (property, collection) in &after.collections {
            let Some(old) = before.collections.get(property) else {
                continue;
            };
            if old.members == collection.members || !old.linkable || !collection.linkable {
                continue;
            }
            let members = |items: &[RelationTarget]| -> Option<BTreeSet<DatablockId>> {
                items
                    .iter()
                    .map(|item| match item {
                        RelationTarget::Datablock(id) => Some(id.clone()),
                        RelationTarget::Marker(_) => None,
                    })
                    .collect()
            };
            let (Some(was), Some(now)) = (
                members(old.members.as_slice()),
                members(collection.members.as_slice()),
            ) else {
                continue;
            };
            for member in was.difference(&now) {
                changes.push(TypedChange::Unlink {
                    id: change.id.clone(),
                    property: property.clone(),
                    member: member.clone(),
                });
            }
            for member in now.difference(&was) {
                changes.push(TypedChange::Link {
                    id: change.id.clone(),
                    property: property.clone(),
                    member: member.clone(),
                });
            }
        }
    }
    for id in &delta.removed {
        if delta.added.contains(id) {
            continue;
        }
        changes.push(TypedChange::RemoveDatablock { id: id.clone() });
    }
    changes.sort_by_key(TypedChange::order);
    changes
}

/// A difference that remains after replay and has no typed reproduction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpaqueChange {
    pub id: Option<DatablockId>,
    pub kind: OpaqueKind,
    /// Property or content-section names that differ, when the details allowed narrowing it.
    pub sections: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpaqueKind {
    Added,
    Removed,
    Values,
    Relations,
    Content,
    /// A traversal budget was reached; unobserved differences may exist.
    Coverage,
}

/// Describe the residual between a replayed state and the target. Details are optional and only
/// narrow the description; an empty residual on a complete delta is the only proof of a fully
/// typed plan.
pub fn residual(
    delta: &StateDelta,
    current: &[StateDetail],
    target: &[StateDetail],
) -> Vec<OpaqueChange> {
    let current = details_by_id(current);
    let target = details_by_id(target);
    let mut out = Vec::new();
    if !delta.complete {
        // The sections name what was not read, so the owner sees why the plan is not complete.
        out.push(OpaqueChange {
            id: None,
            kind: OpaqueKind::Coverage,
            sections: delta.gaps.clone(),
        });
    }
    for id in &delta.added {
        out.push(OpaqueChange {
            id: Some(id.clone()),
            kind: OpaqueKind::Added,
            sections: vec![],
        });
    }
    for id in &delta.removed {
        out.push(OpaqueChange {
            id: Some(id.clone()),
            kind: OpaqueKind::Removed,
            sections: vec![],
        });
    }
    for change in &delta.changed {
        let pair = current.get(&change.id).zip(target.get(&change.id));
        for aspect in &change.aspects {
            let sections = pair
                .map(|(before, after)| match aspect {
                    Aspect::Values => differing_keys(&before.properties, &after.properties),
                    Aspect::Relations => {
                        let mut keys = differing_keys(&before.pointers, &after.pointers);
                        keys.extend(differing_keys(&before.collections, &after.collections));
                        keys.sort();
                        keys
                    }
                    Aspect::Content => differing_keys(&before.content, &after.content),
                })
                .unwrap_or_default();
            out.push(OpaqueChange {
                id: Some(change.id.clone()),
                kind: match aspect {
                    Aspect::Values => OpaqueKind::Values,
                    Aspect::Relations => OpaqueKind::Relations,
                    Aspect::Content => OpaqueKind::Content,
                },
                sections,
            });
        }
    }
    out
}

fn differing_keys<V: PartialEq>(a: &BTreeMap<String, V>, b: &BTreeMap<String, V>) -> Vec<String> {
    a.keys()
        .chain(b.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| a.get(*key) != b.get(*key))
        .cloned()
        .collect()
}

/// Narrow channel into the sandboxed Blender bridge. The driver implements it over its runtime
/// session; tests implement it over an in-memory document model.
#[async_trait::async_trait]
pub trait EffectBridge: Send + Sync {
    async fn call(&self, command: &str, args: Value) -> Result<Value>;
}

/// Private bridge command that resolves a portable identity to the current generation-bound ref.
pub const REF_COMMAND: &str = "driver.blender._effect.ref";
pub const MAX_REPLAY_ROUNDS: usize = 4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EffectPlanReport {
    pub base: String,
    pub target: String,
    pub rounds: usize,
    pub typed: Vec<TypedChange>,
    pub opaque: Vec<OpaqueChange>,
    /// Digest of the base as the replay started from it; `apply` requires the same start.
    pub base_state: String,
    /// Digest of the replay after the typed changes; `apply` must reproduce it exactly.
    pub replay_state: String,
    pub target_state: String,
    /// True only when the replay converged on the target with complete snapshots.
    pub fully_typed: bool,
    /// Data no snapshot reads, by design: a change there is invisible to every plan, complete or
    /// not, so a fully typed plan is never proof that nothing else changed.
    pub not_observed: Vec<String>,
}

/// Kept in step with what `semantic.py` leaves out on purpose: skipped properties and structs,
/// derived values, runtime-only flags and images, linked data and the unread roots.
pub const NOT_OBSERVED: &[&str] = &[
    "image pixel buffers (Image.pixels) and preview thumbnails",
    "runtime-only images (render results, compositor viewers)",
    "data linked from other files",
    "values derived from other state (object and pose bone matrices, object dimensions)",
    "runtime flags and storage layout that are not authored (tag, is_runtime_data, storage_type)",
    "user interface layout (screens, workspaces, windows)",
    "read-only values, which no operation can set (packed file bytes are the exception: they are read)",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EffectApplyReport {
    pub path: String,
    pub applied: usize,
    pub verified: bool,
    pub persisted: bool,
    pub observed_state: String,
    /// When `persisted` is false after a save: the datablocks that read differently once the
    /// file was reopened, with the aspects that changed. Blender itself can change data as it
    /// saves or loads a file (filling in settings an older file lacked), and this names where.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_on_save: Vec<String>,
}

/// Datablocks named in `changed_on_save`; the count of the rest is given in one more line.
const MAX_CHANGED_ON_SAVE: usize = 16;

/// What reads differently after a save and reopen, as `root/name: aspect,...` lines.
fn changed_on_save(before: &StateSnapshot, after: &StateSnapshot) -> Vec<String> {
    let Ok(delta) = compare(before, after) else {
        return vec!["the reopened file could not be compared".into()];
    };
    let mut lines: Vec<String> = delta
        .added
        .iter()
        .map(|id| format!("{}/{}: added", id.root, id.name))
        .chain(
            delta
                .removed
                .iter()
                .map(|id| format!("{}/{}: removed", id.root, id.name)),
        )
        .chain(delta.changed.iter().map(|change| {
            let aspects: Vec<&str> = change
                .aspects
                .iter()
                .map(|aspect| match aspect {
                    Aspect::Values => "values",
                    Aspect::Relations => "relations",
                    Aspect::Content => "content",
                })
                .collect();
            format!(
                "{}/{}: {}",
                change.id.root,
                change.id.name,
                aspects.join(",")
            )
        }))
        .collect();
    if !delta.complete {
        lines.push("the reopened file could not be read completely".into());
    }
    if lines.len() > MAX_CHANGED_ON_SAVE {
        let rest = lines.len() - MAX_CHANGED_ON_SAVE;
        lines.truncate(MAX_CHANGED_ON_SAVE);
        lines.push(format!("and {rest} more"));
    }
    lines
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EffectPlanInput {
    /// Workspace-relative `.blend` the plan starts from (a copy of the real file).
    pub base: String,
    /// Workspace-relative `.blend` holding the state to reproduce.
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EffectApplyInput {
    /// Workspace-relative `.blend` to change and overwrite after verification.
    pub path: String,
    pub typed: Vec<TypedChange>,
    /// `base_state` from the plan this apply implements.
    pub expected_base: String,
    /// `replay_state` from the plan this apply implements.
    pub expected_state: String,
}

/// Bound on typed changes accepted by one apply.
pub const MAX_TYPED_CHANGES: usize = 1024;

/// Digest of a snapshot's datablock list and completeness; details and generation are
/// deliberately excluded. Completeness is hashed so a truncated reading never equals a full one.
pub fn state_digest(snapshot: &StateSnapshot) -> Result<String> {
    use sha2::Digest as _;
    let bytes = serde_json::to_vec(&json!({"complete": snapshot.complete, "ids": snapshot.ids}))?;
    Ok(hex::encode(sha2::Sha256::digest(bytes)))
}

/// A snapshot that hit a traversal budget covers only part of the document; its digest cannot
/// verify the whole file.
fn fully_read(snapshot: &StateSnapshot) -> bool {
    snapshot.complete && snapshot.ids.iter().all(|entry| entry.complete)
}

/// Best-effort discard of in-memory changes so a later save cannot persist them.
async fn discard_changes(bridge: &dyn EffectBridge, path: &str) {
    let _ = open(bridge, path).await;
}

async fn open(bridge: &dyn EffectBridge, path: &str) -> Result<()> {
    bridge
        .call("driver.blender.file.open", json!({"path":path}))
        .await
        .map(|_| ())
}

async fn read_state(bridge: &dyn EffectBridge, detail: &[DatablockId]) -> Result<StateSnapshot> {
    let mut snapshot = StateSnapshot::parse(
        bridge
            .call("driver.blender.semantic.state", json!({}))
            .await?,
    )?;
    for batch in detail.chunks(DETAIL_BATCH) {
        let extra = StateSnapshot::parse(
            bridge
                .call("driver.blender.semantic.state", json!({ "detail": batch }))
                .await?,
        )?;
        if extra.ids != snapshot.ids {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Blender document changed while its state was being read",
            ));
        }
        snapshot.details.extend(extra.details);
    }
    Ok(snapshot)
}

fn existing(snapshot: &StateSnapshot, wanted: &[DatablockId]) -> Vec<DatablockId> {
    let present: BTreeSet<_> = snapshot.ids.iter().map(StateEntry::id).collect();
    wanted
        .iter()
        .filter(|id| present.contains(*id))
        .cloned()
        .collect()
}

async fn resolve(bridge: &dyn EffectBridge, id: &DatablockId) -> Result<String> {
    let value = bridge.call(REF_COMMAND, json!(id)).await?;
    value["ref"].as_str().map(str::to_owned).ok_or_else(|| {
        Error::new(
            ErrorCode::PluginProtocolError,
            "Blender bridge returned no ref for a datablock identity",
        )
    })
}

async fn perform(bridge: &dyn EffectBridge, change: &TypedChange) -> Result<()> {
    let call = change.driver_call();
    let mut args = call.args;
    for (key, id) in &call.refs {
        args[*key] = match id {
            Some(id) => json!(resolve(bridge, id).await?),
            None => Value::Null,
        };
    }
    bridge.call(call.command, args).await.map(|_| ())
}

/// Errors after which the bridge state is unknown: the plan stops instead of continuing.
fn uncertain(error: &Error) -> bool {
    !error.outcome_known
        || matches!(
            error.code,
            ErrorCode::Timeout
                | ErrorCode::Unavailable
                | ErrorCode::Cancelled
                | ErrorCode::ProtocolMismatch
                | ErrorCode::PluginProtocolError
        )
}

/// Derive the typed plan that turns `base` into `target`, by replaying candidate changes on an
/// in-memory copy of `base`. Nothing is saved. The driver's open document is replaced by `base`.
pub async fn plan(bridge: &dyn EffectBridge, base: &str, target: &str) -> Result<EffectPlanReport> {
    let report = replay(bridge, base, target).await;
    if !report.as_ref().is_err_and(uncertain) {
        discard_changes(bridge, base).await;
    }
    report
}

async fn replay(bridge: &dyn EffectBridge, base: &str, target: &str) -> Result<EffectPlanReport> {
    open(bridge, base).await?;
    let initial = read_state(bridge, &[]).await?;
    open(bridge, target).await?;
    let probe = read_state(bridge, &[]).await?;
    let wanted = compare(&initial, &probe)?.detail_requests();
    let goal = read_state(bridge, &existing(&probe, &wanted)).await?;
    let target_state = state_digest(&goal)?;

    open(bridge, base).await?;
    let mut current = read_state(bridge, &[]).await?;
    let base_state = state_digest(&current)?;
    let mut typed = Vec::new();
    let mut rejected = Vec::new();
    let mut rounds = 0;
    while rounds < MAX_REPLAY_ROUNDS {
        let delta = compare(&current, &goal)?;
        if delta.is_empty() {
            break;
        }
        let details = read_state(bridge, &existing(&current, &delta.detail_requests())).await?;
        let candidates = translate_round(&delta, &details.details, &goal.details);
        if candidates.is_empty() {
            break;
        }
        rounds += 1;
        let mut progressed = false;
        for change in candidates {
            if typed.contains(&change) || rejected.contains(&change) {
                // A change that was applied or rejected and is proposed again did not take
                // effect; skipping it lets the loop end instead of cycling.
                continue;
            }
            match perform(bridge, &change).await {
                Ok(()) => {
                    typed.push(change);
                    progressed = true;
                }
                Err(error) if uncertain(&error) => return Err(error),
                // A rejected change stays visible in the residual instead of being guessed.
                Err(_) => rejected.push(change),
            }
        }
        current = read_state(bridge, &[]).await?;
        if !progressed {
            break;
        }
    }
    let delta = compare(&current, &goal)?;
    let details = read_state(bridge, &existing(&current, &delta.detail_requests())).await?;
    let opaque = residual(&delta, &details.details, &goal.details);
    Ok(EffectPlanReport {
        base: base.into(),
        target: target.into(),
        rounds,
        base_state,
        replay_state: state_digest(&current)?,
        target_state,
        fully_typed: opaque.is_empty(),
        typed,
        opaque,
        not_observed: NOT_OBSERVED.iter().map(|item| (*item).to_owned()).collect(),
    })
}

/// Apply a typed plan to `path`, verify the in-memory result against the replay digest, and only
/// then save. Persistence is confirmed by reopening the saved file.
///
/// The file must read exactly as the plan's base did, observed the same way the plan observed it
/// (one snapshot after opening, before any change); otherwise nothing is changed or saved.
pub async fn apply(
    bridge: &dyn EffectBridge,
    path: &str,
    typed: &[TypedChange],
    expected_base: &str,
    expected_state: &str,
) -> Result<EffectApplyReport> {
    open(bridge, path).await?;
    let base = read_state(bridge, &[]).await?;
    if !fully_read(&base) {
        let gap = base
            .gaps
            .first()
            .map(|gap| format!(" ({gap})"))
            .unwrap_or_default();
        return Err(Error::new(
            ErrorCode::ResourceExhausted,
            format!(
                "The file could not be read completely{gap}, so the result could not be verified; nothing was changed or saved"
            ),
        ));
    }
    if state_digest(&base)? != expected_base {
        return Err(Error::new(
            ErrorCode::Conflict,
            "The file no longer reads as the plan's base; nothing was changed or saved",
        ));
    }
    for (index, change) in typed.iter().enumerate() {
        if let Err(error) = perform(bridge, change).await {
            if uncertain(&error) {
                return Err(error);
            }
            discard_changes(bridge, path).await;
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "Typed change {index} no longer applies to the file; nothing was saved: {}",
                    error.message
                ),
            ));
        }
    }
    let result = read_state(bridge, &[]).await?;
    let observed = state_digest(&result)?;
    if !fully_read(&result) || observed != expected_state {
        discard_changes(bridge, path).await;
        return Ok(EffectApplyReport {
            path: path.into(),
            applied: typed.len(),
            verified: false,
            persisted: false,
            observed_state: observed,
            changed_on_save: vec![],
        });
    }
    bridge
        .call("driver.blender.file.save", json!({"path":path}))
        .await?;
    open(bridge, path).await?;
    let saved = read_state(bridge, &[]).await?;
    let reopened = state_digest(&saved)?;
    let persisted = fully_read(&saved) && reopened == expected_state;
    Ok(EffectApplyReport {
        path: path.into(),
        applied: typed.len(),
        verified: true,
        persisted,
        observed_state: reopened,
        changed_on_save: if persisted {
            vec![]
        } else {
            changed_on_save(&result, &saved)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixtures below are hand-written snapshot shapes, not observations of a real Blender file.
    fn id(root: &str, name: &str) -> DatablockId {
        DatablockId {
            root: root.into(),
            name: name.into(),
        }
    }

    fn entry(root: &str, name: &str, values: char, relations: char, content: char) -> StateEntry {
        StateEntry {
            root: root.into(),
            name: name.into(),
            rna_type: match root {
                "objects" => "Object",
                "meshes" => "Mesh",
                "materials" => "Material",
                "collections" => "Collection",
                _ => "ID",
            }
            .into(),
            values: values.to_string().repeat(64),
            relations: relations.to_string().repeat(64),
            content: content.to_string().repeat(64),
            complete: true,
        }
    }

    fn snapshot(ids: Vec<StateEntry>) -> StateSnapshot {
        StateSnapshot {
            schema: STATE_SCHEMA.into(),
            blender_version: [4, 5, 14],
            generation: 1,
            complete: true,
            ids,
            details: vec![],
            gaps: vec![],
        }
    }

    fn detail(root: &str, name: &str) -> StateDetail {
        StateDetail {
            root: root.into(),
            name: name.into(),
            properties: BTreeMap::new(),
            pointers: BTreeMap::new(),
            collections: BTreeMap::new(),
            content: BTreeMap::new(),
        }
    }

    #[test]
    fn a_save_that_changes_the_file_names_what_changed() {
        let before = snapshot(vec![
            entry("scenes", "Scene", 'a', 'b', 'c'),
            entry("texts", "notes.py", 'a', 'b', 'c'),
        ]);
        // Blender filled in a setting the older file lacked and dropped an unused text.
        let after = snapshot(vec![entry("scenes", "Scene", 'a', 'b', 'd')]);
        assert_eq!(
            changed_on_save(&before, &after),
            vec!["texts/notes.py: removed", "scenes/Scene: content"]
        );
        let many: Vec<StateEntry> = (0..20)
            .map(|index| entry("objects", &format!("O{index:02}"), 'a', 'b', 'c'))
            .collect();
        let lines = changed_on_save(&snapshot(vec![]), &snapshot(many));
        assert_eq!(lines.len(), MAX_CHANGED_ON_SAVE + 1);
        assert_eq!(lines.last().unwrap(), "and 4 more");
    }

    #[test]
    fn identical_snapshots_produce_an_empty_complete_delta() {
        let state = snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')]);
        let delta = compare(&state, &state).unwrap();
        assert!(delta.is_empty());
        assert!(delta.complete);
        assert!(residual(&delta, &[], &[]).is_empty());
    }

    #[test]
    fn value_and_pointer_changes_become_typed_operations() {
        let before = snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')]);
        let after = snapshot(vec![entry("objects", "Cube", 'd', 'e', 'c')]);
        let delta = compare(&before, &after).unwrap();
        assert_eq!(delta.changed.len(), 1);
        assert_eq!(
            delta.changed[0].aspects,
            BTreeSet::from([Aspect::Values, Aspect::Relations])
        );
        assert_eq!(delta.detail_requests(), vec![id("objects", "Cube")]);

        let mut old = detail("objects", "Cube");
        old.properties
            .insert("location".into(), json!([0.0, 0.0, 0.0]));
        old.properties.insert("hide_render".into(), json!(false));
        old.pointers.insert(
            "parent".into(),
            PointerDetail {
                target: None,
                writable: true,
            },
        );
        let mut new = old.clone();
        new.properties
            .insert("location".into(), json!([2.0, 0.0, 0.0]));
        new.pointers.insert(
            "parent".into(),
            PointerDetail {
                target: Some(RelationTarget::Datablock(id("objects", "Anchor"))),
                writable: true,
            },
        );
        let changes = translate_round(&delta, &[old], &[new]);
        assert_eq!(
            changes,
            vec![
                TypedChange::SetProperty {
                    id: id("objects", "Cube"),
                    property: "location".into(),
                    value: json!([2.0, 0.0, 0.0]),
                },
                TypedChange::SetPointer {
                    id: id("objects", "Cube"),
                    property: "parent".into(),
                    target: Some(id("objects", "Anchor")),
                },
            ]
        );
        let call = changes[1].driver_call();
        assert_eq!(call.command, "driver.blender.semantic.relation.set");
        assert_eq!(call.args["allow_shared"], true);
        assert_eq!(changes[0].driver_call().args["allow_shared"], true);
        assert_eq!(
            call.refs,
            vec![
                ("ref", Some(id("objects", "Cube"))),
                ("target_ref", Some(id("objects", "Anchor")))
            ]
        );
    }

    #[test]
    fn read_only_relations_and_content_never_become_operations() {
        let before = snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')]);
        let after = snapshot(vec![entry("objects", "Cube", 'a', 'e', 'f')]);
        let delta = compare(&before, &after).unwrap();
        let mut old = detail("objects", "Cube");
        old.pointers.insert(
            "data".into(),
            PointerDetail {
                target: Some(RelationTarget::Datablock(id("meshes", "A"))),
                writable: false,
            },
        );
        old.collections.insert(
            "users_collection".into(),
            CollectionDetail {
                members: vec![],
                linkable: false,
            },
        );
        old.content.insert("modifiers".into(), "1".repeat(64));
        let mut new = old.clone();
        new.pointers.insert(
            "data".into(),
            PointerDetail {
                target: Some(RelationTarget::Datablock(id("meshes", "B"))),
                writable: false,
            },
        );
        new.collections.insert(
            "users_collection".into(),
            CollectionDetail {
                members: vec![RelationTarget::Datablock(id("collections", "Props"))],
                linkable: false,
            },
        );
        new.content.insert("modifiers".into(), "2".repeat(64));
        assert!(translate_round(&delta, &[old.clone()], &[new.clone()]).is_empty());
        let opaque = residual(&delta, &[old], &[new]);
        assert_eq!(opaque.len(), 2);
        assert_eq!(opaque[0].kind, OpaqueKind::Relations);
        assert_eq!(opaque[0].sections, vec!["data", "users_collection"]);
        assert_eq!(opaque[1].kind, OpaqueKind::Content);
        assert_eq!(opaque[1].sections, vec!["modifiers"]);
    }

    #[test]
    fn collection_membership_uses_link_and_unlink() {
        let before = snapshot(vec![entry("collections", "Props", 'a', 'b', 'c')]);
        let after = snapshot(vec![entry("collections", "Props", 'a', 'd', 'c')]);
        let delta = compare(&before, &after).unwrap();
        let mut old = detail("collections", "Props");
        old.collections.insert(
            "objects".into(),
            CollectionDetail {
                members: vec![RelationTarget::Datablock(id("objects", "Old"))],
                linkable: true,
            },
        );
        let mut new = old.clone();
        new.collections.insert(
            "objects".into(),
            CollectionDetail {
                members: vec![RelationTarget::Datablock(id("objects", "New"))],
                linkable: true,
            },
        );
        let changes = translate_round(&delta, &[old], &[new]);
        assert_eq!(
            changes,
            vec![
                TypedChange::Unlink {
                    id: id("collections", "Props"),
                    property: "objects".into(),
                    member: id("objects", "Old"),
                },
                TypedChange::Link {
                    id: id("collections", "Props"),
                    property: "objects".into(),
                    member: id("objects", "New"),
                },
            ]
        );
    }

    #[test]
    fn additions_create_before_use_and_removals_come_last() {
        let before = snapshot(vec![
            entry("objects", "Gone", 'a', 'a', 'a'),
            entry("meshes", "GoneMesh", 'a', 'a', 'a'),
        ]);
        let after = snapshot(vec![
            entry("objects", "Fresh", 'a', 'a', 'a'),
            entry("meshes", "FreshMesh", 'a', 'a', 'a'),
            entry("lights", "Key", 'a', 'a', 'a'),
        ]);
        let delta = compare(&before, &after).unwrap();
        let mut object = detail("objects", "Fresh");
        object.pointers.insert(
            "data".into(),
            PointerDetail {
                target: Some(RelationTarget::Datablock(id("meshes", "FreshMesh"))),
                writable: false,
            },
        );
        let mut light = detail("lights", "Key");
        light.properties.insert("type".into(), json!("AREA"));
        let changes = translate_round(&delta, &[], &[object, detail("meshes", "FreshMesh"), light]);
        assert_eq!(
            changes,
            vec![
                TypedChange::CreateDatablock {
                    id: id("lights", "Key"),
                    kind: Some("AREA".into()),
                },
                TypedChange::CreateDatablock {
                    id: id("meshes", "FreshMesh"),
                    kind: None,
                },
                TypedChange::CreateObject {
                    name: "Fresh".into(),
                    data: Some(id("meshes", "FreshMesh")),
                },
                TypedChange::RemoveDatablock {
                    id: id("objects", "Gone"),
                },
                TypedChange::RemoveDatablock {
                    id: id("meshes", "GoneMesh"),
                },
            ]
        );
        assert!(changes.last().unwrap().destructive());
        assert_eq!(
            changes[2].dependencies(),
            vec![id("meshes", "FreshMesh")],
            "object creation depends on its data"
        );
    }

    #[test]
    fn type_change_under_same_name_is_left_to_the_residual() {
        let before = snapshot(vec![entry("lights", "Key", 'a', 'a', 'a')]);
        let mut changed = entry("lights", "Key", 'a', 'a', 'a');
        changed.rna_type = "SpotLight".into();
        let after = snapshot(vec![changed]);
        let delta = compare(&before, &after).unwrap();
        assert_eq!(delta.added, vec![id("lights", "Key")]);
        assert_eq!(delta.removed, vec![id("lights", "Key")]);
        let mut spot = detail("lights", "Key");
        spot.properties.insert("type".into(), json!("SPOT"));
        assert!(translate_round(&delta, &[], &[spot]).is_empty());
        let kinds: Vec<_> = residual(&delta, &[], &[]).iter().map(|c| c.kind).collect();
        assert_eq!(kinds, vec![OpaqueKind::Added, OpaqueKind::Removed]);
    }

    #[test]
    fn missing_details_and_external_targets_are_not_guessed() {
        let before = snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')]);
        let after = snapshot(vec![entry("objects", "Cube", 'd', 'e', 'c')]);
        let delta = compare(&before, &after).unwrap();
        assert!(translate_round(&delta, &[], &[]).is_empty());

        let mut old = detail("objects", "Cube");
        old.pointers.insert(
            "parent".into(),
            PointerDetail {
                target: None,
                writable: true,
            },
        );
        let mut new = old.clone();
        new.pointers.insert(
            "parent".into(),
            PointerDetail {
                target: Some(RelationTarget::Marker(ExternalMarker::External)),
                writable: true,
            },
        );
        assert!(translate_round(&delta, &[old], &[new]).is_empty());
    }

    #[test]
    fn incomplete_or_mismatched_snapshots_cannot_prove_a_typed_plan() {
        let state = snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')]);
        let mut partial = state.clone();
        partial.complete = false;
        partial.gaps = vec!["unread_root at cache_files (1)".into()];
        let delta = compare(&state, &partial).unwrap();
        assert!(delta.is_empty());
        let coverage = &residual(&delta, &[], &[])[0];
        assert_eq!(coverage.kind, OpaqueKind::Coverage);
        // The owner is told what was not read, not only that something was not.
        assert_eq!(coverage.sections, vec!["unread_root at cache_files (1)"]);

        let mut other = state.clone();
        other.blender_version = [5, 2, 1];
        assert_eq!(
            compare(&state, &other).unwrap_err().code,
            ErrorCode::Conflict
        );
    }

    #[test]
    fn snapshot_parsing_rejects_foreign_schema_and_duplicates() {
        let mut value =
            serde_json::to_value(snapshot(vec![entry("objects", "Cube", 'a', 'b', 'c')])).unwrap();
        assert!(StateSnapshot::parse(value.clone()).is_ok());
        let mut gaps = value.clone();
        gaps["gaps"] = json!(vec!["depth at scenes/Scene.x (8)"; MAX_STATE_GAPS + 1]);
        assert_eq!(
            StateSnapshot::parse(gaps).unwrap_err().code,
            ErrorCode::PluginProtocolError
        );
        value["schema"] = json!("blender-semantic-state/v1");
        assert_eq!(
            StateSnapshot::parse(value).unwrap_err().code,
            ErrorCode::ProtocolMismatch
        );
        let duplicated = serde_json::to_value(snapshot(vec![
            entry("objects", "Cube", 'a', 'b', 'c'),
            entry("objects", "Cube", 'a', 'b', 'c'),
        ]))
        .unwrap();
        assert!(StateSnapshot::parse(duplicated).is_err());
        let detail = json!({
            "root":"objects","name":"Cube","properties":{},"content":{},
            "pointers":{"parent":{"target":"external","writable":false},"data":{"target":{"root":"meshes","name":"Cube"},"writable":false},"track":{"target":null,"writable":true}},
            "collections":{}
        });
        let parsed: StateDetail = serde_json::from_value(detail).unwrap();
        assert_eq!(
            parsed.pointers["parent"].target,
            Some(RelationTarget::Marker(ExternalMarker::External))
        );
        assert_eq!(parsed.pointers["track"].target, None);
    }
}

#[cfg(test)]
mod replay_tests {
    //! In-memory stand-in for the Blender bridge. It models documents as typed maps, not Blender
    //! behaviour; real-Blender coverage lives in the native CI oracle.
    use super::*;
    use sha2::Digest as _;
    use std::sync::Mutex;

    #[derive(Debug, Clone, Default, PartialEq)]
    struct FakeId {
        rna_type: String,
        props: BTreeMap<String, Value>,
        pointers: BTreeMap<String, PointerDetail>,
        collections: BTreeMap<String, CollectionDetail>,
        content: BTreeMap<String, String>,
    }
    type Doc = BTreeMap<DatablockId, FakeId>;

    #[derive(Default)]
    struct FakeBridge {
        files: Mutex<BTreeMap<String, Doc>>,
        open: Mutex<Doc>,
        fail_on: Mutex<Option<(String, Error)>>,
        calls: Mutex<Vec<String>>,
        /// Report snapshots as truncated by a traversal budget.
        truncated: Mutex<bool>,
    }

    fn id(root: &str, name: &str) -> DatablockId {
        DatablockId {
            root: root.into(),
            name: name.into(),
        }
    }
    fn digest(value: &impl Serialize) -> String {
        hex::encode(sha2::Sha256::digest(serde_json::to_vec(value).unwrap()))
    }
    fn parse_ref(value: &Value) -> Result<DatablockId> {
        let text = value.as_str().ok_or_else(|| Error::invalid("ref"))?;
        let (root, name) = text
            .strip_prefix("ref:")
            .and_then(|rest| rest.split_once(':'))
            .ok_or_else(|| Error::invalid("ref"))?;
        Ok(id(root, name))
    }
    fn object(location: [f64; 3]) -> FakeId {
        let mut object = FakeId {
            rna_type: "Object".into(),
            ..FakeId::default()
        };
        object.props.insert("location".into(), json!(location));
        object.pointers.insert(
            "parent".into(),
            PointerDetail {
                target: None,
                writable: true,
            },
        );
        object
    }
    fn material(roughness: f64) -> FakeId {
        let mut material = FakeId {
            rna_type: "Material".into(),
            ..FakeId::default()
        };
        material.props.insert("roughness".into(), json!(roughness));
        material
    }
    fn collection(members: &[DatablockId]) -> FakeId {
        let mut collection = FakeId {
            rna_type: "Collection".into(),
            ..FakeId::default()
        };
        collection.collections.insert(
            "objects".into(),
            CollectionDetail {
                members: members
                    .iter()
                    .cloned()
                    .map(RelationTarget::Datablock)
                    .collect(),
                linkable: true,
            },
        );
        collection
    }

    impl FakeBridge {
        fn with_file(self, path: &str, doc: Doc) -> Self {
            self.files.lock().unwrap().insert(path.into(), doc);
            self
        }
        fn file(&self, path: &str) -> Doc {
            self.files.lock().unwrap()[path].clone()
        }
        /// Replays reproduce an exact target state, so they must opt out of the shared data
        /// guard, like the real bridge requires.
        fn require_allow_shared(args: &Value) -> Result<()> {
            if args.get("allow_shared") == Some(&Value::Bool(true)) {
                Ok(())
            } else {
                Err(Error::new(
                    ErrorCode::Conflict,
                    "Material 'Shared' is shared by 2 objects",
                ))
            }
        }

        fn snapshot(doc: &Doc, detail: &[DatablockId], truncated: bool) -> Value {
            let ids: Vec<_> = doc
                .iter()
                .map(|(key, item)| StateEntry {
                    root: key.root.clone(),
                    name: key.name.clone(),
                    rna_type: item.rna_type.clone(),
                    values: digest(&item.props),
                    relations: digest(&(&item.pointers, &item.collections)),
                    content: digest(&item.content),
                    complete: true,
                })
                .collect();
            let details: Vec<_> = detail
                .iter()
                .map(|key| {
                    let item = &doc[key];
                    StateDetail {
                        root: key.root.clone(),
                        name: key.name.clone(),
                        properties: item.props.clone(),
                        pointers: item.pointers.clone(),
                        collections: item.collections.clone(),
                        content: item.content.clone(),
                    }
                })
                .collect();
            serde_json::to_value(StateSnapshot {
                schema: STATE_SCHEMA.into(),
                blender_version: [4, 5, 14],
                generation: 1,
                complete: !truncated,
                ids,
                details,
                gaps: if truncated {
                    vec!["collection_items at objects/Cube.modifiers (5000)".into()]
                } else {
                    vec![]
                },
            })
            .unwrap()
        }
    }

    #[async_trait::async_trait]
    impl EffectBridge for FakeBridge {
        async fn call(&self, command: &str, args: Value) -> Result<Value> {
            self.calls.lock().unwrap().push(command.into());
            if let Some((failing, error)) = self.fail_on.lock().unwrap().clone()
                && failing == command
            {
                return Err(error);
            }
            let mut open = self.open.lock().unwrap();
            let target = |key: &str| -> Result<Option<DatablockId>> {
                match &args[key] {
                    Value::Null => Ok(None),
                    value => parse_ref(value).map(Some),
                }
            };
            match command {
                "driver.blender.file.open" => {
                    let path = args["path"].as_str().unwrap();
                    *open = self
                        .files
                        .lock()
                        .unwrap()
                        .get(path)
                        .cloned()
                        .ok_or_else(|| Error::new(ErrorCode::NotFound, "file"))?;
                    Ok(json!({"changed":true}))
                }
                "driver.blender.file.save" => {
                    let path = args["path"].as_str().unwrap();
                    self.files.lock().unwrap().insert(path.into(), open.clone());
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.state" => {
                    let detail: Vec<DatablockId> = args
                        .get("detail")
                        .map(|value| serde_json::from_value(value.clone()).unwrap())
                        .unwrap_or_default();
                    assert!(detail.len() <= DETAIL_BATCH);
                    Ok(Self::snapshot(
                        &open,
                        &detail,
                        *self.truncated.lock().unwrap(),
                    ))
                }
                REF_COMMAND => {
                    let key: DatablockId = serde_json::from_value(args.clone()).unwrap();
                    if !open.contains_key(&key) {
                        return Err(Error::new(ErrorCode::NotFound, "missing"));
                    }
                    Ok(json!({"ref":format!("ref:{}:{}", key.root, key.name)}))
                }
                "driver.blender.semantic.property.set" => {
                    Self::require_allow_shared(&args)?;
                    let key = target("ref")?.unwrap();
                    let property = args["property"].as_str().unwrap().to_owned();
                    if property == "locked" {
                        return Err(Error::invalid("RNA rejected the typed property value"));
                    }
                    let item = open.get_mut(&key).ok_or_else(|| Error::invalid("stale"))?;
                    item.props.insert(property, args["value"].clone());
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.relation.set" => {
                    Self::require_allow_shared(&args)?;
                    let key = target("ref")?.unwrap();
                    let to = target("target_ref")?;
                    let item = open.get_mut(&key).unwrap();
                    item.pointers
                        .get_mut(args["property"].as_str().unwrap())
                        .unwrap()
                        .target = to.map(RelationTarget::Datablock);
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.relation.link"
                | "driver.blender.semantic.relation.unlink" => {
                    Self::require_allow_shared(&args)?;
                    let key = target("ref")?.unwrap();
                    let member = RelationTarget::Datablock(target("target_ref")?.unwrap());
                    let item = open.get_mut(&key).unwrap();
                    let members = &mut item
                        .collections
                        .get_mut(args["property"].as_str().unwrap())
                        .unwrap()
                        .members;
                    if command.ends_with("link") && !command.ends_with("unlink") {
                        members.push(member);
                    } else {
                        members.retain(|value| value != &member);
                    }
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.datablock.create" => {
                    let key = id(
                        args["root"].as_str().unwrap(),
                        args["name"].as_str().unwrap(),
                    );
                    if open.contains_key(&key) {
                        return Err(Error::new(ErrorCode::Conflict, "exists"));
                    }
                    let fresh = match key.root.as_str() {
                        "materials" => material(0.5),
                        "collections" => collection(&[]),
                        _ => FakeId::default(),
                    };
                    open.insert(key, fresh);
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.object.create" => {
                    let key = id("objects", args["name"].as_str().unwrap());
                    open.insert(key, object([0.0, 0.0, 0.0]));
                    Ok(json!({"changed":true}))
                }
                "driver.blender.semantic.datablock.remove" => {
                    let key = target("ref")?.unwrap();
                    open.remove(&key);
                    Ok(json!({"changed":true}))
                }
                other => panic!("unexpected bridge command {other}"),
            }
        }
    }

    fn base_doc() -> Doc {
        BTreeMap::from([
            (id("objects", "Cube"), object([0.0, 0.0, 0.0])),
            (id("objects", "Anchor"), object([0.0, 0.0, 0.0])),
            (id("collections", "Props"), collection(&[])),
            (id("materials", "Old"), material(0.5)),
        ])
    }

    fn scripted_doc() -> Doc {
        let mut doc = base_doc();
        let cube = doc.get_mut(&id("objects", "Cube")).unwrap();
        cube.props.insert("location".into(), json!([2.0, 0.0, 0.0]));
        cube.pointers.get_mut("parent").unwrap().target =
            Some(RelationTarget::Datablock(id("objects", "Anchor")));
        doc.insert(
            id("collections", "Props"),
            collection(&[id("objects", "Cube")]),
        );
        doc.remove(&id("materials", "Old"));
        doc.insert(id("materials", "New"), material(0.2));
        doc.insert(id("objects", "Lamp"), object([0.0, 1.0, 0.0]));
        doc
    }

    #[tokio::test]
    async fn replay_converges_to_a_fully_typed_plan_and_apply_persists_it() {
        let bridge = FakeBridge::default()
            .with_file("scene.blend", base_doc())
            .with_file("shadow/base.blend", base_doc())
            .with_file("shadow/target.blend", scripted_doc());
        let report = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap();
        assert!(report.fully_typed, "{:?}", report.opaque);
        // Even a fully typed plan says what no snapshot looks at.
        assert_eq!(report.not_observed.len(), NOT_OBSERVED.len());
        assert_eq!(report.replay_state, report.target_state);
        assert!(report.rounds >= 2, "new datablocks need a second round");
        assert!(report.typed.contains(&TypedChange::RemoveDatablock {
            id: id("materials", "Old")
        }));
        assert!(report.typed.contains(&TypedChange::SetProperty {
            id: id("materials", "New"),
            property: "roughness".into(),
            value: json!(0.2),
        }));
        assert_eq!(
            bridge.file("shadow/base.blend"),
            base_doc(),
            "planning never saves"
        );
        assert_eq!(
            *bridge.open.lock().unwrap(),
            base_doc(),
            "planning leaves none of its changes in the open document"
        );

        let applied = apply(
            &bridge,
            "scene.blend",
            &report.typed,
            &report.base_state,
            &report.replay_state,
        )
        .await
        .unwrap();
        assert!(applied.verified && applied.persisted, "{applied:?}");
        assert_eq!(bridge.file("scene.blend"), scripted_doc());
    }

    #[tokio::test]
    async fn untyped_content_stays_opaque_and_typed_only_apply_matches_the_replay() {
        let mut target = scripted_doc();
        target
            .get_mut(&id("objects", "Cube"))
            .unwrap()
            .content
            .insert("modifiers".into(), "bevel".into());
        target
            .get_mut(&id("objects", "Anchor"))
            .unwrap()
            .props
            .insert("locked".into(), json!(true));
        target
            .get_mut(&id("objects", "Cube"))
            .unwrap()
            .props
            .insert("locked".into(), json!(false));
        let mut base = base_doc();
        base.get_mut(&id("objects", "Anchor"))
            .unwrap()
            .props
            .insert("locked".into(), json!(false));
        base.get_mut(&id("objects", "Cube"))
            .unwrap()
            .props
            .insert("locked".into(), json!(true));
        let bridge = FakeBridge::default()
            .with_file("scene.blend", base.clone())
            .with_file("shadow/base.blend", base.clone())
            .with_file("shadow/target.blend", target.clone());
        let report = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap();
        assert!(!report.fully_typed);
        assert_ne!(report.replay_state, report.target_state);
        let cube_content = OpaqueChange {
            id: Some(id("objects", "Cube")),
            kind: OpaqueKind::Content,
            sections: vec!["modifiers".into()],
        };
        assert!(report.opaque.contains(&cube_content), "{:?}", report.opaque);
        assert!(
            report
                .opaque
                .iter()
                .any(|change| change.kind == OpaqueKind::Values
                    && change.sections == vec!["locked".to_string()]),
            "a rejected property stays in the residual: {:?}",
            report.opaque
        );

        let applied = apply(
            &bridge,
            "scene.blend",
            &report.typed,
            &report.base_state,
            &report.replay_state,
        )
        .await
        .unwrap();
        assert!(applied.verified && applied.persisted);
        let saved = bridge.file("scene.blend");
        assert_ne!(saved, target, "opaque effects are not reproduced");
        assert_eq!(saved[&id("objects", "Cube")].content, BTreeMap::new());
    }

    #[tokio::test]
    async fn drifted_file_is_a_conflict_and_nothing_is_saved() {
        let bridge = FakeBridge::default()
            .with_file("shadow/base.blend", base_doc())
            .with_file("shadow/target.blend", scripted_doc());
        let report = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap();
        let mut drifted = base_doc();
        drifted.remove(&id("materials", "Old"));
        let bridge = bridge.with_file("scene.blend", drifted.clone());
        let error = apply(
            &bridge,
            "scene.blend",
            &report.typed,
            &report.base_state,
            &report.replay_state,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(bridge.file("scene.blend"), drifted);
        assert!(
            !bridge
                .calls
                .lock()
                .unwrap()
                .contains(&"driver.blender.file.save".to_string())
        );
    }

    #[tokio::test]
    async fn a_truncated_snapshot_never_verifies_and_nothing_is_saved() {
        let bridge = FakeBridge::default()
            .with_file("scene.blend", base_doc())
            .with_file("shadow/base.blend", base_doc())
            .with_file("shadow/target.blend", scripted_doc());
        let report = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap();
        *bridge.truncated.lock().unwrap() = true;
        let error = apply(
            &bridge,
            "scene.blend",
            &report.typed,
            &report.base_state,
            &report.replay_state,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ResourceExhausted);
        assert_eq!(bridge.file("scene.blend"), base_doc());
        let calls = bridge.calls.lock().unwrap();
        assert!(!calls.contains(&"driver.blender.file.save".to_string()));
        // Planning mutated its own replay document; only the calls made by apply matter here.
        let opened = calls
            .iter()
            .rposition(|call| call == "driver.blender.file.open")
            .unwrap();
        assert!(
            calls[opened..]
                .iter()
                .all(|call| call == "driver.blender.file.open"
                    || call == "driver.blender.semantic.state"),
            "no change is attempted on a truncated base: {calls:?}"
        );
        drop(calls);

        let full = StateSnapshot::parse(FakeBridge::snapshot(&base_doc(), &[], false)).unwrap();
        let partial = StateSnapshot::parse(FakeBridge::snapshot(&base_doc(), &[], true)).unwrap();
        assert_ne!(
            state_digest(&full).unwrap(),
            state_digest(&partial).unwrap(),
            "a truncated reading never compares equal to a full one"
        );
    }

    #[tokio::test]
    async fn an_unexpected_base_is_a_conflict_before_any_change() {
        let bridge = FakeBridge::default()
            .with_file("shadow/base.blend", base_doc())
            .with_file("shadow/target.blend", scripted_doc());
        let report = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap();
        let mut extra = base_doc();
        extra.insert(id("materials", "Unrelated"), material(0.9));
        let bridge = bridge.with_file("scene.blend", extra.clone());
        let error = apply(
            &bridge,
            "scene.blend",
            &report.typed,
            &report.base_state,
            &report.replay_state,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(bridge.file("scene.blend"), extra);
        let calls = bridge.calls.lock().unwrap();
        let opened = calls
            .iter()
            .rposition(|call| call == "driver.blender.file.open")
            .unwrap();
        assert!(
            calls[opened..]
                .iter()
                .all(|call| call == "driver.blender.file.open"
                    || call == "driver.blender.semantic.state"),
            "no change is attempted on an unexpected base: {calls:?}"
        );
    }

    #[tokio::test]
    async fn uncertain_bridge_outcome_stops_planning_without_retry() {
        let bridge = FakeBridge::default()
            .with_file("shadow/base.blend", base_doc())
            .with_file("shadow/target.blend", scripted_doc());
        *bridge.fail_on.lock().unwrap() = Some((
            "driver.blender.semantic.relation.set".into(),
            Error::new(ErrorCode::Timeout, "bridge timed out").uncertain(),
        ));
        let error = plan(&bridge, "shadow/base.blend", "shadow/target.blend")
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        let attempts = bridge
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "driver.blender.semantic.relation.set")
            .count();
        assert_eq!(attempts, 1);
    }
}
