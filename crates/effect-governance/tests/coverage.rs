//! Coverage and conformance over the reference adapter (a fixture, not a real app).

use semwright_effect_governance::reference::*;
use semwright_effect_governance::*;
use serde_json::json;

const DOC: &str = "conformance.doc";

fn fixture() -> ToyDocument {
    let mut owner = ToyNode::item("A");
    owner.items.insert("child".into(), ToyNode::item("B"));
    owner.layers.push(ToyNode::layer());
    let mut document = ToyDocument::default();
    document.insert(ITEMS, "owner", owner);
    document
}

fn status(coverage: &ApiCoverage, id: &str) -> VerificationStatus {
    coverage
        .entries
        .iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("{id} missing"))
        .status
}

#[test]
fn static_coverage_counts_every_class_and_constructor() {
    let coverage = ApiCoverage::from_schema(&reference_schema()).unwrap();
    assert_eq!(coverage.format, API_COVERAGE_FORMAT);
    let t = &coverage.totals;
    assert_eq!(t.types, 2);
    assert_eq!(t.properties[&PropertyClass::Managed], 4);
    assert_eq!(t.properties[&PropertyClass::Relation], 1);
    assert_eq!(t.properties[&PropertyClass::Bulk], 1);
    assert_eq!(t.properties[&PropertyClass::Sensitive], 1);
    assert_eq!(t.collections_with_constructor, 2);
    assert_eq!(t.constructors, 3);
    assert_eq!(t.verified, 0);
    assert_eq!(t.unverified, 4 + 3);
    assert_eq!(
        status(&coverage, "Item.secret"),
        VerificationStatus::NotApplicable
    );
    assert_eq!(
        status(&coverage, "items:new"),
        VerificationStatus::Unverified
    );
    let bytes = serde_json::to_vec(&coverage).unwrap();
    assert_eq!(strict_decode::<ApiCoverage>(&bytes).unwrap(), coverage);
}

#[test]
fn surface_changes_show_widened_authority_against_a_golden() {
    let golden = ApiCoverage::from_schema(&reference_schema()).unwrap();
    assert!(golden.surface_changes(&golden).is_empty());
    let mut widened = reference_schema();
    widened.types[0].properties[5].class = PropertyClass::Managed;
    let now = ApiCoverage::from_schema(&widened).unwrap();
    let changes = now.surface_changes(&golden);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].id, "Item.secret");
    assert_eq!(
        changes[0].after,
        Some((CoverageSubject::Property, Some(PropertyClass::Managed)))
    );
}

#[tokio::test]
async fn conformance_verifies_every_typed_entry_of_a_sound_adapter() {
    let adapter = ReferenceAdapter::new();
    adapter.insert(DOC, fixture()).unwrap();
    let coverage = run_conformance(&adapter, DOC).await.unwrap();
    let failed: Vec<_> = coverage
        .entries
        .iter()
        .filter(|e| {
            e.status != VerificationStatus::Verified
                && e.status != VerificationStatus::NotApplicable
        })
        .collect();
    assert!(failed.is_empty(), "{failed:#?}");
    assert_eq!(coverage.totals.verified, 7);
    assert_eq!(coverage.totals.failed, 0);
}

#[tokio::test]
async fn conformance_catches_a_managed_property_that_does_not_persist() {
    let adapter = ReferenceAdapter::with_unpersisted("label");
    adapter.insert(DOC, fixture()).unwrap();
    let coverage = run_conformance(&adapter, DOC).await.unwrap();
    assert_eq!(status(&coverage, "Item.label"), VerificationStatus::Failed);
    assert_eq!(
        status(&coverage, "Item.value"),
        VerificationStatus::Verified
    );
    assert_eq!(coverage.totals.failed, 1);
    let reason = coverage
        .entries
        .iter()
        .find(|e| e.id == "Item.label")
        .and_then(|e| e.reason.clone())
        .unwrap();
    assert!(reason.contains("conformance"), "{reason}");
}

#[tokio::test]
async fn missing_instances_stay_unverified_instead_of_passing() {
    let adapter = ReferenceAdapter::new();
    adapter.insert(DOC, ToyDocument::default()).unwrap();
    let coverage = run_conformance(&adapter, DOC).await.unwrap();
    assert_eq!(
        status(&coverage, "Layer.weight"),
        VerificationStatus::Unverified
    );
    assert_eq!(
        status(&coverage, "Item.items:new"),
        VerificationStatus::Unverified
    );
    assert_eq!(status(&coverage, "items:new"), VerificationStatus::Verified);
}

#[tokio::test]
async fn opaque_records_name_type_aspects_and_sensitivity() {
    let adapter = ReferenceAdapter::new();
    let base = fixture();
    let mut target = base.clone();
    if let Some(owner) = target.roots.get_mut(ITEMS).and_then(|r| r.get_mut("owner")) {
        owner.blob = "sculpted".into();
        owner.values.insert("value".into(), json!(12.5));
    }
    adapter.insert("base", base).unwrap();
    adapter.insert("target", target).unwrap();
    let plan = plan(&adapter, "base", "target").await.unwrap();
    let records = plan.opaque_records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].app, APP_ID);
    assert_eq!(records[0].node_type, ITEM);
    assert_eq!(records[0].aspects, vec![ChangeAspect::Opaque]);
    assert!(records[0].sensitive);
}

#[test]
fn standard_effect_commands_are_namespaced() {
    assert_eq!(
        effect_command("driver.blender", "coverage"),
        "driver.blender.effect.coverage"
    );
    assert!(EFFECT_CAPABILITY_TAGS.contains(&"effect:coverage"));
}
