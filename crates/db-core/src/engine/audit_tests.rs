//! The audit trail never refuses a commit for capacity, stays within its byte budget, is
//! synced with the commits it describes, and keeps security events under every policy.
use super::*;
use crate::storage::FaultPoint;

const KEY: [u8; 32] = [11; 32];

fn items() -> Table {
    Table::new(
        "items",
        vec![Column {
            name: "id".into(),
            data_type: DataType::Int,
            nullable: false,
        }],
        vec!["id".into()],
        StoragePolicy::Durable,
    )
}

fn opened(path: &Path, limits: Limits) -> (Database, Session) {
    let db = Database::open(path, KEY).unwrap().with_limits(limits);
    let session = db.admin_session("tenant");
    (db, session)
}

fn setup(db: &Database, session: &Session, policy: AuditPolicy) {
    let mut tx = db.begin(session).unwrap();
    tx.create_table(items()).unwrap();
    tx.set_audit_policy(policy).unwrap();
    tx.commit("setup").unwrap();
}

fn put(db: &Database, session: &Session, id: i64) -> Result<CommitReceipt> {
    let mut tx = db.begin(session)?;
    tx.put("items", Row::from([("id".into(), Value::Int(id))]))?;
    tx.commit(format!("put-{id}"))
}

fn bytes_under(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .unwrap()
        .flatten()
        .map(|entry| {
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                bytes_under(&entry.path())
            } else {
                meta.len()
            }
        })
        .sum()
}

fn operations(db: &Database, session: &Session) -> Vec<String> {
    db.audit(session)
        .unwrap()
        .into_iter()
        .map(|e| e.operation)
        .collect()
}

#[test]
fn every_commit_is_audited_without_refusal_and_the_trail_stays_within_its_budget() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let budget = 32 * 1024;
    let (db, session) = opened(
        &path,
        Limits {
            audit_bytes: budget,
            ..Limits::default()
        },
    );
    setup(&db, &session, AuditPolicy::AllCommits);
    // Far more events than the budget holds: the old cap refused the commit past it.
    let commits = 2_000;
    for id in 0..commits {
        put(&db, &session, id).unwrap();
    }
    let events = db.audit(&session).unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.operation, "commit");
    assert_eq!(
        last.sequence,
        db.inner.lock().unwrap().state.sequence,
        "the newest commit's event is kept"
    );
    assert!(
        events.len() < commits as usize,
        "the oldest events were dropped"
    );
    let sequences: Vec<_> = events.iter().map(|e| e.sequence).collect();
    assert!(sequences.windows(2).all(|w| w[0] < w[1]), "oldest first");
    // The log is compacted once it reaches half the budget; preallocated log space (one
    // extent of at most 16 MiB) is the only other file growth.
    let used = bytes_under(&path.join("audit"));
    assert!(
        used <= budget + 2 * 1024 * 1024,
        "audit files use {used} bytes for a {budget} byte budget"
    );
    drop(db);
    let (db, session) = opened(&path, Limits::default());
    assert_eq!(
        db.audit(&session).unwrap().last().unwrap().sequence,
        last.sequence,
        "the trail survives a reopen"
    );
    assert_eq!(
        db.begin(&session).unwrap().audit_policy(),
        AuditPolicy::AllCommits
    );
}

#[test]
fn the_default_policy_audits_security_and_catalog_changes_but_not_data_commits() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(&directory.path().join("db"), Limits::default());
    let mut tx = db.begin(&session).unwrap();
    assert_eq!(tx.audit_policy(), AuditPolicy::Security);
    tx.create_table(items()).unwrap();
    tx.commit("schema").unwrap();
    for id in 0..10 {
        put(&db, &session, id).unwrap();
    }
    let mut tx = db.begin(&session).unwrap();
    tx.grant("reader", "tenant", "items", AccessPolicy::default())
        .unwrap();
    tx.commit("grant").unwrap();
    db.checkpoint(&session).unwrap();
    assert_eq!(
        operations(&db, &session),
        ["catalog", "policy", "checkpoint"],
        "ten data commits leave no event"
    );
}

#[test]
fn a_failed_audit_sync_leaves_its_commit_unknown_and_stops_writes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let (db, session) = opened(&path, Limits::default());
    setup(&db, &session, AuditPolicy::AllCommits);
    put(&db, &session, 1).unwrap();
    db.inject_audit_fault(Some(FaultPoint::BeforeSync)).unwrap();
    assert!(matches!(put(&db, &session, 2), Err(Error::CommitUnknown)));
    assert!(matches!(
        put(&db, &session, 3),
        Err(Error::StorageUnavailable)
    ));
    drop(db);
    let (db, session) = opened(&path, Limits::default());
    let audited: Vec<_> = db
        .audit(&session)
        .unwrap()
        .into_iter()
        .filter(|e| e.operation == "commit")
        .map(|e| e.sequence)
        .collect();
    let mut reader = db.begin(&session).unwrap();
    assert!(reader.get("items", &vec![Value::Int(1)]).unwrap().is_some());
    let first = audited
        .first()
        .copied()
        .expect("the acknowledged commit has its event");
    assert!(
        audited.len() <= 2,
        "at most the unknown commit's event follows"
    );
    // An unknown commit may be present or absent; it is never present without the record
    // that it was attempted, nor are later refused commits.
    assert!(reader.get("items", &vec![Value::Int(3)]).unwrap().is_none());
    assert!(audited.iter().all(|s| *s >= first));
}

#[test]
fn an_audit_write_refused_before_any_byte_fails_only_that_commit() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(&directory.path().join("db"), Limits::default());
    setup(&db, &session, AuditPolicy::AllCommits);
    db.inject_audit_fault(Some(FaultPoint::BeforeAppend))
        .unwrap();
    assert!(put(&db, &session, 1).is_err());
    let mut reader = db.begin(&session).unwrap();
    assert!(reader.get("items", &vec![Value::Int(1)]).unwrap().is_none());
    put(&db, &session, 2).unwrap();
}

#[test]
fn a_memory_database_keeps_the_same_byte_bound() {
    let budget = 16 * 1024;
    let db = Database::memory().unwrap().with_limits(Limits {
        audit_bytes: budget,
        ..Limits::default()
    });
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(Table::new(
        "items",
        vec![Column {
            name: "id".into(),
            data_type: DataType::Int,
            nullable: false,
        }],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.set_audit_policy(AuditPolicy::AllCommits).unwrap();
    tx.commit("setup").unwrap();
    for id in 0..2_000 {
        let mut tx = db.begin(&session).unwrap();
        tx.put("items", Row::from([("id".into(), Value::Int(id))]))
            .unwrap();
        tx.commit(format!("put-{id}")).unwrap();
    }
    let events = db.audit(&session).unwrap();
    let held: usize = events
        .iter()
        .map(|e| serde_json::to_vec(&[e]).unwrap().len())
        .sum();
    assert!(held as u64 <= budget);
    assert_eq!(
        events.last().unwrap().sequence,
        db.inner.lock().unwrap().state.sequence
    );
}

#[test]
fn queries_filter_and_return_the_newest_matching_events_oldest_first() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(&directory.path().join("db"), Limits::default());
    for n in 0..5 {
        db.record_event_detail(
            &session,
            "authentication_failures",
            false,
            Some(format!("network=10.0.0.0/16 count={n}")),
        )
        .unwrap();
        db.record_event(&session, "login", true).unwrap();
    }
    let failures = db
        .audit_query(
            &session,
            &AuditQuery {
                operation: Some("authentication_failures".into()),
                limit: Some(2),
                ..AuditQuery::default()
            },
        )
        .unwrap();
    assert_eq!(
        failures
            .iter()
            .map(|e| e.detail.clone().unwrap())
            .collect::<Vec<_>>(),
        ["network=10.0.0.0/16 count=3", "network=10.0.0.0/16 count=4"]
    );
    assert!(matches!(
        db.audit(&db.session("reader", "tenant")),
        Err(Error::Denied)
    ));
}

#[test]
fn a_backup_carries_the_audit_trail() {
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(&directory.path().join("db"), Limits::default());
    db.record_event(&session, "login", true).unwrap();
    let copy = directory.path().join("copy");
    db.backup(&session, &copy).unwrap();
    drop(db);
    let restored = Database::open(&copy, KEY).unwrap();
    let operations: Vec<_> = restored
        .audit(&restored.admin_session("tenant"))
        .unwrap()
        .into_iter()
        .map(|e| e.operation)
        .collect();
    assert_eq!(
        operations,
        ["login"],
        "the backup holds events up to its own"
    );
}

#[test]
fn small_row_commits_without_audit_events_still_checkpoint_automatically() {
    // Batches no longer carry an audit event, so a small row's log record is below its
    // resident estimate; the automatic checkpoint must still come, or the log grows forever.
    let directory = tempfile::tempdir().unwrap();
    let (db, session) = opened(&directory.path().join("db"), Limits::default());
    setup(&db, &session, AuditPolicy::Security);
    for id in 0..300 {
        put(&db, &session, id).unwrap();
    }
    let commits_since = db.inner.lock().unwrap().durable_since_checkpoint;
    assert!(
        commits_since < 300,
        "{commits_since} commits logged without a checkpoint"
    );
}
