//! Fixture schema for a toy application. It is not derived from any real app; it
//! exercises every schema construct the model supports.
#![allow(dead_code)]

use semwright_effect_governance::*;

pub fn value(kind: ValueKind) -> ValueSpec {
    ValueSpec {
        kind,
        element: None,
        shape: vec![],
        min: None,
        max: None,
        enum_items: vec![],
    }
}

pub fn property(id: &str, class: PropertyClass, spec: Option<ValueSpec>) -> PropertySchema {
    PropertySchema {
        id: id.into(),
        class,
        value: spec,
        target: None,
        channel: None,
        reason: None,
    }
}

pub fn ty(id: &str) -> TypeSchema {
    TypeSchema {
        id: id.into(),
        base: None,
        properties: vec![],
        collections: vec![],
        nested: vec![],
    }
}

pub fn ctor(id: &str) -> ConstructorSchema {
    ConstructorSchema {
        id: id.into(),
        params: vec![],
        variant_param: None,
    }
}

pub fn root(id: &str, element: &str, creatable: bool, removable: bool) -> CollectionSchema {
    CollectionSchema {
        id: id.into(),
        element_type: element.into(),
        identity: MemberIdentity::Keyed,
        constructors: if creatable { vec![ctor("new")] } else { vec![] },
        removable,
        movable: false,
    }
}

pub fn schema() -> ApiSchema {
    let mut material = ty("Material");
    material.properties = vec![
        property(
            "roughness",
            PropertyClass::Managed,
            Some(ValueSpec {
                min: Some(0.0),
                max: Some(1.0),
                ..value(ValueKind::Float)
            }),
        ),
        property(
            "blend",
            PropertyClass::Managed,
            Some(ValueSpec {
                enum_items: vec!["OPAQUE".into(), "BLEND".into()],
                ..value(ValueKind::Enum)
            }),
        ),
        property(
            "label",
            PropertyClass::Managed,
            Some(value(ValueKind::String)),
        ),
        property(
            "script",
            PropertyClass::Sensitive,
            Some(value(ValueKind::String)),
        ),
        property("users", PropertyClass::Derived, Some(value(ValueKind::Int))),
    ];
    material.nested = vec![NestedSchema {
        id: "node_tree".into(),
        element_type: "NodeTree".into(),
    }];

    let mut tree = ty("NodeTree");
    tree.collections = vec![CollectionSchema {
        id: "nodes".into(),
        element_type: "Node".into(),
        identity: MemberIdentity::Keyed,
        constructors: vec![ConstructorSchema {
            id: "new".into(),
            params: vec![
                ParamSchema {
                    id: "type".into(),
                    required: true,
                    value: Some(ValueSpec {
                        enum_items: vec!["MIX".into(), "OUTPUT".into()],
                        ..value(ValueKind::Enum)
                    }),
                    reference: None,
                },
                ParamSchema {
                    id: "image".into(),
                    required: false,
                    value: None,
                    reference: Some("Image".into()),
                },
            ],
            variant_param: Some("type".into()),
        }],
        removable: true,
        movable: false,
    }];

    let mut node = ty("Node");
    node.properties = vec![property(
        "location",
        PropertyClass::Managed,
        Some(ValueSpec {
            element: Some(ValueKind::Float),
            shape: vec![2],
            ..value(ValueKind::Array)
        }),
    )];

    let mut mesh = ty("Mesh");
    mesh.properties = vec![
        PropertySchema {
            channel: Some(BulkChannelSchema {
                dtype: BulkDtype::Float32,
                components: 2,
            }),
            ..property("uv", PropertyClass::Bulk, None)
        },
        PropertySchema {
            target: Some("Material".into()),
            ..property("material", PropertyClass::Relation, None)
        },
    ];
    mesh.collections = vec![CollectionSchema {
        id: "layers".into(),
        element_type: "Layer".into(),
        identity: MemberIdentity::Positional,
        constructors: vec![ctor("new")],
        removable: true,
        movable: true,
    }];

    let mut layer = ty("Layer");
    layer.properties = vec![property(
        "weight",
        PropertyClass::Managed,
        Some(ValueSpec {
            min: Some(0.0),
            max: Some(10.0),
            ..value(ValueKind::Int)
        }),
    )];

    let mut text = ty("Text");
    text.properties = vec![property(
        "body",
        PropertyClass::Sensitive,
        Some(value(ValueKind::String)),
    )];

    let mut special = ty("SpecialMaterial");
    special.base = Some("Material".into());
    special.properties = vec![property(
        "glow",
        PropertyClass::Managed,
        Some(value(ValueKind::Bool)),
    )];

    ApiSchema {
        contract_version: EFFECT_CONTRACT_VERSION,
        app: AppIdentity {
            id: "fixture".into(),
            version: "1.0".into(),
            build: None,
        },
        roots: vec![
            root("materials", "Material", true, true),
            root("meshes", "Mesh", true, false),
            root("texts", "Text", false, false),
            root("images", "Image", false, false),
        ],
        types: vec![
            material,
            special,
            tree,
            node,
            mesh,
            layer,
            text,
            ty("Image"),
        ],
    }
}

pub fn material(key: &str) -> NodeAddress {
    NodeAddress::document_node("materials", key)
}

pub fn mesh(key: &str) -> NodeAddress {
    NodeAddress::document_node("meshes", key)
}

pub fn set(node: NodeAddress, node_type: &str, property: &str, v: serde_json::Value) -> EffectOp {
    EffectOp::SetValue {
        node,
        node_type: node_type.into(),
        property: property.into(),
        value: v,
    }
}

pub fn nodes_of(key: &str) -> CollectionRef {
    CollectionRef {
        owner: material(key).child([PathSegment::Field("node_tree".into())]),
        owner_type: "NodeTree".into(),
        collection: "nodes".into(),
    }
}

pub fn layers_of(key: &str) -> CollectionRef {
    CollectionRef {
        owner: mesh(key),
        owner_type: "Mesh".into(),
        collection: "layers".into(),
    }
}

pub fn digest(tag: &str) -> Digest {
    Digest::of_bytes(tag.as_bytes())
}

pub fn round_trip(op: &EffectOp) -> EffectOp {
    let bytes = serde_json::to_vec(op).unwrap();
    strict_decode(&bytes).unwrap()
}
