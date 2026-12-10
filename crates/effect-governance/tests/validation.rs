mod common;

use common::*;
use semwright_effect_governance::*;
use serde_json::json;

fn invalid(result: Result<OperationKey>) -> String {
    match result {
        Err(ContractError::Invalid(message)) => message,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

fn denied(result: Result<OperationKey>) {
    assert!(
        matches!(result, Err(ContractError::Denied(_))),
        "expected Denied, got {result:?}"
    );
}

#[test]
fn fixture_schema_is_valid_and_round_trips_strictly() {
    let schema = schema();
    schema.validate().unwrap();
    let bytes = serde_json::to_vec(&schema).unwrap();
    assert_eq!(ApiSchema::parse(&bytes).unwrap(), schema);
}

#[test]
fn schema_rejects_duplicate_keys_and_unknown_fields() {
    let dup = br#"{"contract_version":1,"contract_version":1,"app":{"id":"a","version":"1"},"roots":[],"types":[{"id":"T"}]}"#;
    assert!(ApiSchema::parse(dup).is_err());
    let unknown = br#"{"contract_version":1,"app":{"id":"a","version":"1"},"roots":[],"types":[{"id":"T","exec":true}]}"#;
    assert!(ApiSchema::parse(unknown).is_err());
}

type Mutation = Box<dyn Fn(&mut ApiSchema)>;

#[test]
fn schema_rejects_malformed_declarations() {
    let cases: Vec<(&str, Mutation)> = vec![
        (
            "managed without value",
            Box::new(|s| s.types[0].properties[0].value = None),
        ),
        (
            "relation to unknown type",
            Box::new(|s| s.types[4].properties[1].target = Some("Ghost".into())),
        ),
        (
            "bulk without channel",
            Box::new(|s| s.types[4].properties[0].channel = None),
        ),
        (
            "empty enum",
            Box::new(|s| {
                if let Some(v) = s.types[0].properties[1].value.as_mut() {
                    v.enum_items.clear();
                }
            }),
        ),
        (
            "inverted range",
            Box::new(|s| {
                if let Some(v) = s.types[0].properties[0].value.as_mut() {
                    v.min = Some(2.0);
                }
            }),
        ),
        (
            "cyclic inheritance",
            Box::new(|s| s.types[0].base = Some("SpecialMaterial".into())),
        ),
        (
            "redeclared inherited member",
            Box::new(|s| s.types[1].properties[0].id = "roughness".into()),
        ),
        (
            "duplicate member",
            Box::new(|s| s.types[0].properties[1].id = "roughness".into()),
        ),
        (
            "variant that is not a required enum",
            Box::new(|s| {
                s.types[2].collections[0].constructors[0].variant_param = Some("image".into())
            }),
        ),
        (
            "parameter with value and reference",
            Box::new(|s| {
                s.types[2].collections[0].constructors[0].params[1].value =
                    Some(value(ValueKind::Int))
            }),
        ),
        (
            "key delimiter in identifier",
            Box::new(|s| s.types[0].properties[0].id = "rough:ness".into()),
        ),
        (
            "key separator in a property id",
            Box::new(|s| s.types[0].properties[0].id = "rough.ness".into()),
        ),
        (
            "key separator in a collection id",
            Box::new(|s| s.types[4].collections[0].id = "lay.ers".into()),
        ),
        (
            "key separator in a nested id",
            Box::new(|s| s.types[0].nested[0].id = "node.tree".into()),
        ),
        (
            "fractional integer bound",
            Box::new(|s| {
                for p in &mut s.types[0].properties {
                    if let (true, Some(v)) = (p.id == "users", p.value.as_mut()) {
                        v.min = Some(0.5);
                    }
                }
            }),
        ),
        (
            "positional root",
            Box::new(|s| s.roots[0].identity = MemberIdentity::Positional),
        ),
        (
            "wrong contract version",
            Box::new(|s| s.contract_version = 2),
        ),
    ];
    for (name, mutate) in cases {
        let mut s = schema();
        mutate(&mut s);
        assert!(s.validate().is_err(), "{name} was accepted");
    }
}

#[test]
fn inherited_members_resolve_through_the_base_type() {
    let schema = schema();
    assert!(schema.property("SpecialMaterial", "roughness").is_some());
    assert!(schema.is_subtype("SpecialMaterial", "Material"));
    assert!(!schema.is_subtype("Material", "SpecialMaterial"));
    let key = set(material("M"), "SpecialMaterial", "roughness", json!(0.5))
        .validate(&schema)
        .unwrap();
    assert_eq!(key.as_str(), "fixture:SpecialMaterial.roughness:set");
}

#[test]
fn set_value_checks_kind_range_enum_and_size() {
    let schema = schema();
    let ok = set(material("M"), "Material", "roughness", json!(0.25));
    assert_eq!(
        ok.validate(&schema).unwrap().as_str(),
        "fixture:Material.roughness:set"
    );
    assert_eq!(ok.tier(), EffectTier::Typed);
    assert_eq!(ok.risk(), EffectRisk::Mutating);
    assert!(!ok.requires_challenge());

    invalid(set(material("M"), "Material", "roughness", json!("high")).validate(&schema));
    invalid(set(material("M"), "Material", "roughness", json!(1.5)).validate(&schema));
    invalid(set(material("M"), "Material", "roughness", json!(-0.1)).validate(&schema));
    invalid(set(material("M"), "Material", "blend", json!("ADDITIVE")).validate(&schema));
    invalid(set(material("M"), "Material", "users", json!(3)).validate(&schema));
    invalid(set(material("M"), "Material", "missing", json!(3)).validate(&schema));
    let huge = "x".repeat(MAX_STRING_VALUE_BYTES + 1);
    invalid(set(material("M"), "Material", "label", json!(huge)).validate(&schema));
    assert!(
        set(material("M"), "Material", "label", json!("ok"))
            .validate(&schema)
            .is_ok()
    );
}

#[test]
fn array_values_must_match_shape_and_element_kind() {
    let schema = schema();
    let node = material("M").child([
        PathSegment::Field("node_tree".into()),
        PathSegment::Field("nodes".into()),
        PathSegment::Member("Mix".into()),
    ]);
    assert!(
        set(node.clone(), "Node", "location", json!([1.0, 2.0]))
            .validate(&schema)
            .is_ok()
    );
    invalid(set(node.clone(), "Node", "location", json!([1.0])).validate(&schema));
    invalid(set(node.clone(), "Node", "location", json!([1.0, "x"])).validate(&schema));
    invalid(set(node, "Node", "location", json!(1.0)).validate(&schema));
}

#[test]
fn integer_properties_reject_fractional_values() {
    let schema = schema();
    let layer = mesh("Cube").child([PathSegment::Field("layers".into()), PathSegment::Index(0)]);
    assert!(
        set(layer.clone(), "Layer", "weight", json!(3))
            .validate(&schema)
            .is_ok()
    );
    invalid(set(layer.clone(), "Layer", "weight", json!(3.5)).validate(&schema));
    invalid(set(layer, "Layer", "weight", json!(11)).validate(&schema));
}

#[test]
fn sensitive_content_is_denied_to_typed_and_bulk_ops() {
    let schema = schema();
    denied(set(material("M"), "Material", "script", json!("print(1)")).validate(&schema));
    denied(
        set(
            NodeAddress::document_node("texts", "T"),
            "Text",
            "body",
            json!("x"),
        )
        .validate(&schema),
    );
    denied(
        EffectOp::WriteBulk {
            node: material("M"),
            node_type: "Material".into(),
            channel: "script".into(),
            dtype: BulkDtype::Float32,
            shape: vec![4, 2],
            sha256: digest("payload"),
        }
        .validate(&schema),
    );
    denied(
        EffectOp::SetRelation {
            node: material("M"),
            node_type: "Material".into(),
            property: "script".into(),
            target: None,
        }
        .validate(&schema),
    );
}

#[test]
fn relations_require_relation_properties() {
    let schema = schema();
    let relate = EffectOp::SetRelation {
        node: mesh("Cube"),
        node_type: "Mesh".into(),
        property: "material".into(),
        target: Some(material("M")),
    };
    assert_eq!(
        relate.validate(&schema).unwrap().as_str(),
        "fixture:Mesh.material:relate"
    );
    invalid(
        EffectOp::SetRelation {
            node: material("M"),
            node_type: "Material".into(),
            property: "roughness".into(),
            target: None,
        }
        .validate(&schema),
    );
}

#[test]
fn nodes_are_created_only_in_constructible_roots() {
    let schema = schema();
    let create = |root: &str, kind: &str| EffectOp::CreateNode {
        root: root.into(),
        key: "New".into(),
        kind: kind.into(),
        constructor: None,
        params: Default::default(),
    };
    assert_eq!(
        create("materials", "SpecialMaterial")
            .validate(&schema)
            .unwrap()
            .as_str(),
        "fixture:SpecialMaterial:create"
    );
    invalid(create("texts", "Text").validate(&schema));
    invalid(create("materials", "Mesh").validate(&schema));
    invalid(create("ghosts", "Mesh").validate(&schema));
    let remove = |root: &str, kind: &str| EffectOp::RemoveNode {
        root: root.into(),
        key: "Old".into(),
        kind: kind.into(),
    };
    assert_eq!(
        remove("materials", "Material").risk(),
        EffectRisk::Destructive
    );
    assert!(remove("materials", "Material").validate(&schema).is_ok());
    invalid(remove("meshes", "Mesh").validate(&schema));
}

#[test]
fn derived_constructors_validate_parameters_and_qualify_the_key() {
    let schema = schema();
    let add = |key: Option<&str>, params: Vec<(&str, ParamValue)>| EffectOp::AddMember {
        collection: nodes_of("M"),
        constructor: "new".into(),
        key: key.map(Into::into),
        params: params.into_iter().map(|(k, v)| (k.into(), v)).collect(),
    };
    let mix = ParamValue::Value(json!("MIX"));
    assert_eq!(
        add(Some("Mix"), vec![("type", mix.clone())])
            .validate(&schema)
            .unwrap()
            .as_str(),
        "fixture:NodeTree.nodes:add[MIX]"
    );
    assert!(
        add(
            Some("Mix"),
            vec![
                ("type", mix.clone()),
                (
                    "image",
                    ParamValue::Reference(NodeAddress::document_node("images", "Img"))
                )
            ]
        )
        .validate(&schema)
        .is_ok()
    );
    invalid(add(Some("Mix"), vec![]).validate(&schema));
    invalid(add(None, vec![("type", mix.clone())]).validate(&schema));
    invalid(
        add(
            Some("Mix"),
            vec![("type", ParamValue::Value(json!("EXEC")))],
        )
        .validate(&schema),
    );
    invalid(
        add(
            Some("Mix"),
            vec![
                ("type", mix.clone()),
                ("path", ParamValue::Value(json!("/etc"))),
            ],
        )
        .validate(&schema),
    );
    invalid(
        add(
            Some("Mix"),
            vec![("type", mix), ("image", ParamValue::Value(json!("Img")))],
        )
        .validate(&schema),
    );
    invalid(
        EffectOp::AddMember {
            collection: nodes_of("M"),
            constructor: "create_from_script".into(),
            key: Some("X".into()),
            params: Default::default(),
        }
        .validate(&schema),
    );
}

#[test]
fn positional_members_use_indices_and_respect_capabilities() {
    let schema = schema();
    let add = EffectOp::AddMember {
        collection: layers_of("Cube"),
        constructor: "new".into(),
        key: None,
        params: Default::default(),
    };
    assert_eq!(
        add.validate(&schema).unwrap().as_str(),
        "fixture:Mesh.layers:add"
    );
    let keyed_add = EffectOp::AddMember {
        collection: layers_of("Cube"),
        constructor: "new".into(),
        key: Some("L".into()),
        params: Default::default(),
    };
    invalid(keyed_add.validate(&schema));
    let remove = EffectOp::RemoveMember {
        collection: layers_of("Cube"),
        member: MemberId::Index(1),
    };
    assert_eq!(
        remove.validate(&schema).unwrap().as_str(),
        "fixture:Mesh.layers:remove"
    );
    invalid(
        EffectOp::RemoveMember {
            collection: layers_of("Cube"),
            member: MemberId::Key("L".into()),
        }
        .validate(&schema),
    );
    assert!(
        EffectOp::MoveMember {
            collection: layers_of("Cube"),
            member: MemberId::Index(0),
            to: 2,
        }
        .validate(&schema)
        .is_ok()
    );
    invalid(
        EffectOp::MoveMember {
            collection: nodes_of("M"),
            member: MemberId::Key("Mix".into()),
            to: 0,
        }
        .validate(&schema),
    );
}

#[test]
fn bulk_writes_match_channel_layout_and_size_limit() {
    let schema = schema();
    let write = |dtype, shape: Vec<u64>| EffectOp::WriteBulk {
        node: mesh("Cube"),
        node_type: "Mesh".into(),
        channel: "uv".into(),
        dtype,
        shape,
        sha256: digest("uv"),
    };
    let ok = write(BulkDtype::Float32, vec![5124, 2]);
    assert_eq!(
        ok.validate(&schema).unwrap().as_str(),
        "fixture:Mesh.uv:write"
    );
    assert_eq!(ok.tier(), EffectTier::Bulk);
    invalid(write(BulkDtype::Float64, vec![5124, 2]).validate(&schema));
    invalid(write(BulkDtype::Float32, vec![5124, 3]).validate(&schema));
    invalid(write(BulkDtype::Float32, vec![5124]).validate(&schema));
    invalid(write(BulkDtype::Float32, vec![u64::MAX, 2]).validate(&schema));
    invalid(write(BulkDtype::Float32, vec![1 << 40, 2]).validate(&schema));
}

#[test]
fn adoption_is_opaque_challenged_and_cannot_understate_sensitivity() {
    let schema = schema();
    let adopt = |node: NodeAddress, node_type: &str, sensitive| EffectOp::AdoptSubtree {
        node,
        node_type: node_type.into(),
        sha256: digest("subtree"),
        sensitive,
    };
    let text = NodeAddress::document_node("texts", "script.py");
    invalid(adopt(text.clone(), "Text", false).validate(&schema));
    let sensitive = adopt(text, "Text", true);
    assert_eq!(
        sensitive.validate(&schema).unwrap().as_str(),
        "fixture:Text:adopt"
    );
    assert!(sensitive.requires_challenge());
    assert_eq!(sensitive.risk(), EffectRisk::Destructive);
    assert!(adopt(mesh("Cube"), "Mesh", false).validate(&schema).is_ok());
    let whole = EffectOp::AdoptDocument {
        sha256: digest("doc"),
    };
    assert_eq!(
        whole.validate(&schema).unwrap().as_str(),
        "fixture:document:adopt"
    );
    assert!(whole.requires_challenge());
}

#[test]
fn addresses_reject_malformed_paths() {
    let schema = schema();
    let orphan_member = NodeAddress {
        root: "materials".into(),
        key: "M".into(),
        path: vec![PathSegment::Member("x".into())],
    };
    invalid(set(orphan_member, "Material", "roughness", json!(0.1)).validate(&schema));
    let control = material("bad\u{7}key");
    invalid(set(control, "Material", "roughness", json!(0.1)).validate(&schema));
}

#[test]
fn ops_round_trip_and_reject_unknown_fields() {
    let op = EffectOp::AddMember {
        collection: nodes_of("M"),
        constructor: "new".into(),
        key: Some("Mix".into()),
        params: [("type".to_string(), ParamValue::Value(json!("MIX")))].into(),
    };
    assert_eq!(round_trip(&op), op);
    let smuggled = br#"{"op":"set_value","node":{"root":"materials","key":"M"},"node_type":"Material","property":"roughness","value":0.1,"script":"x"}"#;
    assert!(strict_decode::<EffectOp>(smuggled).is_err());
    let generic_call = br#"{"op":"call","function":"bpy.ops.wm.quit"}"#;
    assert!(strict_decode::<EffectOp>(generic_call).is_err());
}

#[test]
fn node_creation_takes_constructor_arguments() {
    let mut schema = schema();
    schema.roots[0].constructors[0].params = vec![ParamSchema {
        id: "data".into(),
        required: true,
        value: None,
        reference: Some("Image".into()),
    }];
    schema.validate().unwrap();
    let create = |params: Vec<(&str, ParamValue)>| EffectOp::CreateNode {
        root: "materials".into(),
        key: "New".into(),
        kind: "Material".into(),
        constructor: Some("new".into()),
        params: params.into_iter().map(|(k, v)| (k.into(), v)).collect(),
    };
    invalid(create(vec![]).validate(&schema));
    invalid(create(vec![("data", ParamValue::Value(json!("Img")))]).validate(&schema));
    let with_data = create(vec![(
        "data",
        ParamValue::Reference(NodeAddress::document_node("images", "Img")),
    )]);
    assert_eq!(
        with_data.validate(&schema).unwrap().as_str(),
        "fixture:Material:create"
    );
    let unknown = EffectOp::CreateNode {
        root: "materials".into(),
        key: "New".into(),
        kind: "Material".into(),
        constructor: Some("from_file".into()),
        params: Default::default(),
    };
    invalid(unknown.validate(&schema));
}

#[test]
fn integer_ranges_compare_exactly_above_two_to_the_fifty_third() {
    let mut schema = schema();
    for ty in &mut schema.types {
        for p in &mut ty.properties {
            if let (true, Some(v)) = (p.id == "weight", p.value.as_mut()) {
                v.max = Some(9_007_199_254_740_992.0);
            }
        }
    }
    schema.validate().unwrap();
    let layer = mesh("Cube").child([PathSegment::Field("layers".into()), PathSegment::Index(0)]);
    assert!(
        set(
            layer.clone(),
            "Layer",
            "weight",
            json!(9_007_199_254_740_992_i64)
        )
        .validate(&schema)
        .is_ok()
    );
    // As f64 this value rounds to the bound itself and would pass.
    invalid(set(layer, "Layer", "weight", json!(9_007_199_254_740_993_i64)).validate(&schema));
}

#[test]
fn type_ids_reserve_the_key_separator() {
    // `A.b` with member `c` would share `app:A.b.c:set` with `A` and member `b.c`.
    let mut s = schema();
    let mut dotted = ty("Mesh.data");
    dotted.properties = vec![property(
        "c",
        PropertyClass::Managed,
        Some(value(ValueKind::Bool)),
    )];
    s.types.push(dotted);
    assert!(s.validate().is_err());
}

#[test]
fn sensitivity_reaches_through_nested_structures_collections_and_subtypes() {
    let mut s = schema();
    let plain = ty("Plain");
    let mut secretive = ty("Secretive");
    secretive.base = Some("Plain".into());
    secretive.properties = vec![property(
        "key",
        PropertyClass::Sensitive,
        Some(value(ValueKind::String)),
    )];
    let mut shelf = ty("Shelf");
    shelf.nested = vec![NestedSchema {
        id: "slot".into(),
        element_type: "Plain".into(),
    }];
    let mut rack = ty("Rack");
    rack.collections = vec![CollectionSchema {
        id: "plains".into(),
        element_type: "Plain".into(),
        identity: MemberIdentity::Keyed,
        constructors: vec![],
        removable: false,
        movable: false,
    }];
    let mut cabinet = ty("Cabinet");
    cabinet.nested = vec![NestedSchema {
        id: "rack".into(),
        element_type: "Rack".into(),
    }];
    s.types.extend([plain, secretive, shelf, rack, cabinet]);
    s.roots.push(root("cabinets", "Cabinet", false, false));
    s.validate().unwrap();

    // `Plain` names an observed node kind, so its subtypes do not count against it.
    assert!(!s.holds_sensitive("Plain"));
    assert!(s.holds_sensitive("Secretive"));
    assert!(s.holds_sensitive("Shelf"));
    assert!(s.holds_sensitive("Rack"));
    assert!(s.holds_sensitive("Cabinet"));
    assert!(s.holds_sensitive("Material"));
    assert!(!s.holds_sensitive("Mesh"));

    let adopt = |sensitive| EffectOp::AdoptSubtree {
        node: NodeAddress::document_node("cabinets", "C"),
        node_type: "Cabinet".into(),
        sha256: digest("cabinet"),
        sensitive,
    };
    invalid(adopt(false).validate(&s));
    assert!(adopt(true).validate(&s).is_ok());
}
