use crate::{
    ApiSchema, CollectionSchema, ConstructorSchema, ContractError, Digest, MAX_ARRAY_ELEMENTS,
    MAX_BULK_BYTES, MAX_STRING_VALUE_BYTES, MemberId, MemberIdentity, NodeAddress, PropertyClass,
    PropertySchema, Result, ValueKind, ValueSpec, check, content_key, identifier, invalid,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// A collection owned by a node, such as `Object.modifiers` on one object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectionRef {
    pub owner: NodeAddress,
    pub owner_type: String,
    pub collection: String,
}

/// Argument of a derived constructor: a typed value or a reference to a node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParamValue {
    Value(Value),
    Reference(NodeAddress),
}

/// The closed operation algebra. There is deliberately no variant that names an
/// arbitrary application function, operator or script: typed operations are
/// parametric over the schema, and anything else is adopted as opaque content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectOp {
    SetValue {
        node: NodeAddress,
        node_type: String,
        property: String,
        value: Value,
    },
    SetRelation {
        node: NodeAddress,
        node_type: String,
        property: String,
        /// `None` clears the relation.
        target: Option<NodeAddress>,
    },
    /// Creates a document-level node with one of the root's derived constructors.
    /// Applications that need related content at creation time (an object and its data)
    /// pass it as constructor arguments. Without `constructor`, the root's first one.
    CreateNode {
        root: String,
        key: String,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        constructor: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, ParamValue>,
    },
    RemoveNode {
        root: String,
        key: String,
        kind: String,
    },
    AddMember {
        collection: CollectionRef,
        constructor: String,
        /// Required for keyed collections, absent for positional ones.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        params: BTreeMap<String, ParamValue>,
    },
    RemoveMember {
        collection: CollectionRef,
        member: MemberId,
    },
    MoveMember {
        collection: CollectionRef,
        member: MemberId,
        to: u32,
    },
    /// Writes a bulk channel whose payload the adapter copies from the target document
    /// and verifies by digest. The payload never passes through the broker.
    WriteBulk {
        node: NodeAddress,
        node_type: String,
        channel: String,
        dtype: crate::BulkDtype,
        shape: Vec<u64>,
        sha256: Digest,
    },
    /// Transplants one subtree from the target document as unenumerated content.
    AdoptSubtree {
        node: NodeAddress,
        node_type: String,
        sha256: Digest,
        sensitive: bool,
    },
    /// Replaces the whole document. The last resort when nothing finer applies.
    AdoptDocument { sha256: Digest },
}

/// Approval tier. Ordered from least to most trust required.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EffectTier {
    Typed,
    Bulk,
    Opaque,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EffectRisk {
    Mutating,
    Destructive,
}

/// Stable name of an operation instance, `app:Type.member:verb`, used by plans,
/// approvals, audit and (later) policy. Example: `blender:Material.roughness:set`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct OperationKey(String);

impl OperationKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OperationKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn denied(message: impl Into<String>) -> ContractError {
    ContractError::Denied(message.into())
}

impl EffectOp {
    pub fn tier(&self) -> EffectTier {
        match self {
            Self::WriteBulk { .. } => EffectTier::Bulk,
            Self::AdoptSubtree { .. } | Self::AdoptDocument { .. } => EffectTier::Opaque,
            _ => EffectTier::Typed,
        }
    }

    pub fn risk(&self) -> EffectRisk {
        match self {
            Self::RemoveNode { .. }
            | Self::RemoveMember { .. }
            | Self::AdoptSubtree { .. }
            | Self::AdoptDocument { .. } => EffectRisk::Destructive,
            _ => EffectRisk::Mutating,
        }
    }

    /// Opaque content always needs an explicit challenge; it is never covered by a
    /// session permission.
    pub fn requires_challenge(&self) -> bool {
        self.tier() == EffectTier::Opaque
    }

    /// Validates the operation and returns its key. Typed operations on sensitive
    /// content are `Denied`, not `Invalid`: they are well formed but never allowed.
    pub fn validate(&self, schema: &ApiSchema) -> Result<OperationKey> {
        let app = &schema.app.id;
        match self {
            Self::SetValue {
                node,
                node_type,
                property,
                value,
            } => {
                node.validate()?;
                let declared = typed_property(schema, node_type, property)?;
                check(
                    declared.class == PropertyClass::Managed,
                    format!("{node_type}.{property} is not a managed property"),
                )?;
                let spec = declared
                    .value
                    .as_ref()
                    .ok_or_else(|| invalid("managed property without value specification"))?;
                check_value(spec, value, &format!("{node_type}.{property}"))?;
                Ok(key(app, &format!("{node_type}.{property}"), "set"))
            }
            Self::SetRelation {
                node,
                node_type,
                property,
                target,
            } => {
                node.validate()?;
                if let Some(target) = target {
                    target.validate()?;
                }
                let declared = typed_property(schema, node_type, property)?;
                check(
                    declared.class == PropertyClass::Relation,
                    format!("{node_type}.{property} is not a relation"),
                )?;
                Ok(key(app, &format!("{node_type}.{property}"), "relate"))
            }
            Self::CreateNode {
                root,
                key: k,
                kind,
                constructor,
                params,
            } => {
                let collection = root_for(schema, root, k, kind)?;
                let ctor = match constructor {
                    Some(id) => collection.constructors.iter().find(|c| &c.id == id),
                    None => collection.constructors.first(),
                }
                .ok_or_else(|| invalid(format!("root {root} has no such derived constructor")))?;
                let verb = constructor_arguments(ctor, params, "create")?;
                Ok(key(app, kind, &verb))
            }
            Self::RemoveNode { root, key: k, kind } => {
                let collection = root_for(schema, root, k, kind)?;
                check(
                    collection.removable,
                    format!("root {root} is not removable"),
                )?;
                Ok(key(app, kind, "remove"))
            }
            Self::AddMember {
                collection,
                constructor,
                key: member_key,
                params,
            } => {
                let declared = typed_collection(schema, collection)?;
                let ctor = declared
                    .constructors
                    .iter()
                    .find(|c| &c.id == constructor)
                    .ok_or_else(|| {
                        invalid(format!(
                            "{}.{} has no derived constructor {constructor}",
                            collection.owner_type, collection.collection
                        ))
                    })?;
                match (declared.identity, member_key) {
                    (MemberIdentity::Keyed, Some(k)) => content_key(k, "member key")?,
                    (MemberIdentity::Positional, None) => {}
                    _ => return Err(invalid("member key must match collection identity")),
                }
                let verb = constructor_arguments(ctor, params, "add")?;
                Ok(key(
                    app,
                    &format!("{}.{}", collection.owner_type, collection.collection),
                    &verb,
                ))
            }
            Self::RemoveMember { collection, member }
            | Self::MoveMember {
                collection, member, ..
            } => {
                let declared = typed_collection(schema, collection)?;
                member.validate(declared.identity)?;
                let removing = matches!(self, Self::RemoveMember { .. });
                if removing {
                    check(declared.removable, "collection is not removable")?;
                } else {
                    check(declared.movable, "collection is not movable")?;
                }
                Ok(key(
                    app,
                    &format!("{}.{}", collection.owner_type, collection.collection),
                    if removing { "remove" } else { "move" },
                ))
            }
            Self::WriteBulk {
                node,
                node_type,
                channel,
                dtype,
                shape,
                ..
            } => {
                node.validate()?;
                let declared = schema
                    .property(node_type, channel)
                    .ok_or_else(|| invalid(format!("unknown channel {node_type}.{channel}")))?;
                if declared.class == PropertyClass::Sensitive {
                    return Err(denied(format!(
                        "{node_type}.{channel} is sensitive and only adoptable"
                    )));
                }
                let layout = declared
                    .channel
                    .filter(|_| declared.class == PropertyClass::Bulk)
                    .ok_or_else(|| {
                        invalid(format!("{node_type}.{channel} is not a bulk channel"))
                    })?;
                check(
                    *dtype == layout.dtype,
                    "bulk dtype does not match the channel",
                )?;
                let components = u64::from(layout.components);
                let shaped = match shape.as_slice() {
                    [_] => components == 1,
                    [_, c] => *c == components,
                    _ => false,
                };
                check(shaped, "bulk shape must be [count] or [count, components]")?;
                let bytes = shape
                    .iter()
                    .try_fold(dtype.byte_width(), |n, d| n.checked_mul(*d));
                check(
                    bytes.is_some_and(|b| b <= MAX_BULK_BYTES),
                    "bulk write exceeds size limit",
                )?;
                Ok(key(app, &format!("{node_type}.{channel}"), "write"))
            }
            Self::AdoptSubtree {
                node,
                node_type,
                sensitive,
                ..
            } => {
                node.validate()?;
                check(
                    schema.type_schema(node_type).is_some(),
                    format!("unknown type {node_type}"),
                )?;
                // Understating sensitivity would let executable content ride an
                // ordinary challenge.
                check(
                    *sensitive || !schema.holds_sensitive(node_type),
                    format!("{node_type} holds sensitive content and must be adopted as such"),
                )?;
                Ok(key(app, node_type, "adopt"))
            }
            Self::AdoptDocument { .. } => Ok(key(app, "document", "adopt")),
        }
    }
}

fn root_for<'a>(
    schema: &'a ApiSchema,
    root: &str,
    node_key: &str,
    kind: &str,
) -> Result<&'a CollectionSchema> {
    content_key(node_key, "node key")?;
    let collection = schema
        .root(root)
        .ok_or_else(|| invalid(format!("unknown root {root}")))?;
    check(
        schema.type_schema(kind).is_some() && schema.is_subtype(kind, &collection.element_type),
        format!("{kind} cannot live in root {root}"),
    )?;
    Ok(collection)
}

/// Checks arguments against a derived constructor and returns the operation verb,
/// qualified by the variant parameter when the constructor declares one.
fn constructor_arguments(
    ctor: &ConstructorSchema,
    params: &BTreeMap<String, ParamValue>,
    verb: &str,
) -> Result<String> {
    let constructor = &ctor.id;
    for name in params.keys() {
        check(
            ctor.params.iter().any(|p| &p.id == name),
            format!("{constructor}: unknown parameter {name}"),
        )?;
    }
    for param in &ctor.params {
        let at = format!("{constructor}({})", param.id);
        match (params.get(&param.id), &param.value, &param.reference) {
            (None, _, _) => check(!param.required, format!("{at}: required"))?,
            (Some(ParamValue::Value(v)), Some(spec), None) => check_value(spec, v, &at)?,
            (Some(ParamValue::Reference(address)), None, Some(_)) => address.validate()?,
            _ => return Err(invalid(format!("{at}: wrong argument form"))),
        }
    }
    match &ctor.variant_param {
        Some(variant) => match params.get(variant) {
            Some(ParamValue::Value(Value::String(v))) => Ok(format!("{verb}[{v}]")),
            _ => Err(invalid(format!("{constructor}: variant missing"))),
        },
        None => Ok(verb.to_owned()),
    }
}

fn key(app: &str, subject: &str, verb: &str) -> OperationKey {
    OperationKey(format!("{app}:{subject}:{verb}"))
}

fn typed_property<'a>(
    schema: &'a ApiSchema,
    node_type: &str,
    property: &str,
) -> Result<&'a PropertySchema> {
    identifier(node_type, "node type")?;
    let declared = schema
        .property(node_type, property)
        .ok_or_else(|| invalid(format!("unknown property {node_type}.{property}")))?;
    if declared.class == PropertyClass::Sensitive {
        return Err(denied(format!(
            "{node_type}.{property} is sensitive and only adoptable"
        )));
    }
    Ok(declared)
}

fn typed_collection<'a>(
    schema: &'a ApiSchema,
    collection: &CollectionRef,
) -> Result<&'a CollectionSchema> {
    collection.owner.validate()?;
    identifier(&collection.owner_type, "owner type")?;
    schema
        .collection(&collection.owner_type, &collection.collection)
        .ok_or_else(|| {
            invalid(format!(
                "unknown collection {}.{}",
                collection.owner_type, collection.collection
            ))
        })
}

/// Checks a value against its specification: kind, range, enum membership, array
/// shape and size limits.
pub fn check_value(spec: &ValueSpec, value: &Value, at: &str) -> Result<()> {
    match spec.kind {
        ValueKind::Array => {
            let element = spec
                .element
                .ok_or_else(|| invalid(format!("{at}: array without element kind")))?;
            check_array(spec, element, &spec.shape, value, at, &mut 0)
        }
        kind => check_scalar(spec, kind, value, at),
    }
}

fn check_array(
    spec: &ValueSpec,
    element: ValueKind,
    shape: &[u32],
    value: &Value,
    at: &str,
    seen: &mut usize,
) -> Result<()> {
    match shape.split_first() {
        None => {
            *seen += 1;
            check(
                *seen <= MAX_ARRAY_ELEMENTS,
                format!("{at}: array too large"),
            )?;
            check_scalar(spec, element, value, at)
        }
        Some((len, rest)) => {
            let items = value
                .as_array()
                .ok_or_else(|| invalid(format!("{at}: expected array")))?;
            check(
                items.len() == *len as usize,
                format!("{at}: array length must be {len}"),
            )?;
            items
                .iter()
                .try_for_each(|item| check_array(spec, element, rest, item, at, seen))
        }
    }
}

/// Integer bounds are validated as integral and within 64 bits, so the cast is exact.
fn integral_bound(bound: f64, at: &str) -> Result<i128> {
    check(
        bound.fract() == 0.0 && bound.abs() <= INTEGER_BOUND_LIMIT,
        format!("{at}: integer bound must be integral and within 64 bits"),
    )?;
    Ok(bound as i128)
}

/// 2^64: every integral f64 up to it converts to i128 exactly, and every i64 or u64
/// value lies within it.
pub(crate) const INTEGER_BOUND_LIMIT: f64 = 18_446_744_073_709_551_616.0;

fn check_scalar(spec: &ValueSpec, kind: ValueKind, value: &Value, at: &str) -> Result<()> {
    let number = match kind {
        ValueKind::Bool => {
            check(value.is_boolean(), format!("{at}: expected bool"))?;
            None
        }
        ValueKind::Int => {
            let n = value
                .as_i64()
                .map(i128::from)
                .or_else(|| value.as_u64().map(i128::from))
                .ok_or_else(|| invalid(format!("{at}: expected integer")))?;
            // Compared as integers: an f64 cannot tell neighbours apart above 2^53.
            if let Some(min) = spec.min {
                check(
                    n >= integral_bound(min, at)?,
                    format!("{at}: below minimum {min}"),
                )?;
            }
            if let Some(max) = spec.max {
                check(
                    n <= integral_bound(max, at)?,
                    format!("{at}: above maximum {max}"),
                )?;
            }
            None
        }
        ValueKind::Float => Some(
            value
                .as_f64()
                .ok_or_else(|| invalid(format!("{at}: expected number")))?,
        ),
        ValueKind::Enum => {
            let item = value
                .as_str()
                .ok_or_else(|| invalid(format!("{at}: expected enum item")))?;
            check(
                spec.enum_items.iter().any(|e| e == item),
                format!("{at}: {item} is not an allowed enum item"),
            )?;
            None
        }
        ValueKind::String => {
            let text = value
                .as_str()
                .ok_or_else(|| invalid(format!("{at}: expected string")))?;
            check(
                text.len() <= MAX_STRING_VALUE_BYTES,
                format!("{at}: string exceeds size limit"),
            )?;
            None
        }
        ValueKind::Array => return Err(invalid(format!("{at}: nested array kind"))),
    };
    if let Some(n) = number {
        check(n.is_finite(), format!("{at}: number must be finite"))?;
        if let Some(min) = spec.min {
            check(n >= min, format!("{at}: below minimum {min}"))?;
        }
        if let Some(max) = spec.max {
            check(n <= max, format!("{at}: above maximum {max}"))?;
        }
    }
    Ok(())
}
