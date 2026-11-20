//! Ordinary durable-table outbox and receipt correctness; external delivery is not modeled.
use db_core::{CommitReceipt, Database, Error, Limits, Transaction, Value};

const PUBLICATION: &str = "CALL publish_event($1, $2)";

fn fixture(limits: Limits) -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [19; 32])
        .unwrap()
        .with_limits(limits);
    let mut tx = db.begin(&db.admin_session("outbox")).unwrap();
    for sql in [
        "CREATE TABLE source (id INTEGER PRIMARY KEY, payload TEXT NOT NULL)",
        "CREATE TABLE outbox (id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL, payload TEXT NOT NULL)",
        "CREATE PROCEDURE publish_event(event_id INTEGER, content TEXT) LANGUAGE CORE_SQL AS $$ BEGIN INSERT INTO source VALUES (event_id, content); INSERT INTO outbox VALUES (event_id, event_id, content); END $$",
    ] {
        db_sql::execute(&mut tx, sql, &[]).unwrap();
    }
    tx.commit("outbox-schema").unwrap();
    (directory, db)
}

fn publish(tx: &mut Transaction, id: i64, payload: &str) {
    db_sql::execute(
        tx,
        PUBLICATION,
        &[Value::Int(id), Value::Text(payload.into())],
    )
    .unwrap();
}

fn contents(tx: &mut Transaction, table: &str) -> Vec<Vec<Value>> {
    db_sql::execute(
        tx,
        &format!("SELECT id, payload FROM {table} ORDER BY id"),
        &[],
    )
    .unwrap()
    .rows
}

fn pairs(values: &[(i64, &str)]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|(id, payload)| vec![Value::Int(*id), Value::Text((*payload).into())])
        .collect()
}

fn read(db: &Database) -> Transaction {
    db.begin(&db.admin_session("outbox")).unwrap()
}

fn replay(db: &Database, id: i64, payload: &str, request: &str) -> db_core::Result<CommitReceipt> {
    let mut tx = read(db);
    for sql in [
        "UPDATE source SET payload = $2 WHERE id = $1",
        "UPDATE outbox SET payload = $2 WHERE id = $1",
    ] {
        db_sql::execute(&mut tx, sql, &[Value::Int(id), Value::Text(payload.into())])?;
    }
    tx.commit(request)
}

#[test]
fn outbox_publication_rollback_and_statement_failure_are_atomic() {
    let (_directory, db) = fixture(Limits::default());
    let mut old = read(&db);
    let mut writer = read(&db);
    publish(&mut writer, 1, "first");
    assert_eq!(contents(&mut writer, "source"), pairs(&[(1, "first")]));
    assert_eq!(contents(&mut writer, "outbox"), pairs(&[(1, "first")]));
    let mut concurrent = read(&db);
    assert!(contents(&mut concurrent, "source").is_empty());
    assert!(contents(&mut concurrent, "outbox").is_empty());
    writer.commit("first-publication").unwrap();
    assert!(contents(&mut old, "source").is_empty());
    assert!(contents(&mut old, "outbox").is_empty());
    let mut current = read(&db);
    assert_eq!(contents(&mut current, "source"), pairs(&[(1, "first")]));
    assert_eq!(contents(&mut current, "outbox"), pairs(&[(1, "first")]));

    let mut rolled_back = read(&db);
    publish(&mut rolled_back, 4, "discarded");
    rolled_back.rollback().unwrap();
    let mut reserve = read(&db);
    db_sql::execute(
        &mut reserve,
        "INSERT INTO outbox VALUES (2, 1, 'reserved')",
        &[],
    )
    .unwrap();
    reserve.commit("reserve-event-key").unwrap();
    let mut tx = read(&db);
    publish(&mut tx, 3, "survives");
    let savepoint = tx.savepoint();
    assert_eq!(
        db_sql::execute(
            &mut tx,
            PUBLICATION,
            &[Value::Int(2), Value::Text("must-rollback".into())],
        ),
        Err(Error::Constraint)
    );
    tx.rollback_to(savepoint).unwrap();
    assert_eq!(
        contents(&mut tx, "source"),
        pairs(&[(1, "first"), (3, "survives")])
    );
    assert_eq!(
        contents(&mut tx, "outbox"),
        pairs(&[(1, "first"), (2, "reserved"), (3, "survives")])
    );
    tx.commit("surviving-publication").unwrap();
    let mut current = read(&db);
    assert_eq!(
        contents(&mut current, "source"),
        pairs(&[(1, "first"), (3, "survives")])
    );
    assert_eq!(
        contents(&mut current, "outbox"),
        pairs(&[(1, "first"), (2, "reserved"), (3, "survives")])
    );
    let mut failed = read(&db);
    assert_eq!(
        db_sql::execute(
            &mut failed,
            PUBLICATION,
            &[Value::Int(2), Value::Text("still-no-partial-row".into())],
        ),
        Err(Error::Constraint)
    );
    assert_eq!(
        failed.commit("failed-publication"),
        Err(Error::TransactionFailed)
    );
}

fn page(tx: &mut Transaction, after: i64, limit: i64) -> Vec<Vec<Value>> {
    db_sql::execute(
        tx,
        "SELECT id, payload FROM outbox WHERE id > $1 ORDER BY id LIMIT $2",
        &[Value::Int(after), Value::Int(limit)],
    )
    .unwrap()
    .rows
}

#[test]
fn outbox_key_ordered_pages_resume_at_the_same_snapshot_and_after_reopen() {
    let (directory, db) = fixture(Limits::default());
    for id in [30, 10, 20] {
        let mut tx = read(&db);
        publish(&mut tx, id, &format!("event-{id}"));
        tx.commit(format!("publish-{id}")).unwrap();
    }
    let mut poll = read(&db);
    assert_eq!(
        page(&mut poll, 0, 2),
        pairs(&[(10, "event-10"), (20, "event-20")])
    );
    let mut later = read(&db);
    publish(&mut later, 40, "event-40");
    later.commit("publish-40").unwrap();
    assert_eq!(page(&mut poll, 20, 2), pairs(&[(30, "event-30")]));
    assert!(page(&mut poll, 30, 2).is_empty());
    poll.rollback().unwrap();
    let mut refreshed = read(&db);
    assert_eq!(page(&mut refreshed, 30, 2), pairs(&[(40, "event-40")]));
    assert!(page(&mut refreshed, 40, 2).is_empty());
    refreshed.rollback().unwrap();
    drop(db);
    let db = Database::open(directory.path(), [19; 32]).unwrap();
    let mut resumed = read(&db);
    assert_eq!(
        page(&mut resumed, 20, 2),
        pairs(&[(30, "event-30"), (40, "event-40")])
    );
    assert_eq!(contents(&mut resumed, "source").len(), 4);
}

#[test]
fn outbox_duplicate_receipts_replay_once_and_survive_reopen() {
    let (directory, db) = fixture(Limits::default());
    let mut tx = read(&db);
    publish(&mut tx, 1, "first");
    let receipt = tx.commit("publication-request").unwrap();
    assert!(receipt.durable);
    assert_eq!(
        replay(&db, 1, "first", "publication-request").unwrap(),
        receipt
    );
    assert_eq!(
        replay(&db, 1, "changed", "publication-request"),
        Err(Error::RequestMismatch)
    );
    let mut current = read(&db);
    assert_eq!(contents(&mut current, "source"), pairs(&[(1, "first")]));
    assert_eq!(contents(&mut current, "outbox"), pairs(&[(1, "first")]));
    current.rollback().unwrap();
    assert_eq!(
        db.lookup_receipt(&db.admin_session("outbox"), "publication-request")
            .unwrap(),
        Some(receipt.clone())
    );
    drop(db);
    let db = Database::open(directory.path(), [19; 32]).unwrap();
    assert_eq!(
        db.lookup_receipt(&db.admin_session("outbox"), "publication-request")
            .unwrap(),
        Some(receipt.clone())
    );
    assert_eq!(
        replay(&db, 1, "first", "publication-request").unwrap(),
        receipt
    );
    assert_eq!(
        replay(&db, 1, "changed", "publication-request"),
        Err(Error::RequestMismatch)
    );
    let mut current = read(&db);
    assert_eq!(contents(&mut current, "source"), pairs(&[(1, "first")]));
    assert_eq!(contents(&mut current, "outbox"), pairs(&[(1, "first")]));
}

#[test]
fn outbox_expired_receipts_are_not_automatically_replayed_after_reopen() {
    let limits = Limits {
        receipt_retention_seconds: 0,
        ..Limits::default()
    };
    let (directory, db) = fixture(limits.clone());
    let mut tx = read(&db);
    publish(&mut tx, 1, "first");
    tx.commit("expired-publication").unwrap();
    assert_eq!(
        replay(&db, 1, "first", "expired-publication"),
        Err(Error::ReceiptExpired)
    );
    drop(db);
    let db = Database::open(directory.path(), [19; 32])
        .unwrap()
        .with_limits(limits);
    assert_eq!(
        db.lookup_receipt(&db.admin_session("outbox"), "expired-publication"),
        Err(Error::ReceiptExpired)
    );
    assert_eq!(
        replay(&db, 1, "changed", "expired-publication"),
        Err(Error::ReceiptExpired)
    );
    let mut current = read(&db);
    assert_eq!(contents(&mut current, "source"), pairs(&[(1, "first")]));
    assert_eq!(contents(&mut current, "outbox"), pairs(&[(1, "first")]));
}
