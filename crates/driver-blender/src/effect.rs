//! Effect comparison between two `driver.blender.semantic.state` snapshots.
//!
//! Nothing here looks at the code that produced a state. A target state (for example the result of
//! a script run against a copy of a file) is compared with a current state, and the difference is
//! expressed with the driver's existing typed mutations. Differences without a typed mutation are
//! reported as opaque, never approximated.
//!
//! Translation is one round of a fix-point: a caller applies the returned operations to a replay
//! copy, snapshots it again and repeats until no operation is produced. Whatever still differs from
//! the target at that point is the opaque residual. A typed plan is therefore only claimed after
//! the replay has been observed to converge, not because a rule said it should.
use semwright_types::{Error, ErrorCode, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const STATE_SCHEMA: &str = "blender-semantic-state/v1";
/// Datablocks the driver can expand per `semantic.state` call.
pub const DETAIL_BATCH: usize = 8;

const SIMPLE_CREATE_ROOTS: &[&str] = &[
    "actions",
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatablockId {
    pub root: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RelationTarget {
    Datablock(DatablockId),
    Marker(ExternalMarker),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalMarker {
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDetail {
    pub target: Option<RelationTarget>,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionDetail {
    pub members: Vec<RelationTarget>,
    pub linkable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateSnapshot {
    pub schema: String,
    pub blender_version: [u64; 3],
    pub generation: u64,
    pub complete: bool,
    pub ids: Vec<StateEntry>,
    pub details: Vec<StateDetail>,
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Aspect {
    Values,
    Relations,
    Content,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedDatablock {
    pub id: DatablockId,
    pub rna_type: String,
    pub aspects: BTreeSet<Aspect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StateDelta {
    pub added: Vec<DatablockId>,
    pub removed: Vec<DatablockId>,
    pub changed: Vec<ChangedDatablock>,
    /// False when either snapshot hit a traversal budget: an empty delta then proves nothing.
    pub complete: bool,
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
                args: json!({"property":property,"value":value}),
                refs: vec![("ref", Some(id.clone()))],
            },
            Self::SetPointer {
                id,
                property,
                target,
            } => DriverCall {
                command: "driver.blender.semantic.relation.set",
                args: json!({"property":property}),
                refs: vec![("ref", Some(id.clone())), ("target_ref", target.clone())],
            },
            Self::Link {
                id,
                property,
                member,
            } => DriverCall {
                command: "driver.blender.semantic.relation.link",
                args: json!({"property":property}),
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
                args: json!({"property":property}),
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
        {
            if let Some(Value::String(kind)) = after.properties.get(*property) {
                changes.push(TypedChange::CreateDatablock {
                    id: id.clone(),
                    kind: Some(kind.clone()),
                });
            }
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpaqueChange {
    pub id: Option<DatablockId>,
    pub kind: OpaqueKind,
    /// Property or content-section names that differ, when the details allowed narrowing it.
    pub sections: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
        out.push(OpaqueChange {
            id: None,
            kind: OpaqueKind::Coverage,
            sections: vec![],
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
        let delta = compare(&state, &partial).unwrap();
        assert!(delta.is_empty());
        assert_eq!(residual(&delta, &[], &[])[0].kind, OpaqueKind::Coverage);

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
        value["schema"] = json!("blender-semantic-state/v0");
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
