//! Disposable store fixtures for cross-version compatibility checks.
#[cfg(feature = "store")]
fn main() {
    use semwright_project_graph::{
        Asset, DurableLocator, GraphStore, LogicalAssetId, ProbeOutcome, ProjectAccess, ProjectId,
        RegistrationKeyRecord, RegistrationObservation,
        composition::{Digest, Owner, PrincipalBinding},
    };
    use std::{path::PathBuf, sync::atomic::AtomicBool};

    let root = std::fs::canonicalize(PathBuf::from(std::env::args_os().nth(1).unwrap())).unwrap();
    let project = ProjectId::parse("prj_11111111111111111111111111111111".into()).unwrap();
    let principal = PrincipalBinding::Named("compatibility-fixture-owner".into());
    let access = ProjectAccess::authorized(
        Owner {
            session: "compatibility-fixture-session".into(),
            principal: principal.clone(),
        },
        project.clone(),
        None,
        true,
        Digest::of_bytes(b"fixture grants"),
    )
    .unwrap();

    drop(GraphStore::open(&root.join("v1"), project.clone(), principal.clone(), false).unwrap());
    drop(
        GraphStore::open(
            &root.join("race"),
            project.clone(),
            principal.clone(),
            false,
        )
        .unwrap(),
    );
    let mut store = GraphStore::open(&root.join("v2"), project, principal, false).unwrap();
    let asset = Asset {
        id: LogicalAssetId::parse("asset_11111111111111111111111111111111".into()).unwrap(),
        resource_type: "fixture".into(),
        label: "fixture".into(),
        locator: Some(DurableLocator::ScopedFile {
            root: "fixture".into(),
            relative_path: "missing.bin".into(),
        }),
    };
    let record = RegistrationKeyRecord {
        version: 1,
        key_digest: Digest::of_bytes(b"fixture key"),
        request_digest: Digest::of_bytes(b"fixture request"),
        asset: asset.id.clone(),
        binding_generation: 1,
        observation: RegistrationObservation::NotObserved {
            reason: "not_found".into(),
            limit_bytes: 4_194_304,
        },
    };
    store
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            graph.register(&access, asset.clone())?;
            graph.record_probe(&access, &asset.id, ProbeOutcome::ConclusiveNotFound)?;
            graph.record_registration_key(&access, record.clone())
        })
        .unwrap();
    println!("Created independent v1, v2 and race store fixtures");
}

#[cfg(not(feature = "store"))]
fn main() {
    eprintln!("This fixture requires the store feature");
    std::process::exit(2);
}
