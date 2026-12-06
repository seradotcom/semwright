//! Independent-process fixture for keyed GraphStore contention.
#[cfg(feature = "store")]
fn main() {
    use semwright_project_graph::{
        Asset, DurableLocator, GraphError, GraphStore, KeyedTransactionError, LogicalAssetId,
        ProbeOutcome, ProjectAccess, ProjectId, RegistrationKeyRecord, RegistrationObservation,
        composition::{Digest, Owner, PrincipalBinding},
    };
    use std::{io::Write, path::PathBuf, sync::atomic::AtomicBool};

    let directory = PathBuf::from(std::env::args_os().nth(1).unwrap());
    let project = ProjectId::parse("prj_11111111111111111111111111111111".into()).unwrap();
    let principal = PrincipalBinding::Named("compatibility-fixture-owner".into());
    let access = ProjectAccess::authorized(
        Owner {
            session: format!("fixture-process-{}", std::process::id()),
            principal: principal.clone(),
        },
        project.clone(),
        None,
        true,
        Digest::of_bytes(b"fixture grants"),
    )
    .unwrap();
    let mut store = GraphStore::open(&directory, project, principal, false).unwrap();
    println!("READY");
    std::io::stdout().flush().unwrap();
    let mut signal = String::new();
    std::io::stdin().read_line(&mut signal).unwrap();
    assert_eq!(signal.trim(), "go");

    let key = Digest::of_bytes(b"same fixture operation");
    let request = Digest::of_bytes(b"same fixture arguments");
    let result = store.transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
        let scope = graph.file_scope(&access, "fixture")?;
        if let Some(record) = graph.registration_key(&scope, &key)? {
            if record.request_digest != request {
                return Err(GraphError::Conflict);
            }
            return Ok(("ALREADY_APPLIED", record.asset));
        }
        graph.ensure_registration_key_capacity(&access)?;
        let asset = Asset {
            id: LogicalAssetId::new(),
            resource_type: "fixture".into(),
            label: "fixture".into(),
            locator: Some(DurableLocator::ScopedFile {
                root: "fixture".into(),
                relative_path: "missing.bin".into(),
            }),
        };
        graph.register(&access, asset.clone())?;
        graph.record_probe(&access, &asset.id, ProbeOutcome::ConclusiveNotFound)?;
        graph.record_registration_key(
            &access,
            RegistrationKeyRecord {
                version: 1,
                key_digest: key.clone(),
                request_digest: request.clone(),
                asset: asset.id.clone(),
                binding_generation: 1,
                observation: RegistrationObservation::NotObserved {
                    reason: "not_found".into(),
                    limit_bytes: 4_194_304,
                },
            },
        )?;
        Ok(("CREATED", asset.id))
    });
    match result {
        Ok((status, id)) => println!("{status} {}", id.as_str()),
        Err(KeyedTransactionError::StaleSnapshot)
        | Err(KeyedTransactionError::Graph(GraphError::Conflict)) => println!("CONFLICT"),
        Err(error) => panic!("Unexpected keyed transaction result: {error:?}"),
    }
}

#[cfg(not(feature = "store"))]
fn main() {
    eprintln!("This fixture requires the store feature");
    std::process::exit(2);
}
