mod common;

use common::*;
use semwright_effect_governance::*;
use serde_json::json;
use std::collections::BTreeMap;

fn material_node(key: &str, roughness: f64, children: Vec<StateNode>) -> StateNode {
    StateNode::sealed(
        material(key),
        "Material",
        BTreeMap::from([("roughness".to_string(), json!(roughness))]),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        children,
        true,
    )
    .unwrap()
}

fn tree_node(key: &str, nodes: Vec<StateNode>) -> StateNode {
    StateNode::sealed(
        material(key).child([PathSegment::Field("node_tree".into())]),
        "NodeTree",
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        nodes,
        true,
    )
    .unwrap()
}

fn shader_node(material_key: &str, name: &str, x: f64) -> StateNode {
    StateNode::sealed(
        material(material_key).child([
            PathSegment::Field("node_tree".into()),
            PathSegment::Field("nodes".into()),
            PathSegment::Member(name.into()),
        ]),
        "Node",
        BTreeMap::from([("location".to_string(), json!([x, 0.0]))]),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        vec![],
        true,
    )
    .unwrap()
}

fn mesh_node(key: &str) -> StateNode {
    StateNode::sealed(
        mesh(key),
        "Mesh",
        BTreeMap::new(),
        BTreeMap::from([("material".to_string(), Some(material("M")))]),
        BTreeMap::from([(
            "uv".to_string(),
            BulkDescriptor {
                dtype: BulkDtype::Float32,
                shape: vec![4, 2],
                sha256: digest("uv"),
            },
        )]),
        digest("opaque"),
        vec![],
        true,
    )
    .unwrap()
}

fn tree(nodes: Vec<StateNode>) -> StateTree {
    let schema = schema();
    StateTree {
        contract_version: EFFECT_CONTRACT_VERSION,
        app: schema.app.clone(),
        schema_digest: schema.digest().unwrap(),
        nodes,
    }
}

fn document() -> StateTree {
    tree(vec![
        material_node(
            "M",
            0.5,
            vec![tree_node("M", vec![shader_node("M", "Mix", 1.0)])],
        ),
        mesh_node("Cube"),
    ])
}

#[test]
fn canonical_digests_are_stable() {
    // Golden values computed independently from canonical JSON (sorted keys, compact).
    assert_eq!(
        canonical_digest(&BTreeMap::<String, serde_json::Value>::new())
            .unwrap()
            .as_str(),
        "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
    );
    let node = StateNode::sealed(
        material("Mat"),
        "Material",
        BTreeMap::from([("blend".to_string(), json!("OPAQUE"))]),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        vec![],
        true,
    )
    .unwrap();
    assert_eq!(
        node.digests.values.as_str(),
        "81dd9263871d884ecba2abf0d13e22332c4512f7b167aba809d6225de79a69ac"
    );
    assert_eq!(
        node.digests.children.as_str(),
        "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945"
    );
    assert_eq!(
        node.node_digest().unwrap().as_str(),
        "ec388ca4bccceb1ce7b0ee185b07479471e56757256b039c01ae85a1951e638a"
    );
    let op = set(material("Mat"), "Material", "roughness", json!(1));
    assert_eq!(
        canonical_digest(&op).unwrap().as_str(),
        "883bd77d9568d13e7a5ff62249d2b5b9f67d47ecb1d6a251399f5f07955dfdb0"
    );
}

#[test]
fn schema_digest_ignores_key_order() {
    let schema = schema();
    let mut value = serde_json::to_value(&schema).unwrap();
    // Rebuild the top-level object with keys inserted in reverse order.
    let object = value.as_object().unwrap().clone();
    let reversed: serde_json::Map<_, _> = object.into_iter().rev().collect();
    value = serde_json::Value::Object(reversed);
    let reparsed = ApiSchema::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(reparsed.digest().unwrap(), schema.digest().unwrap());
}

#[test]
fn state_tree_verifies_and_validates_against_schema() {
    let schema = schema();
    let doc = document();
    doc.validate(&schema).unwrap();
    assert!(doc.complete());
    let bytes = serde_json::to_vec(&doc).unwrap();
    assert_eq!(StateTree::parse(&bytes).unwrap(), doc);
    let mix = material("M").child([
        PathSegment::Field("node_tree".into()),
        PathSegment::Field("nodes".into()),
        PathSegment::Member("Mix".into()),
    ]);
    assert_eq!(doc.find(&mix).unwrap().kind, "Node");
    assert!(doc.find(&material("Missing")).is_none());
}

#[test]
fn tampered_detail_is_detected() {
    let mut doc = document();
    if let Some(values) = doc.nodes[0].values.as_mut() {
        values.insert("roughness".into(), json!(0.9));
    }
    assert!(doc.verify().is_err());

    let mut doc = document();
    doc.nodes[0].children[0].children[0].digests.opaque = digest("other");
    assert!(
        doc.verify().is_err(),
        "a child change must break the parent's children digest"
    );
}

#[test]
fn digests_do_not_depend_on_detail_presence() {
    let full = document();
    let mut sparse = full.clone();
    sparse.nodes[0].values = None;
    sparse.nodes[1].relations = None;
    sparse.nodes[1].bulk = None;
    sparse.verify().unwrap();
    assert_eq!(sparse.digest().unwrap(), full.digest().unwrap());
}

#[test]
fn any_nested_change_changes_the_document_digest() {
    let base = document();
    let changed = tree(vec![
        material_node(
            "M",
            0.5,
            vec![tree_node("M", vec![shader_node("M", "Mix", 2.0)])],
        ),
        mesh_node("Cube"),
    ]);
    changed.verify().unwrap();
    assert_ne!(changed.digest().unwrap(), base.digest().unwrap());
    assert_eq!(
        changed.nodes[1].node_digest().unwrap(),
        base.nodes[1].node_digest().unwrap(),
        "unrelated subtrees keep their digest"
    );
}

#[test]
fn incomplete_subtrees_are_explicit_and_local() {
    let mut doc = document();
    doc.nodes[0].children[0].complete = false;
    doc.nodes[0].children[0].truncation = None;
    let recompute = |doc: &mut StateTree| {
        let child = doc.nodes[0].children.clone();
        let parent = &mut doc.nodes[0];
        parent.digests.children = {
            let rebuilt = StateNode::sealed(
                parent.address.clone(),
                parent.kind.clone(),
                BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::new(),
                digest("opaque"),
                child,
                true,
            )
            .unwrap();
            rebuilt.digests.children
        };
    };
    recompute(&mut doc);
    assert!(doc.verify().is_err(), "truncation reason is mandatory");
    doc.nodes[0].children[0].truncation = Some("budget".into());
    doc.verify().unwrap();
    assert!(!doc.complete());
    assert!(doc.nodes[1].subtree_complete());
}

#[test]
fn state_rejects_undeclared_structure() {
    let schema = schema();
    let mut stray = document();
    stray.nodes[0].children[0].children.push(
        StateNode::sealed(
            material("M").child([
                PathSegment::Field("node_tree".into()),
                PathSegment::Field("links".into()),
                PathSegment::Index(0),
            ]),
            "Node",
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            digest("opaque"),
            vec![],
            true,
        )
        .unwrap(),
    );
    let mut rebuild = stray.nodes[0].children[0].clone();
    rebuild = StateNode::sealed(
        rebuild.address,
        rebuild.kind,
        BTreeMap::new(),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        rebuild.children,
        true,
    )
    .unwrap();
    stray.nodes[0] = material_node("M", 0.5, vec![rebuild]);
    stray.verify().unwrap();
    assert!(stray.validate(&schema).is_err());

    let mut sensitive_detail = document();
    sensitive_detail.nodes[0] = StateNode::sealed(
        material("M"),
        "Material",
        BTreeMap::from([("script".to_string(), json!("print(1)"))]),
        BTreeMap::new(),
        BTreeMap::new(),
        digest("opaque"),
        vec![],
        true,
    )
    .unwrap();
    assert!(sensitive_detail.validate(&schema).is_err());

    let mut wrong_root = document();
    wrong_root.nodes[1].address.root = "materials".into();
    assert!(wrong_root.validate(&schema).is_err());

    let mut other_schema = document();
    other_schema.schema_digest = digest("another schema");
    assert!(other_schema.validate(&schema).is_err());
}

fn draft(schema: &ApiSchema) -> PlanDraft {
    PlanDraft {
        plan_id: "plan-1".into(),
        app: schema.app.clone(),
        schema_digest: schema.digest().unwrap(),
        base_state: digest("base"),
        typed_state: digest("target"),
        replay_state: digest("target"),
        target_state: digest("target"),
        typed: vec![
            set(material("M"), "Material", "roughness", json!(0.2)),
            set(material("N"), "Material", "roughness", json!(0.3)),
            EffectOp::AddMember {
                collection: nodes_of("M"),
                constructor: "new".into(),
                key: Some("Mix".into()),
                params: [("type".to_string(), ParamValue::Value(json!("MIX")))].into(),
            },
        ],
        bulk: vec![],
        opaque: vec![],
        coverage: PlanCoverage {
            typed: 3,
            bulk: 0,
            opaque: 0,
            unobserved: 0,
            complete: true,
        },
    }
}

fn uv_write() -> EffectOp {
    EffectOp::WriteBulk {
        node: mesh("Cube"),
        node_type: "Mesh".into(),
        channel: "uv".into(),
        dtype: BulkDtype::Float32,
        shape: vec![5124, 2],
        sha256: digest("uv"),
    }
}

fn adoption() -> OpaqueChange {
    OpaqueChange {
        op: EffectOp::AdoptSubtree {
            node: mesh("Cube"),
            node_type: "Mesh".into(),
            sha256: digest("cube"),
            sensitive: false,
        },
        evidence: Evidence {
            node: Some(mesh("Cube")),
            items: vec![EvidenceItem {
                field: "vertices".into(),
                before: Some(json!(8)),
                after: Some(json!(5124)),
            }],
            truncated: false,
        },
    }
}

#[test]
fn sealed_plan_validates_and_round_trips() {
    let schema = schema();
    let plan = EffectPlan::seal(draft(&schema), &schema).unwrap();
    assert!(plan.is_fully_typed());
    assert!(!plan.requires_challenge());
    let bytes = serde_json::to_vec(&plan).unwrap();
    assert_eq!(EffectPlan::parse(&bytes, &schema).unwrap(), plan);
    let groups = plan.approval_groups(&schema).unwrap();
    assert_eq!(
        groups,
        vec![
            ApprovalGroup {
                key: set(material("M"), "Material", "roughness", json!(0.2))
                    .validate(&schema)
                    .unwrap(),
                tier: EffectTier::Typed,
                count: 2,
            },
            ApprovalGroup {
                key: groups[1].key.clone(),
                tier: EffectTier::Typed,
                count: 1,
            },
        ]
    );
    assert_eq!(groups[1].key.as_str(), "fixture:NodeTree.nodes:add[MIX]");
}

#[test]
fn plan_tiers_drive_worst_tier_and_challenge() {
    let schema = schema();
    let mut d = draft(&schema);
    d.bulk = vec![uv_write()];
    d.coverage.bulk = 1;
    let bulk = EffectPlan::seal(d.clone(), &schema).unwrap();
    assert_eq!(bulk.worst_tier(), EffectTier::Bulk);
    assert!(!bulk.is_fully_typed());

    d.opaque = vec![adoption()];
    d.coverage.opaque = 1;
    let opaque = EffectPlan::seal(d, &schema).unwrap();
    assert_eq!(opaque.worst_tier(), EffectTier::Opaque);
    assert!(opaque.requires_challenge());
    let groups = opaque.approval_groups(&schema).unwrap();
    assert_eq!(groups.last().unwrap().tier, EffectTier::Opaque);
    assert_eq!(groups.last().unwrap().key.as_str(), "fixture:Mesh:adopt");
}

#[test]
fn plans_reject_misplaced_tiers_and_inconsistent_coverage() {
    let schema = schema();

    let mut d = draft(&schema);
    d.typed.push(uv_write());
    d.coverage.typed = 4;
    assert!(
        EffectPlan::seal(d, &schema).is_err(),
        "bulk op in typed tier"
    );

    let mut d = draft(&schema);
    d.bulk = vec![set(material("M"), "Material", "roughness", json!(0.2))];
    d.coverage.bulk = 1;
    assert!(
        EffectPlan::seal(d, &schema).is_err(),
        "typed op in bulk tier"
    );

    let mut d = draft(&schema);
    d.opaque = vec![OpaqueChange {
        op: uv_write(),
        evidence: adoption().evidence,
    }];
    d.coverage.opaque = 1;
    assert!(
        EffectPlan::seal(d, &schema).is_err(),
        "bulk op in opaque tier"
    );

    let mut d = draft(&schema);
    d.coverage.typed = 2;
    assert!(EffectPlan::seal(d, &schema).is_err(), "miscounted coverage");

    let mut d = draft(&schema);
    d.typed[0] = set(material("M"), "Material", "script", json!("x"));
    assert!(matches!(
        EffectPlan::seal(d, &schema),
        Err(ContractError::Denied(_))
    ));

    let mut d = draft(&schema);
    d.schema_digest = digest("stale schema");
    assert!(EffectPlan::seal(d, &schema).is_err(), "schema mismatch");
}

#[test]
fn incomplete_observation_never_yields_a_fully_typed_plan() {
    let schema = schema();
    let mut d = draft(&schema);
    d.coverage.complete = false;
    d.coverage.unobserved = 1;
    assert!(
        EffectPlan::seal(d.clone(), &schema).is_err(),
        "incomplete plan without opaque adoption"
    );
    d.opaque = vec![OpaqueChange {
        op: EffectOp::AdoptDocument {
            sha256: digest("doc"),
        },
        evidence: Evidence {
            node: None,
            items: vec![],
            truncated: true,
        },
    }];
    d.coverage.opaque = 1;
    let plan = EffectPlan::seal(d.clone(), &schema).unwrap();
    assert!(!plan.is_fully_typed());
    assert_eq!(plan.worst_tier(), EffectTier::Opaque);

    d.coverage.unobserved = 0;
    assert!(
        EffectPlan::seal(d, &schema).is_err(),
        "complete=false with nothing unobserved is contradictory"
    );
}

#[test]
fn plan_digest_binds_every_field() {
    let schema = schema();
    let plan = EffectPlan::seal(draft(&schema), &schema).unwrap();
    let mut tampered = plan.clone();
    tampered.typed[0] = set(material("M"), "Material", "roughness", json!(0.9));
    assert!(tampered.validate(&schema).is_err());
    let mut retargeted = plan.clone();
    retargeted.base_state = digest("other base");
    assert!(retargeted.validate(&schema).is_err());
    let mut renamed = plan;
    renamed.plan_id = "plan-2".into();
    assert!(renamed.validate(&schema).is_err());
}

#[test]
fn plan_rejects_oversized_evidence() {
    let schema = schema();
    let mut d = draft(&schema);
    let mut change = adoption();
    change.evidence.items = (0..=MAX_EVIDENCE_ITEMS)
        .map(|i| EvidenceItem {
            field: format!("f{i}"),
            before: None,
            after: None,
        })
        .collect();
    d.opaque = vec![change];
    d.coverage.opaque = 1;
    assert!(EffectPlan::seal(d, &schema).is_err());
}

#[test]
fn plan_rejects_structured_or_long_evidence_values() {
    let schema = schema();
    let seal = |evidence: Evidence| {
        let mut d = draft(&schema);
        let mut change = adoption();
        change.evidence = evidence;
        d.opaque = vec![change];
        d.coverage.opaque = 1;
        EffectPlan::seal(d, &schema)
    };
    let fact = |after: serde_json::Value| Evidence {
        node: Some(mesh("Cube")),
        items: vec![EvidenceItem {
            field: "vertices".into(),
            before: None,
            after: Some(after),
        }],
        truncated: false,
    };
    assert!(seal(fact(json!("short text"))).is_ok());
    assert!(seal(fact(json!([1, 2, 3]))).is_err());
    assert!(seal(fact(json!({"nested": true}))).is_err());
    assert!(seal(fact(json!("x".repeat(MAX_EVIDENCE_VALUE_BYTES + 1)))).is_err());
    let mut misplaced = fact(json!(1));
    misplaced.node = Some(NodeAddress::document_node("meshes", ""));
    assert!(seal(misplaced).is_err());
}

#[test]
fn evidence_values_are_fitted_to_the_bound() {
    assert_eq!(bound_evidence_value(json!(3)), (json!(3), false));
    assert_eq!(bound_evidence_value(json!([1, 2])), (json!("[1,2]"), false));
    let (cut, was_cut) = bound_evidence_value(json!("é".repeat(MAX_EVIDENCE_VALUE_BYTES)));
    assert!(was_cut);
    let text = cut.as_str().unwrap();
    assert!(text.len() <= MAX_EVIDENCE_VALUE_BYTES && text.ends_with("..."));
}

#[test]
fn json_schemas_exist_for_every_contract_type() {
    for (name, schema) in [
        ("ApiSchema", schemars::schema_for!(ApiSchema)),
        ("StateTree", schemars::schema_for!(StateTree)),
        ("EffectOp", schemars::schema_for!(EffectOp)),
        ("EffectPlan", schemars::schema_for!(EffectPlan)),
    ] {
        let value = serde_json::to_value(&schema).unwrap();
        assert_eq!(value["title"], name);
    }
}
