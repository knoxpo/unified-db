//! Commits that wait for the commit lock together are made durable by one sync. Success is
//! reported only after that sync, every reported success survives a reopen, and a failed
//! sync leaves the whole batch of unknown outcome with writes stopped.
use super::*;
use crate::storage::FaultPoint;

const KEY: [u8; 32] = [9; 32];

fn opened(path: &std::path::Path) -> (Database, Session) {
    let db = Database::open(path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(Table::new(
            "items",
            vec![Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            }],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    setup.commit("setup").unwrap();
    (db, session)
}

fn insert(db: &Database, session: &Session, id: i64) -> Transaction {
    let mut tx = db.begin(session).unwrap();
    tx.insert("items", Row::from([("id".into(), Value::Int(id))]))
        .unwrap();
    tx
}

fn stored(db: &Database, session: &Session, id: i64) -> bool {
    db.begin(session)
        .unwrap()
        .get("items", &vec![Value::Int(id)])
        .unwrap()
        .is_some()
}

/// Commits every transaction as one batch: each queues and then waits at the gate, held here
/// until all of them are queued. `before_release` runs just before the first one leads.
fn batch(
    db: &Database,
    transactions: Vec<(String, Transaction)>,
    before_release: impl FnOnce(&mut Inner),
) -> Vec<Result<CommitReceipt>> {
    let count = transactions.len();
    let gate = db.commit_gate.write().unwrap();
    let workers: Vec<_> = transactions
        .into_iter()
        .map(|(id, tx)| std::thread::spawn(move || tx.commit(id)))
        .collect();
    while db.commits.lock().unwrap().len() < count {
        std::thread::yield_now();
    }
    before_release(&mut db.inner.lock().unwrap());
    drop(gate);
    workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect()
}

fn syncs(db: &Database) -> u64 {
    db.inner.lock().unwrap().store.as_ref().unwrap().syncs()
}

#[test]
fn waiting_commits_share_one_sync_and_each_survives_a_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(directory.path());
    let transactions = (0..16)
        .map(|id| (format!("commit-{id}"), insert(&db, &session, id)))
        .collect();
    let before = syncs(&db);
    let receipts: Vec<CommitReceipt> = batch(&db, transactions, |_| {})
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(syncs(&db) - before, 1, "one sync for the whole batch");
    let mut sequences: Vec<u64> = receipts.iter().map(|r| r.sequence).collect();
    sequences.sort_unstable();
    sequences.dedup();
    assert_eq!(sequences.len(), 16);
    assert!(receipts.iter().all(|receipt| receipt.durable));
    // Alone, a commit still gets a sync of its own.
    insert(&db, &session, 100).commit("alone").unwrap();
    assert_eq!(syncs(&db) - before, 2);
    drop(db);
    let db = Database::open(directory.path(), KEY).unwrap();
    let session = db.admin_session("tenant");
    for receipt in &receipts {
        assert_eq!(
            db.lookup_receipt(&session, &receipt.request_id).unwrap(),
            Some(receipt.clone())
        );
    }
    assert!((0..16).chain([100]).all(|id| stored(&db, &session, id)));
    db.check_integrity().unwrap();
}

#[test]
fn a_failed_sync_leaves_the_whole_batch_unknown_and_invisible() {
    for fault in [FaultPoint::BeforeSync, FaultPoint::AfterSync] {
        let directory = tempfile::tempdir().unwrap();
        let (db, session) = opened(directory.path());
        let published = db.inner.lock().unwrap().state.sequence;
        let transactions = (0..8)
            .map(|id| (format!("commit-{id}"), insert(&db, &session, id)))
            .collect();
        let outcomes = batch(&db, transactions, |inner| {
            inner.store.as_mut().unwrap().set_fault(Some(fault));
        });
        // Not one success is reported for a batch whose sync did not return.
        for outcome in &outcomes {
            assert_eq!(outcome, &Err(Error::CommitUnknown), "{fault:?}");
        }
        // The database stops, and the state it last published has not moved.
        assert_eq!(db.inner.lock().unwrap().state.sequence, published);
        assert!(matches!(db.begin(&session), Err(Error::StorageUnavailable)));
        drop(db);
        // Whatever reached the disk is whole: a row is there exactly when its receipt is.
        let db = Database::open(directory.path(), KEY).unwrap();
        let session = db.admin_session("tenant");
        for id in 0..8 {
            let receipt = db
                .lookup_receipt(&session, &format!("commit-{id}"))
                .unwrap();
            assert_eq!(receipt.is_some(), stored(&db, &session, id), "{fault:?}");
        }
        db.check_integrity().unwrap();
    }
}

#[test]
fn a_write_that_fails_mid_record_reports_no_success_in_its_batch() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(directory.path());
    let published = db.inner.lock().unwrap().state.sequence;
    let transactions = (0..8)
        .map(|id| (format!("commit-{id}"), insert(&db, &session, id)))
        .collect();
    let outcomes = batch(&db, transactions, |inner| {
        inner
            .store
            .as_mut()
            .unwrap()
            .set_fault(Some(FaultPoint::MidFrame));
    });
    assert!(outcomes.iter().all(Result::is_err), "{outcomes:?}");
    assert!(outcomes.contains(&Err(Error::CommitUnknown)));
    assert_eq!(db.inner.lock().unwrap().state.sequence, published);
    drop(db);
    let db = Database::open(directory.path(), KEY).unwrap();
    let session = db.admin_session("tenant");
    assert!((0..8).all(|id| !stored(&db, &session, id)));
    db.check_integrity().unwrap();
}

#[test]
fn commits_in_one_batch_still_conflict_and_replay_as_they_would_apart() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(directory.path());
    // Two inserts of one key from the same snapshot, and one request sent twice.
    let transactions = vec![
        ("first".to_string(), insert(&db, &session, 1)),
        ("second".to_string(), insert(&db, &session, 1)),
        ("twice".to_string(), insert(&db, &session, 2)),
        ("twice".to_string(), insert(&db, &session, 2)),
    ];
    let outcomes = batch(&db, transactions, |_| {});
    let (pair, repeated) = outcomes.split_at(2);
    assert_eq!(pair.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    assert!(
        pair.iter()
            .any(|outcome| matches!(outcome, Err(Error::Conflict | Error::Constraint))),
        "{pair:?}"
    );
    assert!(repeated[0].is_ok());
    assert_eq!(repeated[0], repeated[1], "one receipt for one request");
    assert!(stored(&db, &session, 1) && stored(&db, &session, 2));
    db.check_integrity().unwrap();
}

#[test]
fn while_a_batch_syncs_readers_see_the_last_durable_state_and_the_log_is_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(directory.path());
    insert(&db, &session, 0).commit("before").unwrap();
    let syncing = db.sync_gate.write().unwrap();
    let batch_db = db.clone();
    let batch_session = session.clone();
    let committing = std::thread::spawn(move || {
        let transactions = (1..=4)
            .map(|id| {
                (
                    format!("commit-{id}"),
                    insert(&batch_db, &batch_session, id),
                )
            })
            .collect();
        batch(&batch_db, transactions, |_| {})
    });
    while !db.inner.lock().unwrap().syncing {
        std::thread::yield_now();
    }
    // The batch is written but not yet known durable: none of it may be seen or reported.
    assert!(stored(&db, &session, 0));
    assert!((1..=4).all(|id| !stored(&db, &session, id)));
    assert_eq!(db.lookup_receipt(&session, "commit-1").unwrap(), None);
    assert!(!committing.is_finished());
    // A commit that arrives now waits its turn, and so does anything else that uses the log.
    let (late_db, late_session) = (db.clone(), session.clone());
    let late = std::thread::spawn(move || insert(&late_db, &late_session, 9).commit("late"));
    let (checkpoint_db, checkpoint_session) = (db.clone(), session.clone());
    let checkpoint = std::thread::spawn(move || checkpoint_db.checkpoint(&checkpoint_session));
    while db.commits.lock().unwrap().is_empty() {
        std::thread::yield_now();
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(!late.is_finished() && !checkpoint.is_finished());
    assert!(!stored(&db, &session, 9));
    drop(syncing);
    for outcome in committing.join().unwrap() {
        assert!(outcome.unwrap().durable);
    }
    late.join().unwrap().unwrap();
    checkpoint.join().unwrap().unwrap();
    drop(db);
    let db = Database::open(directory.path(), KEY).unwrap();
    let session = db.admin_session("tenant");
    assert!(
        [0, 1, 2, 3, 4, 9]
            .into_iter()
            .all(|id| stored(&db, &session, id))
    );
    db.check_integrity().unwrap();
}

#[test]
fn a_batch_part_of_which_became_durable_is_unknown_not_refused() {
    // The first commit of the batch is the 64th since the last checkpoint, so it checkpoints
    // inside the batch and is durable. The second needs the log extended, which the device
    // refuses. Reporting both as refused would revert a durable commit in memory only.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let (db, session) = opened(&path);
    let mut schema = db.begin(&session).unwrap();
    schema
        .create_table(Table::new(
            "blobs",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "body".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    schema.commit("schema").unwrap();
    // With the setup and schema commits, the batch's first commit is the 64th.
    for id in 0..61 {
        insert(&db, &session, id)
            .commit(format!("before-{id}"))
            .unwrap();
    }
    let durable = insert(&db, &session, 1000);
    let mut large = db.begin(&session).unwrap();
    large
        .insert(
            "blobs",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("body".into(), Value::Text("x".repeat(3 << 20))),
            ]),
        )
        .unwrap();
    let outcomes = batch(
        &db,
        vec![("durable".into(), durable), ("large".into(), large)],
        |inner| {
            inner
                .store
                .as_mut()
                .unwrap()
                .set_fault(Some(FaultPoint::ExtensionFull));
        },
    );
    for outcome in &outcomes {
        assert!(
            matches!(outcome, Err(Error::CommitUnknown)),
            "a batch with a durable commit was reported {outcome:?}"
        );
    }
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    assert!(
        stored(&db, &session, 1000),
        "the checkpointed commit was lost"
    );
}
