//! In-memory reference adapter.
//!
//! A toy document model that exercises every construct the engine handles: managed
//! values, relations, a bulk channel, keyed and positional collections, sensitive
//! content, untyped content and truncated reads. It exists to test the engine, to run
//! the conformance kit against something small, and as a worked example for adapter
//! authors. It is a fixture, not a model of any real application.

use crate::{
    ApiSchema, AppIdentity, BulkChannelSchema, BulkDescriptor, BulkDtype, CollectionSchema,
    ConstructorSchema, ContractError, Digest, EFFECT_CONTRACT_VERSION, EffectAdapter, EffectOp,
    EvidenceItem, MemberId, MemberIdentity, NodeAddress, ParamSchema, ParamValue, PathSegment,
    PropertyClass, PropertySchema, Result, StateNode, StateTree, TypeSchema, ValueKind, ValueSpec,
    canonical_digest, invalid,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

pub const APP_ID: &str = "reference";
/// Constructible, removable root of `Item` nodes.
pub const ITEMS: &str = "items";
/// Root of `Item` nodes that typed operations can neither create nor remove.
pub const ARCHIVE: &str = "archive";
pub const ITEM: &str = "Item";
pub const LAYER: &str = "Layer";
pub const MODES: [&str; 3] = ["A", "B", "C"];

#[derive(Debug, Clone, PartialEq)]
pub struct BulkPayload {
    pub dtype: BulkDtype,
    pub shape: Vec<u64>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToyNode {
    pub kind: String,
    pub values: BTreeMap<String, Value>,
    pub relations: BTreeMap<String, Option<NodeAddress>>,
    pub bulk: BTreeMap<String, BulkPayload>,
    /// Content the schema does not type.
    pub blob: String,
    /// Content the schema marks sensitive.
    pub secret: Option<String>,
    pub items: BTreeMap<String, ToyNode>,
    pub layers: Vec<ToyNode>,
    /// Simulates a read that ran out of budget: `blob` is then not observed.
    pub truncated: bool,
}

impl ToyNode {
    /// An `Item` as its constructor creates it.
    pub fn item(mode: &str) -> Self {
        Self {
            kind: ITEM.into(),
            values: BTreeMap::from([
                ("value".to_string(), json!(0.0)),
                ("mode".to_string(), json!(mode)),
                ("label".to_string(), json!("")),
            ]),
            relations: BTreeMap::from([("link".to_string(), None)]),
            bulk: BTreeMap::new(),
            blob: String::new(),
            secret: None,
            items: BTreeMap::new(),
            layers: Vec::new(),
            truncated: false,
        }
    }

    /// A `Layer` as its constructor creates it.
    pub fn layer() -> Self {
        Self {
            kind: LAYER.into(),
            values: BTreeMap::from([("weight".to_string(), json!(0))]),
            relations: BTreeMap::new(),
            bulk: BTreeMap::new(),
            blob: String::new(),
            secret: None,
            items: BTreeMap::new(),
            layers: Vec::new(),
            truncated: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToyDocument {
    pub roots: BTreeMap<String, BTreeMap<String, ToyNode>>,
}

impl ToyDocument {
    pub fn insert(&mut self, root: &str, key: &str, node: ToyNode) {
        self.roots
            .entry(root.into())
            .or_default()
            .insert(key.into(), node);
    }

    pub fn node(&self, address: &NodeAddress) -> Option<&ToyNode> {
        let mut node = self.roots.get(&address.root)?.get(&address.key)?;
        for pair in address.path.chunks(2) {
            node = match pair {
                [PathSegment::Field(f), PathSegment::Member(k)] if f == "items" => {
                    node.items.get(k)?
                }
                [PathSegment::Field(f), PathSegment::Index(i)] if f == "layers" => {
                    node.layers.get(*i as usize)?
                }
                _ => return None,
            };
        }
        Some(node)
    }

    pub fn node_mut(&mut self, address: &NodeAddress) -> Option<&mut ToyNode> {
        let mut node = self.roots.get_mut(&address.root)?.get_mut(&address.key)?;
        for pair in address.path.chunks(2) {
            node = match pair {
                [PathSegment::Field(f), PathSegment::Member(k)] if f == "items" => {
                    node.items.get_mut(k)?
                }
                [PathSegment::Field(f), PathSegment::Index(i)] if f == "layers" => {
                    node.layers.get_mut(*i as usize)?
                }
                _ => return None,
            };
        }
        Some(node)
    }
}

fn spec(kind: ValueKind) -> ValueSpec {
    ValueSpec {
        kind,
        element: None,
        shape: Vec::new(),
        min: None,
        max: None,
        enum_items: Vec::new(),
    }
}

fn property(id: &str, class: PropertyClass, value: Option<ValueSpec>) -> PropertySchema {
    PropertySchema {
        id: id.into(),
        class,
        value,
        target: None,
        channel: None,
        reason: None,
    }
}

fn modes() -> ValueSpec {
    ValueSpec {
        enum_items: MODES.iter().map(|m| (*m).to_string()).collect(),
        ..spec(ValueKind::Enum)
    }
}

/// Schema of the reference document model.
pub fn reference_schema() -> ApiSchema {
    let item = TypeSchema {
        id: ITEM.into(),
        base: None,
        properties: vec![
            property(
                "value",
                PropertyClass::Managed,
                Some(ValueSpec {
                    min: Some(0.0),
                    max: Some(100.0),
                    ..spec(ValueKind::Float)
                }),
            ),
            property("mode", PropertyClass::Managed, Some(modes())),
            property(
                "label",
                PropertyClass::Managed,
                Some(spec(ValueKind::String)),
            ),
            PropertySchema {
                target: Some(ITEM.into()),
                ..property("link", PropertyClass::Relation, None)
            },
            PropertySchema {
                channel: Some(BulkChannelSchema {
                    dtype: BulkDtype::Float32,
                    components: 2,
                }),
                ..property("points", PropertyClass::Bulk, None)
            },
            property(
                "secret",
                PropertyClass::Sensitive,
                Some(spec(ValueKind::String)),
            ),
        ],
        collections: vec![
            CollectionSchema {
                id: "items".into(),
                element_type: ITEM.into(),
                identity: MemberIdentity::Keyed,
                constructors: vec![ConstructorSchema {
                    id: "new".into(),
                    params: vec![ParamSchema {
                        id: "mode".into(),
                        required: true,
                        value: Some(modes()),
                        reference: None,
                    }],
                    variant_param: Some("mode".into()),
                }],
                removable: true,
                movable: false,
            },
            CollectionSchema {
                id: "layers".into(),
                element_type: LAYER.into(),
                identity: MemberIdentity::Positional,
                constructors: vec![ConstructorSchema {
                    id: "new".into(),
                    params: Vec::new(),
                    variant_param: None,
                }],
                removable: true,
                movable: false,
            },
        ],
        nested: Vec::new(),
    };
    let layer = TypeSchema {
        id: LAYER.into(),
        base: None,
        properties: vec![property(
            "weight",
            PropertyClass::Managed,
            Some(ValueSpec {
                min: Some(0.0),
                max: Some(10.0),
                ..spec(ValueKind::Int)
            }),
        )],
        collections: Vec::new(),
        nested: Vec::new(),
    };
    let root = |id: &str, open: bool| CollectionSchema {
        id: id.into(),
        element_type: ITEM.into(),
        identity: MemberIdentity::Keyed,
        constructors: if open {
            vec![ConstructorSchema {
                id: "new".into(),
                params: Vec::new(),
                variant_param: None,
            }]
        } else {
            Vec::new()
        },
        removable: open,
        movable: false,
    };
    ApiSchema {
        contract_version: EFFECT_CONTRACT_VERSION,
        app: AppIdentity {
            id: APP_ID.into(),
            version: "1".into(),
            build: None,
        },
        roots: vec![root(ITEMS, true), root(ARCHIVE, false)],
        types: vec![item, layer],
    }
}

fn node_state(address: NodeAddress, node: &ToyNode) -> Result<StateNode> {
    let mut children = Vec::new();
    for (key, child) in &node.items {
        children.push(node_state(
            address.child([
                PathSegment::Field("items".into()),
                PathSegment::Member(key.clone()),
            ]),
            child,
        )?);
    }
    for (index, child) in node.layers.iter().enumerate() {
        children.push(node_state(
            address.child([
                PathSegment::Field("layers".into()),
                PathSegment::Index(index as u32),
            ]),
            child,
        )?);
    }
    let bulk = node
        .bulk
        .iter()
        .map(|(channel, payload)| {
            (
                channel.clone(),
                BulkDescriptor {
                    dtype: payload.dtype,
                    shape: payload.shape.clone(),
                    sha256: Digest::of_bytes(&payload.bytes),
                },
            )
        })
        .collect();
    let blob = (!node.truncated).then_some(&node.blob);
    let opaque = canonical_digest(&json!({"blob": blob, "secret": node.secret}))?;
    let mut state = StateNode::sealed(
        address,
        node.kind.clone(),
        node.values.clone(),
        node.relations.clone(),
        bulk,
        opaque,
        children,
        !node.truncated,
    )?;
    if node.truncated {
        state.truncation = Some("reference read budget".into());
    }
    Ok(state)
}

/// State tree of `document` as the reference adapter reports it.
pub fn document_state(schema: &ApiSchema, document: &ToyDocument) -> Result<StateTree> {
    let mut nodes = Vec::new();
    for (root, members) in &document.roots {
        for (key, node) in members {
            nodes.push(node_state(
                NodeAddress::document_node(root.clone(), key.clone()),
                node,
            )?);
        }
    }
    Ok(StateTree {
        contract_version: EFFECT_CONTRACT_VERSION,
        app: schema.app.clone(),
        schema_digest: schema.digest()?,
        nodes,
    })
}

#[derive(Debug, Default)]
struct Session {
    documents: BTreeMap<String, ToyDocument>,
    open: Option<(String, ToyDocument)>,
    saves: usize,
}

/// Reference [`EffectAdapter`] over in-memory documents keyed by path.
#[derive(Debug)]
pub struct ReferenceAdapter {
    schema: ApiSchema,
    session: Mutex<Session>,
    /// Planted defect for conformance tests: a property that is declared managed but
    /// silently reverts to its constructor default on save.
    unpersisted: Option<String>,
}

impl Default for ReferenceAdapter {
    fn default() -> Self {
        Self::new()
    }
}

fn stale(message: &str) -> ContractError {
    ContractError::Stale(message.into())
}

impl ReferenceAdapter {
    pub fn new() -> Self {
        Self {
            schema: reference_schema(),
            session: Mutex::new(Session::default()),
            unpersisted: None,
        }
    }

    /// An adapter whose saves drop `property`, as a buggy adapter would. Only for
    /// proving that the conformance kit catches a managed property that does not persist.
    pub fn with_unpersisted(property: &str) -> Self {
        Self {
            unpersisted: Some(property.into()),
            ..Self::new()
        }
    }

    fn session(&self) -> Result<MutexGuard<'_, Session>> {
        self.session
            .lock()
            .map_err(|_| ContractError::Unknown("reference session lock poisoned".into()))
    }

    pub fn insert(&self, path: &str, document: ToyDocument) -> Result<()> {
        self.session()?.documents.insert(path.into(), document);
        Ok(())
    }

    pub fn document(&self, path: &str) -> Result<Option<ToyDocument>> {
        Ok(self.session()?.documents.get(path).cloned())
    }

    /// Number of saves performed, so tests can prove a refused apply wrote nothing.
    pub fn saves(&self) -> Result<usize> {
        Ok(self.session()?.saves)
    }

    fn source(&self, session: &Session, path: &str) -> Result<ToyDocument> {
        session
            .documents
            .get(path)
            .cloned()
            .ok_or_else(|| invalid(format!("unknown source document {path}")))
    }
}

fn revert(node: &mut ToyNode, property: &str) {
    let fresh = if node.kind == LAYER {
        ToyNode::layer()
    } else {
        ToyNode::item(MODES[0])
    };
    if let Some(default) = fresh.values.get(property) {
        node.values.insert(property.into(), default.clone());
    }
    for child in node.items.values_mut().chain(node.layers.iter_mut()) {
        revert(child, property);
    }
}

fn open_document(session: &mut Session) -> Result<&mut ToyDocument> {
    session
        .open
        .as_mut()
        .map(|(_, document)| document)
        .ok_or_else(|| invalid("no document is open"))
}

fn apply_op(document: &mut ToyDocument, op: &EffectOp, source: &ToyDocument) -> Result<()> {
    match op {
        EffectOp::SetValue {
            node,
            node_type,
            property,
            value,
        } => {
            let target = document
                .node_mut(node)
                .ok_or_else(|| stale("node is gone"))?;
            if &target.kind != node_type {
                return Err(invalid("node type does not match"));
            }
            target.values.insert(property.clone(), value.clone());
        }
        EffectOp::SetRelation {
            node,
            node_type,
            property,
            target,
        } => {
            if let Some(t) = target
                && document.node(t).is_none()
            {
                return Err(invalid("relation target does not exist"));
            }
            let owner = document
                .node_mut(node)
                .ok_or_else(|| stale("node is gone"))?;
            if &owner.kind != node_type {
                return Err(invalid("node type does not match"));
            }
            owner.relations.insert(property.clone(), target.clone());
        }
        EffectOp::CreateNode { root, key, .. } => {
            let members = document.roots.entry(root.clone()).or_default();
            if members.contains_key(key) {
                return Err(stale("node already exists"));
            }
            members.insert(key.clone(), ToyNode::item(MODES[0]));
        }
        EffectOp::RemoveNode { root, key, .. } => {
            document
                .roots
                .get_mut(root)
                .and_then(|members| members.remove(key))
                .ok_or_else(|| stale("node is gone"))?;
        }
        EffectOp::AddMember {
            collection,
            key,
            params,
            ..
        } => {
            let owner = document
                .node_mut(&collection.owner)
                .ok_or_else(|| stale("owner is gone"))?;
            match (collection.collection.as_str(), key) {
                ("items", Some(key)) => {
                    let Some(ParamValue::Value(Value::String(mode))) = params.get("mode") else {
                        return Err(invalid("mode is required"));
                    };
                    if owner.items.contains_key(key) {
                        return Err(stale("member already exists"));
                    }
                    owner.items.insert(key.clone(), ToyNode::item(mode));
                }
                ("layers", None) => owner.layers.push(ToyNode::layer()),
                _ => return Err(invalid("unknown collection")),
            }
        }
        EffectOp::RemoveMember { collection, member } => {
            let owner = document
                .node_mut(&collection.owner)
                .ok_or_else(|| stale("owner is gone"))?;
            match (collection.collection.as_str(), member) {
                ("items", MemberId::Key(key)) => {
                    owner
                        .items
                        .remove(key)
                        .ok_or_else(|| stale("member is gone"))?;
                }
                ("layers", MemberId::Index(index)) if (*index as usize) < owner.layers.len() => {
                    owner.layers.remove(*index as usize);
                }
                _ => return Err(stale("member is gone")),
            }
        }
        EffectOp::MoveMember { .. } => return Err(invalid("no movable collection")),
        EffectOp::WriteBulk {
            node,
            channel,
            dtype,
            shape,
            sha256,
            ..
        } => {
            let payload = source
                .node(node)
                .and_then(|n| n.bulk.get(channel))
                .ok_or_else(|| stale("bulk channel is missing in the source"))?;
            if Digest::of_bytes(&payload.bytes) != *sha256
                || payload.dtype != *dtype
                || payload.shape != *shape
            {
                return Err(stale("bulk channel in the source no longer matches"));
            }
            document
                .node_mut(node)
                .ok_or_else(|| stale("node is gone"))?
                .bulk
                .insert(channel.clone(), payload.clone());
        }
        EffectOp::AdoptSubtree { .. } | EffectOp::AdoptDocument { .. } => {
            return Err(invalid("adoption goes through adopt"));
        }
    }
    Ok(())
}

#[async_trait]
impl EffectAdapter for ReferenceAdapter {
    async fn schema(&self) -> Result<ApiSchema> {
        Ok(self.schema.clone())
    }

    async fn open_scratch(&self, document: &str) -> Result<()> {
        let mut session = self.session()?;
        let copy = self.source(&session, document)?;
        session.open = Some((document.into(), copy));
        Ok(())
    }

    async fn state(&self, _detail: &[NodeAddress]) -> Result<StateTree> {
        let mut session = self.session()?;
        document_state(&self.schema, open_document(&mut session)?)
    }

    async fn apply(&self, op: &EffectOp, source: &str) -> Result<()> {
        op.validate(&self.schema)?;
        let mut session = self.session()?;
        let source = self.source(&session, source)?;
        let document = open_document(&mut session)?;
        // Work on a copy so a rejected operation leaves the open document untouched.
        let mut next = document.clone();
        apply_op(&mut next, op, &source)?;
        *document = next;
        Ok(())
    }

    async fn adopt(&self, op: &EffectOp, source: &str) -> Result<()> {
        op.validate(&self.schema)?;
        let mut session = self.session()?;
        let source = self.source(&session, source)?;
        let document = open_document(&mut session)?;
        match op {
            EffectOp::AdoptSubtree { node, sha256, .. } => {
                if !node.path.is_empty() {
                    return Err(invalid("the reference adapter adopts document nodes only"));
                }
                let adopted = source
                    .node(node)
                    .ok_or_else(|| stale("adopted node is missing in the source"))?;
                if node_state(node.clone(), adopted)?.node_digest()? != *sha256 {
                    return Err(stale("adopted node no longer matches the plan"));
                }
                document.insert(&node.root, &node.key, adopted.clone());
            }
            EffectOp::AdoptDocument { sha256 } => {
                if document_state(&self.schema, &source)?.digest()? != *sha256 {
                    return Err(stale("source document no longer matches the plan"));
                }
                *document = source;
            }
            _ => return Err(invalid("typed operations go through apply")),
        }
        Ok(())
    }

    async fn summarize(&self, node: &NodeAddress) -> Result<Vec<EvidenceItem>> {
        let mut session = self.session()?;
        let document = open_document(&mut session)?;
        let Some(found) = document.node(node) else {
            return Ok(Vec::new());
        };
        let fact = |field: &str, value: Value| EvidenceItem {
            field: field.into(),
            before: None,
            after: Some(value),
        };
        Ok(vec![
            fact("members", json!(found.items.len())),
            fact("layers", json!(found.layers.len())),
            fact("blob_bytes", json!(found.blob.len())),
        ])
    }

    async fn save_and_reopen(&self) -> Result<StateTree> {
        let mut session = self.session()?;
        let (path, mut document) = session
            .open
            .clone()
            .ok_or_else(|| invalid("no document is open"))?;
        if let Some(property) = &self.unpersisted {
            for members in document.roots.values_mut() {
                for node in members.values_mut() {
                    revert(node, property);
                }
            }
        }
        session.documents.insert(path.clone(), document.clone());
        session.open = Some((path, document.clone()));
        session.saves += 1;
        document_state(&self.schema, &document)
    }
}
