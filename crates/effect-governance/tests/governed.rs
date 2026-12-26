//! The governed wire commands over the in-memory reference adapter (a fixture, not a real
//! app): what a driver's `effect.plan` reports and what its `effect.apply` does with it.

use semwright_effect_governance::governed::*;
use semwright_effect_governance::reference::*;
use semwright_effect_governance::*;
use serde_json::{Value, json};

const BASE: &str = "frozen/plan-base.doc";
const TARGET: &str = "frozen/plan-target.doc";
const REAL: &str = "work/scene.doc";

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

fn adapter_with(base: &ToyDocument, target: &ToyDocument) -> ReferenceAdapter {
    let adapter = ReferenceAdapter::new();
    adapter.insert(BASE, base.clone()).unwrap();
    adapter.insert(TARGET, target.clone()).unwrap();
    adapter.insert(REAL, base.clone()).unwrap();
    adapter
}

/// The report crosses the broker as JSON, and the broker sends `typed` and the two states
/// back as the apply arguments.
fn apply_input(report: &GovernedPlanReport) -> GovernedApplyInput {
    let wire = serde_json::to_value(report).unwrap();
    serde_json::from_value(json!({
        "path": REAL,
        "typed": wire["typed"],
        "expected_base": wire["base_state"],
        "expected_state": wire["replay_state"],
    }))
    .unwrap()
}

/// The bounds `governed.propose` declares for what it passes on from the report.
fn fits_governed_propose(wire: &Value) {
    for list in ["typed", "opaque"] {
        let entries = wire[list].as_array().unwrap();
        assert!(entries.len() <= 1024);
        for entry in entries {
            assert!(entry.as_object().unwrap().len() <= 16, "{entry}");
        }
    }
    assert!(wire["rounds"].as_u64().unwrap() <= 16);
    assert!(wire["fully_typed"].is_boolean());
    for state in ["base_state", "replay_state"] {
        assert_eq!(wire[state].as_str().unwrap().len(), 64);
    }
}

#[tokio::test]
async fn a_typed_plan_crosses_the_broker_and_applies_to_the_real_document() {
    let base = doc(vec![(ITEMS, "keep", item("A", 0.0))]);
    let mut changed = item("B", 50.0);
    changed.layers = vec![ToyNode::layer()];
    let target = doc(vec![
        (ITEMS, "keep", item("A", 2.5)),
        (ITEMS, "new", changed),
    ]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    let report = plan_report(&plan, BASE, TARGET, vec!["undo history".into()]).unwrap();
    let wire = serde_json::to_value(&report).unwrap();
    fits_governed_propose(&wire);
    assert!(report.fully_typed, "{:?}", report.opaque);
    assert!(report.opaque.is_empty());
    assert_eq!(report.replay_state, report.target_state);
    assert_eq!(wire["not_observed"], json!(["undo history"]));

    let applied = apply_typed(&adapter, &apply_input(&report)).await.unwrap();
    assert!(applied.verified && applied.persisted, "{applied:?}");
    assert_eq!(applied.applied, report.typed.len());
    assert_eq!(applied.observed_state, report.target_state);
    assert_eq!(adapter.document(REAL).unwrap().unwrap(), target);
    let output = serde_json::to_value(&applied).unwrap();
    assert!(output.get("changed_on_save").is_none());
}

#[tokio::test]
async fn bulk_and_untyped_changes_are_opaque_and_typed_apply_leaves_them_out() {
    let base = doc(vec![
        (ITEMS, "mesh", item("A", 0.0)),
        (ITEMS, "sculpt", item("A", 0.0)),
    ]);
    let mut unwrapped = item("A", 0.0);
    unwrapped.bulk.insert(
        "points".into(),
        BulkPayload {
            dtype: BulkDtype::Float32,
            shape: vec![3, 2],
            bytes: vec![7; 24],
        },
    );
    unwrapped.values.insert("label".into(), json!("unwrapped"));
    let mut sculpted = item("A", 0.0);
    sculpted.blob = "sculpted".into();
    let target = doc(vec![
        (ITEMS, "mesh", unwrapped),
        (ITEMS, "sculpt", sculpted),
    ]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    assert_eq!(plan.bulk.len(), 1);
    let report = plan_report(&plan, BASE, TARGET, Vec::new()).unwrap();
    let wire = serde_json::to_value(&report).unwrap();
    fits_governed_propose(&wire);
    assert!(!report.fully_typed);
    let kinds: Vec<&str> = report
        .opaque
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(kinds, ["write_bulk", "adopt_subtree"]);
    assert_eq!(
        wire["opaque"][0]["id"],
        json!({"root": ITEMS, "key": "mesh"})
    );
    assert_eq!(
        wire["opaque"][1]["id"],
        json!({"root": ITEMS, "key": "sculpt"})
    );
    assert_eq!(report.replay_state, plan.typed_state);
    assert_ne!(report.replay_state, report.target_state);

    // The owner applies with typed_only: the label is set, the channel and the blob are not.
    let applied = apply_typed(&adapter, &apply_input(&report)).await.unwrap();
    assert!(applied.verified && applied.persisted, "{applied:?}");
    let saved = adapter.document(REAL).unwrap().unwrap();
    assert_eq!(
        saved.roots[ITEMS]["mesh"].values["label"],
        json!("unwrapped")
    );
    assert!(saved.roots[ITEMS]["mesh"].bulk.is_empty());
    assert_eq!(saved.roots[ITEMS]["sculpt"].blob, "");
}

#[tokio::test]
async fn a_real_document_that_changed_since_the_plan_is_not_touched() {
    let base = doc(vec![(ITEMS, "keep", item("A", 0.0))]);
    let target = doc(vec![(ITEMS, "keep", item("A", 2.5))]);
    let adapter = adapter_with(&base, &target);
    let plan = plan(&adapter, BASE, TARGET).await.unwrap();
    let report = plan_report(&plan, BASE, TARGET, Vec::new()).unwrap();
    let edited = doc(vec![(ITEMS, "keep", item("A", 9.0))]);
    adapter.insert(REAL, edited.clone()).unwrap();
    let saves = adapter.saves().unwrap();
    assert!(apply_typed(&adapter, &apply_input(&report)).await.is_err());
    assert_eq!(adapter.saves().unwrap(), saves);
    assert_eq!(adapter.document(REAL).unwrap().unwrap(), edited);
}

#[tokio::test]
async fn an_apply_that_would_copy_from_the_target_is_refused() {
    let base = doc(vec![(ITEMS, "keep", item("A", 0.0))]);
    let adapter = adapter_with(&base, &base);
    let state = document_state(&reference_schema(), &base)
        .unwrap()
        .digest()
        .unwrap();
    let input = GovernedApplyInput {
        path: REAL.into(),
        typed: vec![EffectOp::AdoptDocument {
            sha256: state.clone(),
        }],
        expected_base: state.clone(),
        expected_state: state,
    };
    assert!(apply_typed(&adapter, &input).await.is_err());
    let empty = GovernedApplyInput {
        typed: Vec::new(),
        ..input
    };
    assert!(apply_typed(&adapter, &empty).await.is_err());
    assert_eq!(adapter.saves().unwrap(), 0);
}
