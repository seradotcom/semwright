use crate::{
    ApiSchema, AppIdentity, BulkDtype, Digest, EFFECT_CONTRACT_VERSION, MAX_PATH_DEPTH,
    MAX_STATE_NODES, MemberIdentity, PropertyClass, Result, canonical_digest, check, content_key,
    identifier, invalid, strict_decode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One step below a root node. A collection member is addressed by `field` naming the
/// collection followed by `member` (keyed collections) or `index` (positional ones).
/// An owned sub-structure is addressed by `field` alone.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PathSegment {
    Field(String),
    Member(String),
    Index(u32),
}

/// Stable address of a node: a root collection, the key of a document-level node in
/// it, and an optional path into that node. Identity is by name or key; positions
/// appear only inside positional collections.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(deny_unknown_fields)]
pub struct NodeAddress {
    pub root: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathSegment>,
}

impl NodeAddress {
    pub fn document_node(root: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            key: key.into(),
            path: Vec::new(),
        }
    }

    pub fn child(&self, segments: impl IntoIterator<Item = PathSegment>) -> Self {
        let mut path = self.path.clone();
        path.extend(segments);
        Self {
            root: self.root.clone(),
            key: self.key.clone(),
            path,
        }
    }

    pub fn validate(&self) -> Result<()> {
        identifier(&self.root, "address root")?;
        content_key(&self.key, "address key")?;
        check(
            self.path.len() <= MAX_PATH_DEPTH * 2,
            "address path exceeds depth limit",
        )?;
        let mut previous_field = false;
        for segment in &self.path {
            match segment {
                PathSegment::Field(name) => {
                    identifier(name, "address field")?;
                    previous_field = true;
                }
                PathSegment::Member(key) => {
                    content_key(key, "address member")?;
                    check(previous_field, "member segment must follow a field")?;
                    previous_field = false;
                }
                PathSegment::Index(_) => {
                    check(previous_field, "index segment must follow a field")?;
                    previous_field = false;
                }
            }
        }
        Ok(())
    }

    /// True when `self` lies strictly below `ancestor`.
    pub fn is_below(&self, ancestor: &NodeAddress) -> bool {
        self.root == ancestor.root
            && self.key == ancestor.key
            && self.path.len() > ancestor.path.len()
            && self.path.starts_with(&ancestor.path)
    }
}

/// Identifies a member inside a collection.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemberId {
    Key(String),
    Index(u32),
}

impl MemberId {
    pub(crate) fn validate(&self, identity: MemberIdentity) -> Result<()> {
        match (self, identity) {
            (Self::Key(key), MemberIdentity::Keyed) => content_key(key, "member key"),
            (Self::Index(_), MemberIdentity::Positional) => Ok(()),
            _ => Err(invalid("member id does not match collection identity")),
        }
    }
}

/// Shape and digest of one bulk channel. The payload itself never enters the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkDescriptor {
    pub dtype: BulkDtype,
    pub shape: Vec<u64>,
    pub sha256: Digest,
}

/// Merkle digests of one node. `children` covers the ordered child list, so two
/// subtrees compare in constant time and detail is requested only where they differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeDigests {
    pub values: Digest,
    pub relations: Digest,
    pub bulk: Digest,
    /// Adapter-computed digest of everything the schema does not type.
    pub opaque: Digest,
    pub children: Digest,
}

/// One addressable node. Detail maps are optional: an adapter may report digests only
/// and return detail on demand. When detail is present it must match its digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateNode {
    pub address: NodeAddress,
    pub kind: String,
    pub digests: NodeDigests,
    /// False when the adapter stopped reading this subtree (budget, unsupported data).
    /// An incomplete subtree is never reported as unchanged.
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<BTreeMap<String, Option<NodeAddress>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bulk: Option<BTreeMap<String, BulkDescriptor>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<StateNode>,
}

#[derive(Serialize)]
struct ChildDigest<'a> {
    path: &'a [PathSegment],
    digest: Digest,
}

#[derive(Serialize)]
struct NodeDigestView<'a> {
    kind: &'a str,
    complete: bool,
    digests: &'a NodeDigests,
}

impl StateNode {
    /// Builds a node from full detail and computes all digests except `opaque`.
    pub fn sealed(
        address: NodeAddress,
        kind: impl Into<String>,
        values: BTreeMap<String, Value>,
        relations: BTreeMap<String, Option<NodeAddress>>,
        bulk: BTreeMap<String, BulkDescriptor>,
        opaque: Digest,
        children: Vec<StateNode>,
        complete: bool,
    ) -> Result<Self> {
        Ok(Self {
            digests: NodeDigests {
                values: canonical_digest(&values)?,
                relations: canonical_digest(&relations)?,
                bulk: canonical_digest(&bulk)?,
                opaque,
                children: children_digest(&children)?,
            },
            address,
            kind: kind.into(),
            complete,
            truncation: None,
            values: Some(values),
            relations: Some(relations),
            bulk: Some(bulk),
            children,
        })
    }

    /// Digest of the whole subtree rooted here.
    pub fn node_digest(&self) -> Result<Digest> {
        canonical_digest(&NodeDigestView {
            kind: &self.kind,
            complete: self.complete,
            digests: &self.digests,
        })
    }

    /// True when this node and every descendant were read completely.
    pub fn subtree_complete(&self) -> bool {
        self.complete && self.children.iter().all(StateNode::subtree_complete)
    }

    fn verify(&self, depth: usize, count: &mut usize) -> Result<()> {
        check(depth <= MAX_PATH_DEPTH, "state tree exceeds depth limit")?;
        *count += 1;
        check(*count <= MAX_STATE_NODES, "state tree exceeds node limit")?;
        self.address.validate()?;
        identifier(&self.kind, "node kind")?;
        check(
            self.complete || self.truncation.is_some(),
            "incomplete node must state its truncation reason",
        )?;
        if let Some(values) = &self.values {
            check(
                canonical_digest(values)? == self.digests.values,
                "values digest does not match detail",
            )?;
        }
        if let Some(relations) = &self.relations {
            check(
                canonical_digest(relations)? == self.digests.relations,
                "relations digest does not match detail",
            )?;
        }
        if let Some(bulk) = &self.bulk {
            check(
                canonical_digest(bulk)? == self.digests.bulk,
                "bulk digest does not match detail",
            )?;
        }
        check(
            children_digest(&self.children)? == self.digests.children,
            "children digest does not match children",
        )?;
        let mut seen = BTreeSet::new();
        for child in &self.children {
            check(
                child.address.is_below(&self.address),
                "child address must extend its parent address",
            )?;
            check(seen.insert(&child.address.path), "duplicate child address")?;
            child.verify(depth + 1, count)?;
        }
        Ok(())
    }

    fn validate_against(&self, schema: &ApiSchema) -> Result<()> {
        let at = &self.kind;
        check(
            schema.type_schema(&self.kind).is_some(),
            format!("unknown node kind {at}"),
        )?;
        for property in self.values.iter().flat_map(BTreeMap::keys) {
            let class = schema.property(&self.kind, property).map(|p| p.class);
            check(
                class == Some(PropertyClass::Managed),
                format!("{at}.{property}: values detail carries managed properties only"),
            )?;
        }
        for property in self.relations.iter().flat_map(BTreeMap::keys) {
            let class = schema.property(&self.kind, property).map(|p| p.class);
            check(
                class == Some(PropertyClass::Relation),
                format!("{at}.{property}: relations detail carries relations only"),
            )?;
        }
        for (property, descriptor) in self.bulk.iter().flat_map(BTreeMap::iter) {
            let channel = schema
                .property(&self.kind, property)
                .filter(|p| p.class == PropertyClass::Bulk)
                .and_then(|p| p.channel);
            check(
                channel.is_some_and(|c| c.dtype == descriptor.dtype),
                format!("{at}.{property}: bulk detail must match a bulk channel"),
            )?;
        }
        for child in &self.children {
            let relative = &child.address.path[self.address.path.len()..];
            let element = match relative {
                [PathSegment::Field(field)] => schema
                    .nested(&self.kind, field)
                    .map(|n| n.element_type.as_str()),
                [PathSegment::Field(field), PathSegment::Member(_)] => schema
                    .collection(&self.kind, field)
                    .filter(|c| c.identity == MemberIdentity::Keyed)
                    .map(|c| c.element_type.as_str()),
                [PathSegment::Field(field), PathSegment::Index(_)] => schema
                    .collection(&self.kind, field)
                    .filter(|c| c.identity == MemberIdentity::Positional)
                    .map(|c| c.element_type.as_str()),
                _ => None,
            };
            check(
                element.is_some_and(|e| schema.is_subtype(&child.kind, e)),
                format!(
                    "{at}: child {:?} is not declared by the schema",
                    child.address
                ),
            )?;
            child.validate_against(schema)?;
        }
        Ok(())
    }
}

fn children_digest(children: &[StateNode]) -> Result<Digest> {
    let entries = children
        .iter()
        .map(|c| {
            Ok(ChildDigest {
                path: &c.address.path,
                digest: c.node_digest()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    canonical_digest(&entries)
}

/// Document state as seen through one schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StateTree {
    pub contract_version: u32,
    pub app: AppIdentity,
    pub schema_digest: Digest,
    pub nodes: Vec<StateNode>,
}

#[derive(Serialize)]
struct TreeDigestView<'a> {
    contract_version: u32,
    app: &'a AppIdentity,
    schema_digest: &'a Digest,
    nodes: Vec<ChildRoot<'a>>,
}

#[derive(Serialize)]
struct ChildRoot<'a> {
    address: &'a NodeAddress,
    digest: Digest,
}

impl StateTree {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let tree: Self = strict_decode(bytes)?;
        tree.verify()?;
        Ok(tree)
    }

    /// Digest of the whole document state. Detail presence does not change it.
    pub fn digest(&self) -> Result<Digest> {
        let nodes = self
            .nodes
            .iter()
            .map(|n| {
                Ok(ChildRoot {
                    address: &n.address,
                    digest: n.node_digest()?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        canonical_digest(&TreeDigestView {
            contract_version: self.contract_version,
            app: &self.app,
            schema_digest: &self.schema_digest,
            nodes,
        })
    }

    /// True only when every subtree was read completely.
    pub fn complete(&self) -> bool {
        self.nodes.iter().all(StateNode::subtree_complete)
    }

    /// Structural integrity: limits, addressing and Merkle consistency.
    pub fn verify(&self) -> Result<()> {
        check(
            self.contract_version == EFFECT_CONTRACT_VERSION,
            "unsupported effect contract version",
        )?;
        let mut count = 0;
        let mut seen = BTreeSet::new();
        for node in &self.nodes {
            check(
                node.address.path.is_empty(),
                "top-level nodes must be document nodes",
            )?;
            check(
                seen.insert((&node.address.root, &node.address.key)),
                "duplicate document node",
            )?;
            node.verify(0, &mut count)?;
        }
        Ok(())
    }

    /// Integrity plus conformance to the schema the tree claims to be read through.
    pub fn validate(&self, schema: &ApiSchema) -> Result<()> {
        self.verify()?;
        check(
            self.app == schema.app,
            "state and schema describe different apps",
        )?;
        check(
            self.schema_digest == schema.digest()?,
            "state was read through a different schema",
        )?;
        for node in &self.nodes {
            let root = schema
                .root(&node.address.root)
                .ok_or_else(|| invalid(format!("unknown root {}", node.address.root)))?;
            check(
                schema.is_subtype(&node.kind, &root.element_type),
                format!("{} is not a member of root {}", node.kind, root.id),
            )?;
            node.validate_against(schema)?;
        }
        Ok(())
    }

    pub fn find(&self, address: &NodeAddress) -> Option<&StateNode> {
        let mut node = self
            .nodes
            .iter()
            .find(|n| n.address.root == address.root && n.address.key == address.key)?;
        while node.address.path.len() < address.path.len() {
            node = node
                .children
                .iter()
                .find(|c| address.path.starts_with(&c.address.path))?;
        }
        (node.address == *address).then_some(node)
    }
}
