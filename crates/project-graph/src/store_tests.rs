use super::*;
use composition::Owner;
use std::sync::atomic::AtomicBool;
fn fixture() -> (tempfile::TempDir, PathBuf, ProjectId, ProjectAccess) {
    let temp = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(temp.path()).unwrap().join("graph");
    let project = ProjectId::new();
    let owner = Owner {
        session: "store-test".into(),
        principal: PrincipalBinding::Named("store-owner".into()),
    };
    let access = ProjectAccess::authorized(
        owner,
        project.clone(),
        None,
        true,
        Digest::of_bytes(b"grants"),
    )
    .unwrap();
    (temp, path, project, access)
}
fn item(label: &str) -> Asset {
    Asset {
        id: LogicalAssetId::new(),
        resource_type: "file".into(),
        label: label.into(),
        locator: Some(DurableLocator::ScopedFile {
            root: "workspace".into(),
            relative_path: "asset.bin".into(),
        }),
    }
}
fn open(path: &Path, project: &ProjectId, access: &ProjectAccess) -> GraphStore {
    GraphStore::open(path, project.clone(), access.owner.principal.clone(), false).unwrap()
}

fn key_record(asset: &Asset, key: &[u8]) -> RegistrationKeyRecord {
    RegistrationKeyRecord {
        version: 1,
        key_digest: Digest::of_bytes(key),
        request_digest: Digest::of_bytes(b"request"),
        asset: asset.id.clone(),
        binding_generation: 1,
        observation: RegistrationObservation::NotObserved {
            reason: "not_found".into(),
            limit_bytes: 4_194_304,
        },
    }
}

fn register_keyed_fixture(
    graph: &mut ProjectGraph,
    access: &ProjectAccess,
    asset: &Asset,
    record: &RegistrationKeyRecord,
) -> Result<()> {
    graph.register(access, asset.clone())?;
    graph.record_probe(access, &asset.id, ProbeOutcome::ConclusiveNotFound)?;
    graph.record_registration_key(access, record.clone())
}

#[test]
fn keyed_registration_and_store_upgrade_are_atomic_at_fault_boundaries() {
    for boundary in [
        Boundary::BeforeJournal,
        Boundary::AfterJournal,
        Boundary::AfterIndexes,
        Boundary::BeforeCommit,
        Boundary::AfterCommit,
    ] {
        let (_tmp, path, project, access) = fixture();
        let mut store = open(&path, &project, &access);
        let legacy = item("legacy");
        store
            .transact(&access, |graph| graph.register(&access, legacy.clone()))
            .unwrap();
        let legacy_digest: String = store
            .connection
            .query_row("SELECT digest FROM journal WHERE sequence=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        let asset = item("keyed");
        let record = key_record(&asset, b"operation");
        let header: Vec<u8> = store
            .connection
            .query_row("SELECT payload FROM header WHERE id=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        let result = store.transact_keyed_inner(
            &access,
            true,
            |graph| register_keyed_fixture(graph, &access, &asset, &record),
            Some(boundary),
            None,
        );
        assert!(result.is_err(), "fault boundary must fail");
        if boundary == Boundary::AfterCommit {
            assert!(matches!(
                result,
                Err(KeyedTransactionError::CommitUncertain)
            ));
        }
        drop(store);
        let reopened = open(&path, &project, &access);
        let current_header: Vec<u8> = reopened
            .connection
            .query_row("SELECT payload FROM header WHERE id=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(current_header, header);
        let reopened_digest: String = reopened
            .connection
            .query_row("SELECT digest FROM journal WHERE sequence=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(reopened_digest, legacy_digest);
        assert!(reopened.graph().unwrap().assets.contains_key(&legacy.id));
        let committed = boundary == Boundary::AfterCommit;
        let version: u32 = reopened
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(
            version,
            if committed {
                STORE_FORMAT_V2
            } else {
                STORE_FORMAT_V1
            }
        );
        assert_eq!(
            reopened.graph().unwrap().assets.contains_key(&asset.id),
            committed
        );
        assert_eq!(
            reopened
                .graph()
                .unwrap()
                .registration_key(&access, &record.key_digest)
                .unwrap()
                .is_some(),
            committed
        );
    }
}

#[test]
fn keyed_replay_checks_durable_head_before_executing_closure() {
    let (_tmp, path, project, access) = fixture();
    let mut first = open(&path, &project, &access);
    let mut stale = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    first
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            register_keyed_fixture(graph, &access, &asset, &record)
        })
        .unwrap();
    let entered = std::cell::Cell::new(false);
    let result = stale.transact_keyed(&access, true, &AtomicBool::new(false), |_| {
        entered.set(true);
        Ok(())
    });
    assert!(matches!(result, Err(KeyedTransactionError::StaleSnapshot)));
    assert!(
        !entered.get(),
        "stale view must not reach lookup or observation"
    );
}

#[test]
fn keyed_cancellation_observed_before_commit_rolls_back_registration_and_upgrade() {
    struct CancelAtCommit(std::cell::Cell<u32>);
    impl CancellationCheck for CancelAtCommit {
        fn cancelled(&self) -> bool {
            let previous = self.0.get();
            self.0.set(previous + 1);
            previous >= 2
        }
    }

    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    let cancellation = CancelAtCommit(std::cell::Cell::new(0));
    let result = store.transact_keyed(&access, true, &cancellation, |graph| {
        register_keyed_fixture(graph, &access, &asset, &record)
    });
    assert!(
        matches!(
            result,
            Err(KeyedTransactionError::Graph(GraphError::Cancelled))
        ),
        "{result:?}"
    );
    drop(store);
    let reopened = open(&path, &project, &access);
    let version: u32 = reopened
        .connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, STORE_FORMAT_V1);
    assert!(!reopened.graph().unwrap().assets.contains_key(&asset.id));
    assert!(
        reopened
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_none()
    );
}

#[test]
fn keyed_cancellation_after_lock_does_not_enter_registration_closure() {
    struct CancelAfterInitialCheck(std::cell::Cell<u32>);
    impl CancellationCheck for CancelAfterInitialCheck {
        fn cancelled(&self) -> bool {
            let previous = self.0.get();
            self.0.set(previous + 1);
            previous >= 1
        }
    }

    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    let cancellation = CancelAfterInitialCheck(std::cell::Cell::new(0));
    let entered = std::cell::Cell::new(false);
    let result = store.transact_keyed(&access, true, &cancellation, |graph| {
        entered.set(true);
        register_keyed_fixture(graph, &access, &asset, &record)
    });
    assert!(
        matches!(
            result,
            Err(KeyedTransactionError::Graph(GraphError::Cancelled))
        ),
        "{result:?}"
    );
    assert!(!entered.get(), "cancelled call must not observe or create");
    drop(store);
    let reopened = open(&path, &project, &access);
    assert!(!reopened.graph().unwrap().assets.contains_key(&asset.id));
    assert!(
        reopened
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_none()
    );
}

#[test]
fn concurrent_keyed_writers_enter_only_one_registration_closure() {
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    let (_temp, path, project, access) = fixture();
    let first = open(&path, &project, &access);
    let second = open(&path, &project, &access);
    let first_asset = item("first");
    let second_asset = item("second");
    let first_record = key_record(&first_asset, b"same-operation");
    let second_record = key_record(&second_asset, b"same-operation");
    let barrier = Arc::new(Barrier::new(3));
    let entered = Arc::new(AtomicUsize::new(0));
    let spawn = |mut store: GraphStore, asset: Asset, record: RegistrationKeyRecord| {
        let barrier = barrier.clone();
        let entered = entered.clone();
        let access = access.clone();
        std::thread::spawn(move || {
            barrier.wait();
            store.transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
                entered.fetch_add(1, Ordering::SeqCst);
                register_keyed_fixture(graph, &access, &asset, &record)
            })
        })
    };
    let one = spawn(first, first_asset, first_record.clone());
    let two = spawn(second, second_asset, second_record);
    barrier.wait();
    let outcomes = [one.join().unwrap(), two.join().unwrap()];
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(outcomes.iter().any(|result| matches!(
        result,
        Err(KeyedTransactionError::StaleSnapshot)
            | Err(KeyedTransactionError::Graph(GraphError::Conflict))
    )));
    assert_eq!(entered.load(Ordering::SeqCst), 1);
    let reopened = open(&path, &project, &access);
    assert_eq!(reopened.graph().unwrap().assets.len(), 1);
    assert!(
        reopened
            .graph()
            .unwrap()
            .registration_key(&access, &first_record.key_digest)
            .unwrap()
            .is_some()
    );
}

#[test]
fn keyed_records_survive_backup_and_restore() {
    let (temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    store
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            register_keyed_fixture(graph, &access, &asset, &record)
        })
        .unwrap();
    let backup = store.backup(&access).unwrap();
    let destination = std::fs::canonicalize(temp.path())
        .unwrap()
        .join("keyed-restore");
    let restored =
        GraphStore::restore(&path, &destination, access.owner.principal.clone(), &backup).unwrap();
    let found = restored
        .graph()
        .unwrap()
        .registration_key(&access, &record.key_digest)
        .unwrap()
        .unwrap();
    assert_eq!(found, record);
}

#[test]
fn backup_from_before_registration_does_not_prove_later_key_was_applied() {
    let (temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let before = store.backup(&access).unwrap();
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    store
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            register_keyed_fixture(graph, &access, &asset, &record)
        })
        .unwrap();
    let destination = std::fs::canonicalize(temp.path())
        .unwrap()
        .join("older-restore");
    let restored =
        GraphStore::restore(&path, &destination, access.owner.principal.clone(), &before).unwrap();
    assert!(
        restored
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_some()
    );
}

#[test]
fn collected_asset_does_not_erase_its_registration_key_on_reopen() {
    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    store
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            register_keyed_fixture(graph, &access, &asset, &record)
        })
        .unwrap();
    store
        .transact(&access, |graph| graph.tombstone(&access, &asset.id))
        .unwrap();
    store
        .transact(&access, |graph| {
            graph.collect_garbage(&access, vec![asset.id.clone()])
        })
        .unwrap();
    drop(store);

    let reopened = open(&path, &project, &access);
    assert!(!reopened.graph().unwrap().assets.contains_key(&asset.id));
    assert!(
        reopened
            .graph()
            .unwrap()
            .registration_keys
            .contains_key(&record.key_digest)
    );
    assert!(matches!(
        reopened
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest),
        Err(GraphError::Denied)
    ));
}

#[test]
fn full_registration_key_index_rejects_new_entries_but_keeps_existing_lookup() {
    let (_temp, _path, project, access) = fixture();
    let mut graph = ProjectGraph::new(project, access.owner.principal.clone()).unwrap();
    let asset = item("keyed");
    graph.register(&access, asset.clone()).unwrap();
    let mut record = key_record(&asset, b"operation");
    for index in 0..MAX_RESOURCES {
        record.key_digest = Digest::of_bytes(&(index as u64).to_be_bytes());
        graph
            .registration_keys
            .insert(record.key_digest.clone(), record.clone());
    }
    assert!(matches!(
        graph.ensure_registration_key_capacity(&access),
        Err(GraphError::Limit(_))
    ));
    assert!(
        graph
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_some()
    );
    assert_eq!(graph.registration_keys.len(), MAX_RESOURCES);
}

#[test]
fn ordinary_transaction_cannot_persist_a_registration_key() {
    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    let result = store.transact(&access, |graph| {
        register_keyed_fixture(graph, &access, &asset, &record)
    });
    assert!(matches!(result, Err(GraphError::Invalid(_))));
    drop(store);
    let reopened = open(&path, &project, &access);
    assert!(!reopened.graph().unwrap().assets.contains_key(&asset.id));
    assert!(
        reopened
            .graph()
            .unwrap()
            .registration_key(&access, &record.key_digest)
            .unwrap()
            .is_none()
    );
}

#[test]
fn keyed_registration_rejects_reason_that_disagrees_with_probe() {
    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    let result = store.transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
        graph.register(&access, asset.clone())?;
        graph.record_probe(&access, &asset.id, ProbeOutcome::Denied)?;
        graph.record_registration_key(&access, record)
    });
    assert!(matches!(
        result,
        Err(KeyedTransactionError::Graph(GraphError::Conflict))
    ));
    drop(store);
    let reopened = open(&path, &project, &access);
    assert!(!reopened.graph().unwrap().assets.contains_key(&asset.id));
}

#[test]
fn v1_store_rejects_a_version_2_registration_key_event() {
    let (_temp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("keyed");
    let record = key_record(&asset, b"operation");
    store
        .transact_keyed(&access, true, &AtomicBool::new(false), |graph| {
            register_keyed_fixture(graph, &access, &asset, &record)
        })
        .unwrap();
    store
        .connection
        .pragma_update(None, "user_version", STORE_FORMAT_V1)
        .unwrap();
    drop(store);
    assert!(GraphStore::open(&path, project, access.owner.principal.clone(), false).is_err());
}
#[test]
fn reopen_preserves_history_and_does_not_reuse_observation_epoch() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let a = item("source");
    store
        .transact(&access, |g| g.register(&access, a.clone()))
        .unwrap();
    let epoch = store.graph().unwrap().epoch.clone();
    drop(store);
    let reopened = open(&path, &project, &access);
    let view = reopened.graph().unwrap().inspect(&access, &a.id).unwrap();
    assert_eq!(view.asset.label, "source");
    assert_eq!(view.knowledge.label(), "UNKNOWN");
    assert_ne!(epoch, reopened.graph().unwrap().epoch);
    assert_eq!(reopened.recovery_report().journal_records, 1);
}
#[test]
fn every_transaction_fault_boundary_is_atomic_on_reopen() {
    for boundary in [
        Boundary::BeforeJournal,
        Boundary::AfterJournal,
        Boundary::AfterIndexes,
        Boundary::BeforeCommit,
        Boundary::AfterCommit,
    ] {
        let (_tmp, path, project, access) = fixture();
        let mut store = open(&path, &project, &access);
        let a = item("source");
        assert!(
            store
                .transact_inner(&access, |g| g.register(&access, a.clone()), Some(boundary))
                .is_err()
        );
        if boundary == Boundary::AfterCommit {
            assert!(store.graph().is_err());
        } else {
            assert_eq!(store.graph().unwrap().sequence, 0);
        }
        drop(store);
        let reopened = open(&path, &project, &access);
        assert_eq!(
            reopened.graph().unwrap().assets.len(),
            usize::from(boundary == Boundary::AfterCommit)
        );
    }
}
#[test]
fn second_writer_cannot_commit_against_a_stale_snapshot() {
    let (_tmp, path, project, access) = fixture();
    let mut first = open(&path, &project, &access);
    let mut stale = open(&path, &project, &access);
    first
        .transact(&access, |g| g.register(&access, item("first")))
        .unwrap();
    assert!(matches!(
        stale.transact(&access, |g| g.register(&access, item("stale"))),
        Err(GraphError::Conflict)
    ));
    assert_eq!(stale.graph().unwrap().sequence, 0);
}
#[test]
fn corrupt_indexes_require_explicit_rebuild_and_canonical_log_is_untouched() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let a = item("source");
    store
        .transact(&access, |g| g.register(&access, a.clone()))
        .unwrap();
    let journal: String = store
        .connection
        .query_row("SELECT digest FROM journal WHERE sequence=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    store
        .connection
        .execute("UPDATE assets SET digest='corrupt'", [])
        .unwrap();
    drop(store);
    assert!(
        GraphStore::open(
            &path,
            project.clone(),
            access.owner.principal.clone(),
            false
        )
        .is_err()
    );
    let repaired = GraphStore::open(&path, project, access.owner.principal.clone(), true).unwrap();
    assert!(repaired.recovery_report().indexes_rebuilt);
    let retained: String = repaired
        .connection
        .query_row("SELECT digest FROM journal WHERE sequence=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(journal, retained);
}
#[test]
fn corrupted_canonical_payload_is_preserved_and_not_repaired_as_an_index() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    store
        .transact(&access, |g| g.register(&access, item("source")))
        .unwrap();
    store
        .connection
        .execute("UPDATE journal SET payload=x'7b7d'", [])
        .unwrap();
    drop(store);
    assert!(GraphStore::open(&path, project, access.owner.principal.clone(), true).is_err());
    let db = Connection::open(path.join("project.sqlite3")).unwrap();
    let payload: Vec<u8> = db
        .query_row("SELECT payload FROM journal", [], |r| r.get(0))
        .unwrap();
    assert_eq!(payload, b"{}");
}
#[test]
fn backup_verifies_hash_owner_version_and_preserves_live_history() {
    let (tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let a = item("before");
    store
        .transact(&access, |g| g.register(&access, a.clone()))
        .unwrap();
    let backup = store.backup(&access).unwrap();
    store
        .transact(&access, |g| g.rename(&access, &a.id, "after".into()))
        .unwrap();
    let destination = std::fs::canonicalize(tmp.path()).unwrap().join("restore");
    let restored =
        GraphStore::restore(&path, &destination, access.owner.principal.clone(), &backup).unwrap();
    assert_eq!(
        restored
            .graph()
            .unwrap()
            .inspect(&access, &a.id)
            .unwrap()
            .asset
            .label,
        "before"
    );
    assert_eq!(
        store
            .graph()
            .unwrap()
            .inspect(&access, &a.id)
            .unwrap()
            .asset
            .label,
        "after"
    );
    assert!(
        GraphStore::restore(&path, &destination, access.owner.principal.clone(), &backup).is_err()
    );
    let mut bad = backup;
    bad.sha256 = Digest::of_bytes(b"bad");
    assert!(
        GraphStore::restore(
            &path,
            &tmp.path().join("bad"),
            access.owner.principal.clone(),
            &bad
        )
        .is_err()
    );
}
#[test]
fn other_owner_and_future_schema_are_not_silently_migrated() {
    let (_tmp, path, project, access) = fixture();
    let store = open(&path, &project, &access);
    assert!(
        GraphStore::open(
            &path,
            project.clone(),
            PrincipalBinding::Named("different".into()),
            false
        )
        .is_err()
    );
    store
        .connection
        .execute_batch("PRAGMA user_version=999;")
        .unwrap();
    drop(store);
    assert!(GraphStore::open(&path, project, access.owner.principal.clone(), true).is_err());
}

#[test]
fn partial_project_access_cannot_export_full_private_backup() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let a = item("visible");
    store
        .transact(&access, |g| g.register(&access, a.clone()))
        .unwrap();
    let subset = ProjectAccess::authorized(
        access.owner.clone(),
        project,
        Some([a.id].into()),
        true,
        access.grants.clone(),
    )
    .unwrap();
    assert!(matches!(store.backup(&subset), Err(GraphError::Denied)));
    assert!(!path.join("backup.sqlite3").exists());
}

#[test]
fn external_applying_intent_reopens_unknown_and_cannot_be_redispatched() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let output = item("external-output");
    store
        .transact(&access, |g| g.register(&access, output.clone()))
        .unwrap();
    let intent = ExternalIntent {
        version: SCHEMA_VERSION,
        id: ExternalIntentId::new(),
        project: project.clone(),
        owner: access.owner.clone(),
        request_id: "external-request".into(),
        operation: OperationIdentity {
            capability: "fixture.external".into(),
            descriptor: Digest::of_bytes(b"descriptor"),
            runtime: Digest::of_bytes(b"runtime"),
            plan: Digest::of_bytes(b"plan"),
            parameters: Digest::of_bytes(b"parameters"),
            recipe: None,
        },
        affected: vec![output.id.clone()],
        prepared_unix_ms: 1,
        observation_epoch: store.graph().unwrap().observation_epoch().into(),
        status: composition::ExecutionStatus::Prepared,
        receipt: None,
    };
    let intent_id = intent.id.clone();
    store
        .transact(&access, |g| g.prepare_external_intent(&access, intent))
        .unwrap();
    store
        .transact(&access, |g| {
            g.mark_external_intent_applying(&access, &intent_id)
        })
        .unwrap();
    drop(store);

    let mut reopened = open(&path, &project, &access);
    assert_eq!(
        reopened
            .graph()
            .unwrap()
            .external_intent(&access, &intent_id)
            .unwrap()
            .status,
        composition::ExecutionStatus::Unknown
    );
    assert!(
        reopened
            .transact(&access, |g| {
                g.mark_external_intent_applying(&access, &intent_id)
            })
            .is_err()
    );
    reopened
        .transact(&access, |g| {
            g.resolve_external_intent(
                &access,
                &intent_id,
                composition::ExecutionStatus::Unknown,
                None,
            )
        })
        .unwrap();
    drop(reopened);

    let restored = open(&path, &project, &access);
    assert_eq!(
        restored
            .graph()
            .unwrap()
            .external_intent(&access, &intent_id)
            .unwrap()
            .status,
        composition::ExecutionStatus::Unknown
    );
}

#[test]
fn garbage_collection_replays_without_deleting_canonical_journal_history() {
    let (_tmp, path, project, access) = fixture();
    let mut store = open(&path, &project, &access);
    let asset = item("garbage");
    let id = asset.id.clone();
    store
        .transact(&access, |graph| graph.register(&access, asset))
        .unwrap();
    store
        .transact(&access, |graph| graph.tombstone(&access, &id))
        .unwrap();
    let preview = store.graph().unwrap().garbage_preview(&access, 16).unwrap();
    assert_eq!(preview.candidates, vec![id.clone()]);
    store
        .transact(&access, |graph| {
            graph.collect_garbage(&access, vec![id.clone()])
        })
        .unwrap();
    assert!(matches!(
        store.graph().unwrap().inspect(&access, &id),
        Err(GraphError::Denied)
    ));
    drop(store);

    let reopened = open(&path, &project, &access);
    assert!(matches!(
        reopened.graph().unwrap().inspect(&access, &id),
        Err(GraphError::Denied)
    ));
    assert_eq!(reopened.recovery_report().journal_records, 3);
}
