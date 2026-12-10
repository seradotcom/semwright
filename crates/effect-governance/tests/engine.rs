//! Engine behavior over the in-memory reference adapter (a fixture, not a real app).

use async_trait::async_trait;
use proptest::prelude::*;
use semwright_effect_governance::reference::*;
use semwright_effect_governance::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

const BASE: &str = "base.doc";
const TARGET: &str = "target.doc";
const WORK: &str = "work.doc";

fn adapter_with(base: &ToyDocument, target: &ToyDocument) -> ReferenceAdapter {
    let adapter = ReferenceAdapter::new();
    adapter.insert(BASE, base.clone()).unwrap();
    adapter.insert(TARGET, target.clone()).unwrap();
    adapter.insert(WORK, base.clone()).unwrap();
    adapter
}

fn doc(nodes: Vec<(&str, &str, ToyNode)>) -> ToyDocument {
    let mut document = ToyDocument::default();
    for (root, key, node) in nodes {
        document.insert(root, key, node);
    }
    document
}

fn item(mode: &str, value: f64) -> ToyNode {
    let mut node = ToyNode::item(mode);
    node.values.insert("value".into(), json!(value));
    node
}

fn state_of(document: &ToyDocument) -> StateTree {
    document_state(&reference_schema(), document).unwrap()
}

fn keys(plan: &EffectPlan) -> Vec<String> {
    plan.approval_groups(&reference_schema())
        .unwrap()
        .into_iter()
        .map(|g| format!("{}x{}", g.count, g.key))
        .collect()
}

/// Document nodes whose subtree differs between two states, or cannot be shown equal.
fn differing_scopes(a: &StateTree, b: &StateTree) -> BTreeSet<NodeAddress> {
    let index = |t: &StateTree| -> BTreeMap<NodeAddress, (Digest, bool)> {
        t.nodes
            .iter()
            .map(|n| {
                (
                    n.address.clone(),
                    (n.node_digest().unwrap(), n.subtree_complete()),
                )
            })
            .collect()
    };
    let (ia, ib) = (index(a), index(b));
    ia.keys()
        .chain(ib.keys())
        .filter(|k| match (ia.get(*k), ib.get(*k)) {
            (Some((da, ca)), Some((db, cb))) => da != db || !ca || !cb,
            _ => true,
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn identical_documents_need_no_operations() {
    let document = doc(vec![(ITEMS, "a", item("A", 12.5))]);
    let adapter = adapter_with(&document, &document);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert!(plan.is_fully_typed());
    assert!(plan.typed.is_empty() && plan.bulk.is_empty() && plan.opaque.is_empty());
    assert_eq!(plan.base_state, plan.target_state);
}

#[tokio::test]
async fn nested_creation_and_values_replay_as_typed_operations() {
    let base = doc(vec![(ITEMS, "keep", item("A", 0.0))]);
    let mut created = item("B", 50.0);
    created.items.insert("x".into(), item("C", 12.5));
    created.layers = vec![ToyNode::layer(), ToyNode::layer()];
    created.layers[1].values.insert("weight".into(), json!(3));
    created.relations.insert(
        "link".into(),
        Some(NodeAddress::document_node(ITEMS, "keep")),
    );
    let target = doc(vec![
        (ITEMS, "keep", item("A", 0.0)),
        (ITEMS, "new", created),
    ]);
    let adapter = adapter_with(&base, &target);

    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert!(plan.is_fully_typed(), "{:?}", plan.opaque);
    assert_eq!(plan.replay_state, plan.target_state);
    let keys = keys(&plan);
    for expected in [
        "1xreference:Item:create",
        "1xreference:Item.items:add[C]",
        "2xreference:Item.layers:add",
        "1xreference:Item.link:relate",
        "1xreference:Layer.weight:set",
    ] {
        assert!(
            keys.iter().any(|k| k == expected),
            "{expected} not in {keys:?}"
        );
    }

    let report = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything())
        .await
        .unwrap();
    assert!(report.verified && report.persisted);
    assert!(report.discarded.is_empty());
    assert_eq!(report.observed_state, plan.target_state);
    assert_eq!(adapter.document(WORK).unwrap().unwrap(), target);
}

#[tokio::test]
async fn removals_are_typed_where_the_schema_allows_them() {
    let mut owner = item("A", 0.0);
    owner.items.insert("gone".into(), item("A", 0.0));
    owner.layers = vec![ToyNode::layer(), ToyNode::layer(), ToyNode::layer()];
    let base = doc(vec![
        (ITEMS, "owner", owner.clone()),
        (ITEMS, "old", item("A", 1.0)),
    ]);
    let mut trimmed = owner;
    trimmed.items.clear();
    trimmed.layers.truncate(1);
    let target = doc(vec![(ITEMS, "owner", trimmed)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert!(plan.is_fully_typed(), "{:?}", plan.opaque);
    let keys = keys(&plan);
    assert!(keys.contains(&"1xreference:Item:remove".to_string()));
    assert!(keys.contains(&"1xreference:Item.items:remove".to_string()));
    assert!(keys.contains(&"2xreference:Item.layers:remove".to_string()));
}

#[tokio::test]
async fn bulk_channels_are_written_and_can_be_left_out() {
    let base = doc(vec![(ITEMS, "mesh", item("A", 0.0))]);
    let mut uv = item("A", 0.0);
    uv.bulk.insert(
        "points".into(),
        BulkPayload {
            dtype: BulkDtype::Float32,
            shape: vec![3, 2],
            bytes: vec![7; 24],
        },
    );
    uv.values.insert("label".into(), json!("unwrapped"));
    let target = doc(vec![(ITEMS, "mesh", uv)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert_eq!(plan.worst_tier(), EffectTier::Bulk);
    assert_eq!(plan.bulk.len(), 1);
    assert_ne!(plan.typed_state, plan.replay_state);

    let typed = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::typed_only())
        .await
        .unwrap();
    assert!(typed.verified && typed.persisted);
    assert_eq!(typed.observed_state, plan.typed_state);
    assert_eq!(typed.discarded.len(), 1);
    assert_eq!(typed.discarded[0].as_str(), "reference:Item.points:write");

    adapter.insert(WORK, base.clone()).unwrap();
    let full = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything())
        .await
        .unwrap();
    assert!(full.verified && full.persisted);
    assert_eq!(full.observed_state, plan.target_state);
}

#[tokio::test]
async fn untyped_content_is_adopted_per_document_node_with_evidence() {
    let base = doc(vec![
        (ITEMS, "a", item("A", 0.0)),
        (ITEMS, "b", item("A", 0.0)),
    ]);
    let mut changed = item("A", 0.0);
    changed.blob = "sculpted".into();
    let mut other = item("A", 12.5);
    other.blob = "edited".into();
    let target = doc(vec![(ITEMS, "a", changed), (ITEMS, "b", other)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert_eq!(plan.opaque.len(), 2);
    assert!(plan.requires_challenge());
    let evidence = &plan.opaque[0].evidence;
    let blob = evidence
        .items
        .iter()
        .find(|i| i.field == "blob_bytes")
        .unwrap();
    assert_eq!(blob.before, Some(json!(0)));
    assert_eq!(blob.after, Some(json!(8)));
    assert!(matches!(
        &plan.opaque[0].op,
        EffectOp::AdoptSubtree {
            sensitive: true,
            ..
        }
    ));

    let only_a = ApplySelection {
        bulk: true,
        adopt: AdoptSelection::Nodes(vec![NodeAddress::document_node(ITEMS, "a")]),
    };
    let report = apply(&adapter, &plan, WORK, TARGET, &only_a).await.unwrap();
    assert!(report.verified && report.persisted);
    assert_eq!(report.discarded.len(), 1);
    assert_eq!(report.discarded[0].as_str(), "reference:Item:adopt");
    let saved = adapter.document(WORK).unwrap().unwrap();
    assert_eq!(saved.roots[ITEMS]["a"].blob, "sculpted");
    assert_eq!(saved.roots[ITEMS]["b"].blob, "");
    assert_eq!(saved.roots[ITEMS]["b"].values["value"], json!(12.5));
}

#[tokio::test]
async fn removal_from_a_closed_root_falls_back_to_document_adoption() {
    let base = doc(vec![
        (ARCHIVE, "kept", item("A", 0.0)),
        (ARCHIVE, "dropped", item("A", 0.0)),
    ]);
    let target = doc(vec![(ARCHIVE, "kept", item("A", 0.0))]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert_eq!(plan.opaque.len(), 1);
    assert!(matches!(plan.opaque[0].op, EffectOp::AdoptDocument { .. }));
    let report = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything())
        .await
        .unwrap();
    assert!(report.verified && report.persisted);
    assert_eq!(adapter.document(WORK).unwrap().unwrap(), target);
}

#[tokio::test]
async fn incomplete_reads_are_never_fully_typed() {
    let mut partial = item("A", 0.0);
    partial.truncated = true;
    let document = doc(vec![(ITEMS, "big", partial)]);
    let adapter = adapter_with(&document, &document);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert!(!plan.is_fully_typed());
    assert!(!plan.coverage.complete);
    assert_eq!(plan.coverage.unobserved, 1);
    assert_eq!(plan.worst_tier(), EffectTier::Opaque);
}

#[tokio::test]
async fn sensitive_changes_are_adopted_as_sensitive() {
    let base = doc(vec![(ITEMS, "script", item("A", 0.0))]);
    let mut edited = item("A", 0.0);
    edited.secret = Some("import os".into());
    let target = doc(vec![(ITEMS, "script", edited)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert!(plan.typed.is_empty());
    assert!(matches!(
        &plan.opaque[0].op,
        EffectOp::AdoptSubtree {
            sensitive: true,
            ..
        }
    ));
}

#[tokio::test]
async fn a_changed_base_is_a_conflict_and_nothing_is_written() {
    let base = doc(vec![(ITEMS, "a", item("A", 0.0))]);
    let target = doc(vec![(ITEMS, "a", item("B", 50.0))]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    let drifted = doc(vec![(ITEMS, "a", item("A", 12.5))]);
    adapter.insert(WORK, drifted.clone()).unwrap();
    let result = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything()).await;
    assert!(matches!(result, Err(ContractError::Stale(_))), "{result:?}");
    assert_eq!(adapter.saves().unwrap(), 0);
    assert_eq!(adapter.document(WORK).unwrap().unwrap(), drifted);
}

#[tokio::test]
async fn a_changed_source_is_a_conflict_for_bulk_and_adoption() {
    let base = doc(vec![(ITEMS, "a", item("A", 0.0))]);
    let mut target_node = item("A", 0.0);
    target_node.blob = "x".into();
    let target = doc(vec![(ITEMS, "a", target_node)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    let mut moved = item("A", 0.0);
    moved.blob = "y".into();
    adapter
        .insert(TARGET, doc(vec![(ITEMS, "a", moved)]))
        .unwrap();
    let result = apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything()).await;
    assert!(matches!(result, Err(ContractError::Stale(_))), "{result:?}");
    assert_eq!(adapter.saves().unwrap(), 0);
}

/// Wraps the reference adapter and reports an uncertain outcome on the first typed op.
struct Uncertain {
    inner: ReferenceAdapter,
    tripped: AtomicBool,
}

#[async_trait]
impl EffectAdapter for Uncertain {
    async fn schema(&self) -> Result<ApiSchema> {
        self.inner.schema().await
    }
    async fn open_scratch(&self, document: &str) -> Result<()> {
        self.inner.open_scratch(document).await
    }
    async fn state(&self, detail: &[NodeAddress]) -> Result<StateTree> {
        self.inner.state(detail).await
    }
    async fn apply(&self, op: &EffectOp, source: &str) -> Result<()> {
        if !self.tripped.swap(true, Ordering::SeqCst) {
            return Err(ContractError::Unknown("bridge timed out".into()));
        }
        self.inner.apply(op, source).await
    }
    async fn adopt(&self, op: &EffectOp, source: &str) -> Result<()> {
        self.inner.adopt(op, source).await
    }
    async fn save_and_reopen(&self) -> Result<StateTree> {
        self.inner.save_and_reopen().await
    }
}

#[tokio::test]
async fn an_uncertain_outcome_stops_planning_without_retry() {
    let base = doc(vec![(ITEMS, "a", item("A", 0.0))]);
    let target = doc(vec![(ITEMS, "a", item("B", 50.0))]);
    let adapter = Uncertain {
        inner: adapter_with(&base, &target),
        tripped: AtomicBool::new(false),
    };
    let result = plan(&adapter, BASE, TARGET).await;
    assert!(
        matches!(result, Err(ContractError::Unknown(_))),
        "{result:?}"
    );
}

#[test]
fn compare_reports_nested_changes_by_address() {
    let mut a = item("A", 0.0);
    a.items.insert("x".into(), item("A", 0.0));
    let mut b = a.clone();
    if let Some(x) = b.items.get_mut("x") {
        x.values.insert("value".into(), json!(50.0));
    }
    let delta = compare(
        &state_of(&doc(vec![(ITEMS, "a", a)])),
        &state_of(&doc(vec![(ITEMS, "a", b)])),
    )
    .unwrap();
    assert_eq!(delta.changes.len(), 1);
    let change = &delta.changes[0];
    assert_eq!(change.aspect, ChangeAspect::Values);
    assert_eq!(
        change.address.path,
        vec![
            PathSegment::Field("items".into()),
            PathSegment::Member("x".into())
        ]
    );
}

fn payload() -> impl Strategy<Value = BulkPayload> {
    (1u64..3, any::<u8>()).prop_map(|(n, seed)| BulkPayload {
        dtype: BulkDtype::Float32,
        shape: vec![n, 2],
        bytes: vec![seed; (n * 8) as usize],
    })
}

fn leaf() -> impl Strategy<Value = ToyNode> {
    (
        prop::sample::select(MODES.to_vec()),
        prop::sample::select(vec![0.0, 12.5, 50.0]),
        prop::sample::select(vec!["", "label"]),
        prop::option::of(prop::sample::select(vec!["a", "b", "c"])),
        prop::option::weighted(0.3, payload()),
        prop::sample::select(vec!["", "b1", "b2"]),
        prop::option::weighted(0.1, Just("secret".to_string())),
        prop::collection::vec(0i64..=10, 0..3),
        prop::bool::weighted(0.05),
    )
        .prop_map(
            |(mode, value, label, link, points, blob, secret, weights, truncated)| {
                let mut node = ToyNode::item(mode);
                node.values.insert("value".into(), json!(value));
                node.values.insert("label".into(), json!(label));
                node.relations.insert(
                    "link".into(),
                    link.map(|k| NodeAddress::document_node(ITEMS, k)),
                );
                if let Some(points) = points {
                    node.bulk.insert("points".into(), points);
                }
                node.blob = blob.into();
                node.secret = secret;
                node.layers = weights
                    .into_iter()
                    .map(|w| {
                        let mut layer = ToyNode::layer();
                        layer.values.insert("weight".into(), json!(w));
                        layer
                    })
                    .collect();
                node.truncated = truncated;
                node
            },
        )
}

fn node() -> impl Strategy<Value = ToyNode> {
    (
        leaf(),
        prop::collection::btree_map(prop::sample::select(vec!["x", "y"]), leaf(), 0..3),
    )
        .prop_map(|(mut node, items)| {
            node.items = items.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
            node
        })
}

fn document() -> impl Strategy<Value = ToyDocument> {
    (
        prop::collection::btree_map(prop::sample::select(vec!["a", "b", "c"]), node(), 0..3),
        prop::collection::btree_map(prop::sample::select(vec!["p", "q"]), leaf(), 0..2),
    )
        .prop_map(|(items, archive)| {
            let mut document = ToyDocument::default();
            for (key, node) in items {
                document.insert(ITEMS, key, node);
            }
            for (key, node) in archive {
                document.insert(ARCHIVE, key, node);
            }
            document
        })
}

/// A target that is either unrelated to the base or a light edit of it.
fn pair() -> impl Strategy<Value = (ToyDocument, ToyDocument)> {
    prop_oneof![
        (document(), document()),
        (
            document(),
            node(),
            prop::sample::select(vec!["a", "b", "c"])
        )
            .prop_map(|(base, replacement, key)| {
                let mut target = base.clone();
                target.insert(ITEMS, key, replacement);
                (base, target)
            }),
    ]
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn replay_matches_the_target_or_the_residual_names_exactly_what_differs(
        (base, target) in pair()
    ) {
        let adapter = adapter_with(&base, &target);
        let plan = run(plan(&adapter, BASE, TARGET)).unwrap();
        let schema = reference_schema();
        plan.validate(&schema).unwrap();
        let target_tree = state_of(&target);
        prop_assert_eq!(&plan.target_state, &target_tree.digest().unwrap());

        if plan.opaque.is_empty() {
            prop_assert!(plan.coverage.complete);
            prop_assert_eq!(&plan.replay_state, &plan.target_state);
        }
        // Anything the target hides cannot be claimed reproduced. An incomplete base
        // node may still be removed exactly, so only the target side is required here;
        // an incomplete base node that survives differs from the target and is adopted.
        if !target_tree.complete() {
            prop_assert!(!plan.is_fully_typed());
        }

        // Typed and bulk tiers only: the saved document differs from the target in
        // exactly the adopted scopes.
        let partial = run(apply(&adapter, &plan, WORK, TARGET, &ApplySelection {
            bulk: true,
            adopt: AdoptSelection::None,
        })).unwrap();
        prop_assert!(partial.verified && partial.persisted);
        prop_assert_eq!(&partial.observed_state, &plan.replay_state);
        let replayed = state_of(&adapter.document(WORK).unwrap().unwrap());
        let differing = differing_scopes(&replayed, &target_tree);
        let whole = plan.opaque.iter().any(|c| matches!(c.op, EffectOp::AdoptDocument { .. }));
        if whole {
            prop_assert_eq!(plan.opaque.len(), 1);
            prop_assert!(!differing.is_empty());
        } else {
            let adopted: BTreeSet<NodeAddress> = plan.opaque.iter().filter_map(|c| match &c.op {
                EffectOp::AdoptSubtree { node, .. } => Some(node.clone()),
                _ => None,
            }).collect();
            prop_assert_eq!(adopted, differing);
        }

        // Every tier: the saved document is the target.
        adapter.insert(WORK, base.clone()).unwrap();
        let full = run(apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything())).unwrap();
        prop_assert!(full.verified && full.persisted);
        prop_assert_eq!(&full.observed_state, &plan.target_state);
    }

    #[test]
    fn a_drifted_base_never_writes((base, target) in pair(), drift in leaf()) {
        let adapter = adapter_with(&base, &target);
        let plan = run(plan(&adapter, BASE, TARGET)).unwrap();
        let mut drifted = base.clone();
        drifted.insert(ARCHIVE, "drift", drift);
        adapter.insert(WORK, drifted.clone()).unwrap();
        let saves = adapter.saves().unwrap();
        let result = run(apply(&adapter, &plan, WORK, TARGET, &ApplySelection::everything()));
        prop_assert!(matches!(result, Err(ContractError::Stale(_))));
        prop_assert_eq!(adapter.saves().unwrap(), saves);
        prop_assert_eq!(adapter.document(WORK).unwrap().unwrap(), drifted);
    }
}

#[tokio::test]
async fn apply_ops_verifies_without_a_sealed_plan() {
    let base = doc(vec![(ITEMS, "a", item("A", 0.0))]);
    let target = doc(vec![(ITEMS, "a", item("B", 50.0))]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();

    let wrong = apply_ops(
        &adapter,
        WORK,
        TARGET,
        &plan.typed,
        &plan.base_state,
        &plan.base_state,
    )
    .await
    .unwrap();
    assert!(!wrong.verified && !wrong.persisted);
    assert_eq!(adapter.saves().unwrap(), 0);

    let report = apply_ops(
        &adapter,
        WORK,
        TARGET,
        &plan.typed,
        &plan.base_state,
        &plan.typed_state,
    )
    .await
    .unwrap();
    assert!(report.verified && report.persisted);
    assert_eq!(report.plan_id, None);
    assert_eq!(report.applied.len(), plan.typed.len());
    assert_eq!(adapter.document(WORK).unwrap().unwrap(), target);

    let drifted = apply_ops(
        &adapter,
        WORK,
        TARGET,
        &plan.typed,
        &plan.base_state,
        &plan.typed_state,
    )
    .await;
    assert!(
        matches!(drifted, Err(ContractError::Stale(_))),
        "{drifted:?}"
    );

    let adoption = [EffectOp::AdoptDocument {
        sha256: plan.target_state.clone(),
    }];
    let refused = apply_ops(
        &adapter,
        WORK,
        TARGET,
        &adoption,
        &plan.target_state,
        &plan.target_state,
    )
    .await;
    assert!(
        matches!(refused, Err(ContractError::Invalid(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn opaque_evidence_names_the_differing_properties() {
    let base = doc(vec![(ITEMS, "a", item("A", 0.0))]);
    let mut linked = item("A", 0.0);
    linked.relations.insert(
        "link".into(),
        Some(NodeAddress::document_node(ITEMS, "ghost")),
    );
    let target = doc(vec![(ITEMS, "a", linked)]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert_eq!(plan.opaque.len(), 1, "a dangling relation cannot be set");
    let change = plan.opaque[0]
        .evidence
        .items
        .iter()
        .find(|i| i.field == "change")
        .and_then(|i| i.after.clone())
        .unwrap();
    assert_eq!(change, json!("self Item relations: link"));
}

#[tokio::test]
async fn declared_types_are_bound_to_the_observed_nodes() {
    let mut parent = item("A", 0.0);
    parent.items.insert("x".into(), item("A", 1.0));
    let base = doc(vec![(ITEMS, "a", parent)]);
    let adapter = adapter_with(&base, &base);
    let base_state = state_of(&base).digest().unwrap();
    let child = NodeAddress::document_node(ITEMS, "a").child([
        PathSegment::Field("items".into()),
        PathSegment::Member("x".into()),
    ]);
    // `Layer.weight` is a valid operation in isolation; the node is an `Item`.
    let mislabeled = EffectOp::SetValue {
        node: child,
        node_type: LAYER.into(),
        property: "weight".into(),
        value: json!(1),
    };
    mislabeled.validate(&reference_schema()).unwrap();
    let refused = apply_ops(
        &adapter,
        WORK,
        TARGET,
        &[mislabeled],
        &base_state,
        &base_state,
    )
    .await;
    match refused {
        Err(ContractError::Invalid(message)) => assert!(message.contains("not the declared")),
        other => panic!("expected Invalid, got {other:?}"),
    }
    assert_eq!(adapter.saves().unwrap(), 0);

    let ghost = EffectOp::SetValue {
        node: NodeAddress::document_node(ITEMS, "ghost"),
        node_type: ITEM.into(),
        property: "value".into(),
        value: json!(1.0),
    };
    let unbound = apply_ops(&adapter, WORK, TARGET, &[ghost], &base_state, &base_state).await;
    assert!(
        matches!(unbound, Err(ContractError::Invalid(_))),
        "{unbound:?}"
    );
}
