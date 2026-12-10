use crate::{
    Digest, EFFECT_CONTRACT_VERSION, MAX_CONSTRUCTOR_PARAMS, MAX_ENUM_ITEMS, MAX_MEMBERS_PER_TYPE,
    MAX_TYPES, Result, canonical_digest, check, identifier, invalid, member_identifier,
    strict_decode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Exact application build the schema was read from. A schema never applies to another
/// version: properties appear, disappear and change meaning between releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppIdentity {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

/// Value shape accepted by a typed property or constructor parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Bool,
    Int,
    Float,
    Enum,
    String,
    Array,
}

/// How the effect engine treats a property. The set is closed: anything an adapter
/// cannot classify is `Unclassified` and therefore never typed.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PropertyClass {
    /// Persistent value the engine may set through `SetValue`.
    Managed,
    /// Persistent reference to another node, set through `SetRelation`.
    Relation,
    /// Persistent mass data written through `WriteBulk` and compared by digest.
    Bulk,
    /// Computed from other state; ignored by comparison.
    Derived,
    /// Not persisted with the document; ignored by comparison.
    Runtime,
    /// Paths, executable text, expressions or external libraries. Only adoptable.
    Sensitive,
    /// Not classified by the adapter. Differences here are opaque.
    Unclassified,
}

/// Typed constraints on a value. `element` and `shape` apply to arrays only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValueSpec {
    pub kind: ValueKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element: Option<ValueKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shape: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, rename = "enum", skip_serializing_if = "Vec::is_empty")]
    pub enum_items: Vec<String>,
}

impl ValueSpec {
    fn validate(&self, at: &str) -> Result<()> {
        match self.kind {
            ValueKind::Array => {
                check(
                    matches!(
                        self.element,
                        Some(ValueKind::Bool | ValueKind::Int | ValueKind::Float)
                    ),
                    format!("{at}: array element must be bool, int or float"),
                )?;
                check(
                    !self.shape.is_empty()
                        && self.shape.len() <= 4
                        && self.shape.iter().all(|d| *d > 0)
                        && self
                            .shape
                            .iter()
                            .try_fold(1usize, |n, d| n.checked_mul(*d as usize))
                            .is_some_and(|n| n <= crate::MAX_ARRAY_ELEMENTS),
                    format!("{at}: array shape must have 1..=4 positive, bounded dimensions"),
                )?;
            }
            _ => check(
                self.element.is_none() && self.shape.is_empty(),
                format!("{at}: element and shape apply to arrays only"),
            )?,
        }
        if self.kind == ValueKind::Enum {
            check(
                !self.enum_items.is_empty() && self.enum_items.len() <= MAX_ENUM_ITEMS,
                format!("{at}: enum must list 1..={MAX_ENUM_ITEMS} items"),
            )?;
            let mut seen = BTreeSet::new();
            for item in &self.enum_items {
                identifier(item, &format!("{at}: enum item"))?;
                check(
                    seen.insert(item),
                    format!("{at}: duplicate enum item {item}"),
                )?;
            }
        } else {
            check(
                self.enum_items.is_empty(),
                format!("{at}: enum items apply to enum values only"),
            )?;
        }
        let numeric = matches!(self.kind, ValueKind::Int | ValueKind::Float)
            || (self.kind == ValueKind::Array
                && matches!(self.element, Some(ValueKind::Int | ValueKind::Float)));
        check(
            numeric || (self.min.is_none() && self.max.is_none()),
            format!("{at}: range applies to numeric values only"),
        )?;
        for bound in [self.min, self.max].into_iter().flatten() {
            check(
                bound.is_finite(),
                format!("{at}: range bounds must be finite"),
            )?;
        }
        if let (Some(min), Some(max)) = (self.min, self.max) {
            check(min <= max, format!("{at}: min exceeds max"))?;
        }
        let integral = self.kind == ValueKind::Int
            || (self.kind == ValueKind::Array && self.element == Some(ValueKind::Int));
        if integral {
            for bound in [self.min, self.max].into_iter().flatten() {
                check(
                    bound.fract() == 0.0 && bound.abs() <= crate::op::INTEGER_BOUND_LIMIT,
                    format!("{at}: integer bounds must be integral and within 64 bits"),
                )?;
            }
        }
        Ok(())
    }
}

/// Element type and component count of a bulk channel, such as UV coordinates
/// (`float32`, 2) or vertex positions (`float32`, 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BulkDtype {
    Bool,
    Int8,
    Int32,
    Uint32,
    Float32,
    Float64,
}

impl BulkDtype {
    pub fn byte_width(self) -> u64 {
        match self {
            Self::Bool | Self::Int8 => 1,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkChannelSchema {
    pub dtype: BulkDtype,
    pub components: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PropertySchema {
    pub id: String,
    pub class: PropertyClass,
    /// Required for `managed`; optional elsewhere, where it only documents the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<ValueSpec>,
    /// Target type for `relation` properties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Channel layout for `bulk` properties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<BulkChannelSchema>,
    /// Why the adapter chose this class, for coverage reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemberIdentity {
    /// Members are addressed by a stable key, usually their name.
    Keyed,
    /// Members are addressed by position only.
    Positional,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParamSchema {
    pub id: String,
    #[serde(default)]
    pub required: bool,
    /// Exactly one of `value` and `reference` is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<ValueSpec>,
    /// Type of the node this parameter references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// A structural constructor (`new`-shaped collection function). Derived constructors
/// take typed values or references only; anything accepting paths or text is excluded
/// by the adapter before it reaches the schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConstructorSchema {
    pub id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamSchema>,
    /// Enum parameter whose value qualifies the operation key, such as the modifier
    /// type in `blender:Object.modifiers:add[SUBSURF]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_param: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectionSchema {
    pub id: String,
    pub element_type: String,
    pub identity: MemberIdentity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constructors: Vec<ConstructorSchema>,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub movable: bool,
}

/// A single owned sub-structure (for example a node tree embedded in a material).
/// It is addressed with one `field` path segment and has no identity of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NestedSchema {
    pub id: String,
    pub element_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TypeSchema {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<PropertySchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collections: Vec<CollectionSchema>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<NestedSchema>,
}

/// Object model an adapter can read for one exact application build.
///
/// `roots` are the document-level collections (for example Blender's `bpy.data.meshes`);
/// `CreateNode` and `RemoveNode` operate on them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiSchema {
    pub contract_version: u32,
    pub app: AppIdentity,
    pub roots: Vec<CollectionSchema>,
    pub types: Vec<TypeSchema>,
}

impl ApiSchema {
    /// Decodes with duplicate-key rejection and validates the result.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let schema: Self = strict_decode(bytes)?;
        schema.validate()?;
        Ok(schema)
    }

    /// Canonical digest that plans and states bind to.
    pub fn digest(&self) -> Result<Digest> {
        canonical_digest(self)
    }

    pub fn validate(&self) -> Result<()> {
        check(
            self.contract_version == EFFECT_CONTRACT_VERSION,
            "unsupported effect contract version",
        )?;
        identifier(&self.app.id, "app id")?;
        identifier(&self.app.version, "app version")?;
        if let Some(build) = &self.app.build {
            identifier(build, "app build")?;
        }
        check(
            !self.types.is_empty() && self.types.len() <= MAX_TYPES,
            format!("schema must declare 1..={MAX_TYPES} types"),
        )?;
        check(
            self.roots.len() <= MAX_MEMBERS_PER_TYPE,
            "too many root collections",
        )?;
        let mut ids = BTreeSet::new();
        for ty in &self.types {
            member_identifier(&ty.id, "type id")?;
            check(
                ids.insert(ty.id.as_str()),
                format!("duplicate type {}", ty.id),
            )?;
        }
        for ty in &self.types {
            self.validate_type(ty, &ids)?;
        }
        self.validate_inheritance()?;
        let mut roots = BTreeSet::new();
        for root in &self.roots {
            check(
                roots.insert(root.id.as_str()),
                format!("duplicate root {}", root.id),
            )?;
            check(
                root.identity == MemberIdentity::Keyed && !root.movable,
                format!("root {} must be keyed and unordered", root.id),
            )?;
            self.validate_collection(root, &ids, &format!("root {}", root.id))?;
        }
        Ok(())
    }

    fn validate_type(&self, ty: &TypeSchema, ids: &BTreeSet<&str>) -> Result<()> {
        if let Some(base) = &ty.base {
            check(
                ids.contains(base.as_str()),
                format!("type {} extends unknown {base}", ty.id),
            )?;
        }
        check(
            ty.properties.len() <= MAX_MEMBERS_PER_TYPE
                && ty.collections.len() <= MAX_MEMBERS_PER_TYPE,
            format!("type {} declares too many members", ty.id),
        )?;
        let mut names = BTreeSet::new();
        for property in &ty.properties {
            let at = format!("{}.{}", ty.id, property.id);
            member_identifier(&property.id, &at)?;
            check(
                names.insert(property.id.as_str()),
                format!("duplicate member {at}"),
            )?;
            if let Some(value) = &property.value {
                value.validate(&at)?;
            }
            match property.class {
                PropertyClass::Managed => check(
                    property.value.is_some(),
                    format!("{at}: managed property needs a value specification"),
                )?,
                PropertyClass::Relation => match &property.target {
                    Some(target) => check(
                        ids.contains(target.as_str()),
                        format!("{at}: relation targets unknown type {target}"),
                    )?,
                    None => return Err(invalid(format!("{at}: relation needs a target type"))),
                },
                PropertyClass::Bulk => match property.channel {
                    Some(channel) => check(
                        (1..=16).contains(&channel.components),
                        format!("{at}: bulk channel needs 1..=16 components"),
                    )?,
                    None => return Err(invalid(format!("{at}: bulk property needs a channel"))),
                },
                _ => {}
            }
            check(
                property.class == PropertyClass::Relation || property.target.is_none(),
                format!("{at}: target applies to relations only"),
            )?;
            check(
                property.class == PropertyClass::Bulk || property.channel.is_none(),
                format!("{at}: channel applies to bulk properties only"),
            )?;
        }
        for collection in &ty.collections {
            let at = format!("{}.{}", ty.id, collection.id);
            check(
                names.insert(collection.id.as_str()),
                format!("duplicate member {at}"),
            )?;
            self.validate_collection(collection, ids, &at)?;
        }
        check(
            ty.nested.len() <= MAX_MEMBERS_PER_TYPE,
            format!("type {} declares too many nested members", ty.id),
        )?;
        for nested in &ty.nested {
            let at = format!("{}.{}", ty.id, nested.id);
            member_identifier(&nested.id, &at)?;
            check(
                names.insert(nested.id.as_str()),
                format!("duplicate member {at}"),
            )?;
            check(
                ids.contains(nested.element_type.as_str()),
                format!("{at}: unknown element type {}", nested.element_type),
            )?;
        }
        Ok(())
    }

    fn validate_collection(
        &self,
        collection: &CollectionSchema,
        ids: &BTreeSet<&str>,
        at: &str,
    ) -> Result<()> {
        member_identifier(&collection.id, at)?;
        check(
            ids.contains(collection.element_type.as_str()),
            format!("{at}: unknown element type {}", collection.element_type),
        )?;
        check(
            collection.constructors.len() <= 16,
            format!("{at}: too many constructors"),
        )?;
        let mut constructors = BTreeSet::new();
        for constructor in &collection.constructors {
            let cat = format!("{at}:{}", constructor.id);
            identifier(&constructor.id, &cat)?;
            check(
                constructors.insert(constructor.id.as_str()),
                format!("{cat}: duplicate constructor"),
            )?;
            check(
                constructor.params.len() <= MAX_CONSTRUCTOR_PARAMS,
                format!("{cat}: too many parameters"),
            )?;
            let mut params = BTreeSet::new();
            for param in &constructor.params {
                let pat = format!("{cat}({})", param.id);
                identifier(&param.id, &pat)?;
                check(
                    params.insert(param.id.as_str()),
                    format!("{pat}: duplicate"),
                )?;
                match (&param.value, &param.reference) {
                    (Some(value), None) => value.validate(&pat)?,
                    (None, Some(target)) => check(
                        ids.contains(target.as_str()),
                        format!("{pat}: reference to unknown type {target}"),
                    )?,
                    _ => {
                        return Err(invalid(format!(
                            "{pat}: parameter needs exactly one of value or reference"
                        )));
                    }
                }
            }
            if let Some(variant) = &constructor.variant_param {
                let ok = constructor.params.iter().any(|p| {
                    &p.id == variant
                        && p.required
                        && p.value.as_ref().is_some_and(|v| v.kind == ValueKind::Enum)
                });
                check(
                    ok,
                    format!("{cat}: variant parameter must be a required enum parameter"),
                )?;
            }
        }
        Ok(())
    }

    fn validate_inheritance(&self) -> Result<()> {
        let bases: BTreeMap<&str, Option<&str>> = self
            .types
            .iter()
            .map(|t| (t.id.as_str(), t.base.as_deref()))
            .collect();
        for ty in &self.types {
            let mut seen = BTreeSet::from([ty.id.as_str()]);
            let mut cursor = ty.base.as_deref();
            while let Some(base) = cursor {
                check(
                    seen.insert(base),
                    format!("type {} has cyclic inheritance", ty.id),
                )?;
                cursor = bases.get(base).copied().flatten();
            }
            // A member redeclared by a subtype would make lookup ambiguous.
            let own: BTreeSet<&str> = ty
                .properties
                .iter()
                .map(|p| p.id.as_str())
                .chain(ty.collections.iter().map(|c| c.id.as_str()))
                .chain(ty.nested.iter().map(|n| n.id.as_str()))
                .collect();
            let mut ancestor = ty.base.as_deref();
            while let Some(base) = ancestor {
                if let Some(base_ty) = self.type_schema(base) {
                    for member in base_ty
                        .properties
                        .iter()
                        .map(|p| p.id.as_str())
                        .chain(base_ty.collections.iter().map(|c| c.id.as_str()))
                        .chain(base_ty.nested.iter().map(|n| n.id.as_str()))
                    {
                        check(
                            !own.contains(member),
                            format!("type {} redeclares inherited member {member}", ty.id),
                        )?;
                    }
                }
                ancestor = bases.get(base).copied().flatten();
            }
        }
        Ok(())
    }

    pub fn type_schema(&self, id: &str) -> Option<&TypeSchema> {
        self.types.iter().find(|t| t.id == id)
    }

    /// True when `ty` is `ancestor` or inherits from it.
    pub fn is_subtype(&self, ty: &str, ancestor: &str) -> bool {
        let mut cursor = Some(ty);
        let mut steps = 0;
        while let Some(current) = cursor {
            if current == ancestor {
                return true;
            }
            steps += 1;
            if steps > self.types.len() {
                return false;
            }
            cursor = self.type_schema(current).and_then(|t| t.base.as_deref());
        }
        false
    }

    /// Resolves a property on `ty` or its ancestors.
    pub fn property(&self, ty: &str, property: &str) -> Option<&PropertySchema> {
        self.lineage(ty)
            .find_map(|t| t.properties.iter().find(|p| p.id == property))
    }

    /// Resolves a collection on `ty` or its ancestors.
    pub fn collection(&self, ty: &str, collection: &str) -> Option<&CollectionSchema> {
        self.lineage(ty)
            .find_map(|t| t.collections.iter().find(|c| c.id == collection))
    }

    /// Resolves an owned sub-structure on `ty` or its ancestors.
    pub fn nested(&self, ty: &str, nested: &str) -> Option<&NestedSchema> {
        self.lineage(ty)
            .find_map(|t| t.nested.iter().find(|n| n.id == nested))
    }

    pub fn root(&self, id: &str) -> Option<&CollectionSchema> {
        self.roots.iter().find(|r| r.id == id)
    }

    /// True when a node of exactly `ty` can hold sensitive content: a sensitive
    /// property on the type or an ancestor, or anywhere below it through nested
    /// structures and collections. An element type also stands for its subtypes,
    /// because a collection of a base type may hold any of them; `ty` itself does not,
    /// since callers bind it to the observed node kind.
    pub fn holds_sensitive(&self, ty: &str) -> bool {
        let mut derived: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for t in &self.types {
            if let Some(base) = t.base.as_deref() {
                derived.entry(base).or_default().push(t.id.as_str());
            }
        }
        let mut visited: BTreeSet<(&str, bool)> = BTreeSet::new();
        let mut pending: Vec<(&str, bool)> = vec![(ty, false)];
        while let Some((current, with_subtypes)) = pending.pop() {
            if !visited.insert((current, with_subtypes)) {
                continue;
            }
            for t in self.lineage(current) {
                if t.properties
                    .iter()
                    .any(|p| p.class == PropertyClass::Sensitive)
                {
                    return true;
                }
                pending.extend(t.nested.iter().map(|n| (n.element_type.as_str(), true)));
                pending.extend(
                    t.collections
                        .iter()
                        .map(|c| (c.element_type.as_str(), true)),
                );
            }
            if with_subtypes && let Some(children) = derived.get(current) {
                pending.extend(children.iter().map(|child| (*child, true)));
            }
        }
        false
    }

    fn lineage<'a>(&'a self, ty: &str) -> impl Iterator<Item = &'a TypeSchema> + use<'a> {
        let mut cursor = self.type_schema(ty);
        let mut steps = 0;
        std::iter::from_fn(move || {
            let current = cursor?;
            steps += 1;
            cursor = if steps > self.types.len() {
                None
            } else {
                current.base.as_deref().and_then(|b| self.type_schema(b))
            };
            Some(current)
        })
    }
}
