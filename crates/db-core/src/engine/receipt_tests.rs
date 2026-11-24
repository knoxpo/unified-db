//! Request receipts live in the runs with the records: whole until they expire, then as
//! expired markers for a bounded horizon, then forgotten. Expiry never refuses a new
//! request id and never makes a commit carry more than its own receipt.
use super::*;
use shared_state::{StoredReceipt, age_receipt, receipt_run_key};

const KEY: [u8; 32] = [41; 32];

fn table() -> Table {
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

fn open(path: &Path, limits: Limits) -> Database {
    Database::open(path, KEY).unwrap().with_limits(limits)
}

fn put(db: &Database, id: i64, request: &str) -> Result<CommitReceipt> {
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.put("items", Row::from([("id".into(), Value::Int(id))]))
        .unwrap();
    tx.commit(request)
}

fn setup(path: &Path, limits: Limits) -> Database {
    let db = open(path, limits);
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.create_table(table()).unwrap();
    tx.commit("schema").unwrap();
    db
}

#[test]
fn expired_receipts_never_refuse_new_requests_or_grow_the_log() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    // Receipts expire as they are written.
    let limits = Limits {
        receipt_retention_seconds: 0,
        ..Default::default()
    };
    let db = setup(&path, limits.clone());
    let wal = |db: &Database| {
        db.inner
            .lock()
            .unwrap()
            .store
            .as_ref()
            .unwrap()
            .logged_bytes()
    };
    for round in 0..30 {
        for n in 0..20 {
            let before = wal(&db);
            put(&db, round * 20 + n, &format!("r{round}-{n}")).unwrap();
            assert!(
                wal(&db).saturating_sub(before) < 4_096,
                "a commit logs its own receipt, not a filter of every expired one"
            );
        }
        db.checkpoint(&db.admin_session("t")).unwrap();
    }
    let session = db.admin_session("t");
    // Every id written stays expired (uncertain), never new, in memory and on disk.
    assert!(matches!(
        db.lookup_receipt(&session, "r0-0"),
        Err(Error::ReceiptExpired)
    ));
    assert!(matches!(put(&db, 0, "r29-19"), Err(Error::ReceiptExpired)));
    drop(db);
    let db = open(&path, limits);
    let session = db.admin_session("t");
    for id in ["r0-0", "r15-7", "r29-19"] {
        assert!(
            matches!(db.lookup_receipt(&session, id), Err(Error::ReceiptExpired)),
            "{id}"
        );
    }
    assert_eq!(db.lookup_receipt(&session, "never-used").unwrap(), None);
    put(&db, 10_000, "fresh").unwrap();
}

#[test]
fn a_live_receipt_survives_checkpoint_and_reopen_and_deduplicates_retries() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = setup(&path, Limits::default());
    let first = put(&db, 1, "once").unwrap();
    db.checkpoint(&db.admin_session("t")).unwrap();
    assert!(
        db.inner.lock().unwrap().state.receipts.hot_len() <= 1,
        "durable receipts left memory (the schema commit's stays: it wrote no durable row)"
    );
    drop(db);
    let db = open(&path, Limits::default());
    let session = db.admin_session("t");
    assert_eq!(db.lookup_receipt(&session, "once").unwrap().unwrap(), first);
    // The same request again returns the first outcome; it is not applied twice.
    assert_eq!(put(&db, 1, "once").unwrap(), first);
    // A different request under the same id is refused.
    assert!(matches!(put(&db, 2, "once"), Err(Error::RequestMismatch)));
}

#[test]
fn an_expired_id_is_forgotten_past_the_horizon() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let session_key = [42; 32];
    for (horizon, forgotten) in [(u64::MAX / 2, false), (0, true)] {
        let path = path.join(format!("h{forgotten}"));
        let limits = Limits {
            receipt_retention_seconds: 0,
            receipt_expired_horizon_seconds: horizon,
            ..Default::default()
        };
        let db = setup(&path, limits);
        put(&db, 1, "old").unwrap();
        db.checkpoint(&db.admin_session("t")).unwrap();
        // A rotation merges every run, so every receipt passes through a merge.
        db.rotate_key(&db.admin_session("t"), session_key).unwrap();
        let lookup = db.lookup_receipt(&db.admin_session("t"), "old");
        if forgotten {
            assert_eq!(lookup.unwrap(), None, "past the horizon the id is new");
            put(&db, 2, "old").unwrap();
        } else {
            assert!(matches!(lookup, Err(Error::ReceiptExpired)));
        }
    }
}

#[test]
fn a_merge_turns_expired_receipts_into_markers_and_drops_them_past_the_horizon() {
    let receipt = |expires_unix| CommitReceipt {
        incarnation: [0; 16],
        sequence: 1,
        request_id: "x".into(),
        digest: [0; 32],
        durable: true,
        expires_unix,
    };
    let live = |expires| {
        (
            receipt_run_key("scope"),
            Some(serde_json::to_vec(&StoredReceipt::Live(receipt(expires))).unwrap()),
        )
    };
    let decode = |entry: Option<storage::runs::Entry>| -> Option<StoredReceipt> {
        entry.map(|(_, bytes)| serde_json::from_slice(&bytes.unwrap()).unwrap())
    };
    // Unexpired: unchanged.
    assert!(matches!(
        decode(age_receipt(live(200), 100, 50).unwrap()),
        Some(StoredReceipt::Live(_))
    ));
    // Expired, within the horizon: a marker holding the expiry.
    assert!(matches!(
        decode(age_receipt(live(80), 100, 50).unwrap()),
        Some(StoredReceipt::Expired(80))
    ));
    // Past the horizon: gone.
    assert!(age_receipt(live(40), 100, 50).unwrap().is_none());
    let marker = (
        receipt_run_key("scope"),
        Some(serde_json::to_vec(&StoredReceipt::Expired(80)).unwrap()),
    );
    assert!(age_receipt(marker.clone(), 129, 50).unwrap().is_some());
    assert!(age_receipt(marker, 130, 50).unwrap().is_none());
    // Records pass untouched.
    let record = ("0000000000000001:00".to_owned(), Some(b"{}".to_vec()));
    assert_eq!(age_receipt(record.clone(), 1_000, 0).unwrap(), Some(record));
}

#[test]
fn expired_memory_only_receipts_leave_memory() {
    let db = Database::memory().unwrap().with_limits(Limits {
        receipt_retention_seconds: 0,
        ..Default::default()
    });
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    let mut t = table();
    t.storage = StoragePolicy::MemoryOnly;
    tx.create_table(t).unwrap();
    tx.commit("schema").unwrap();
    for n in 0..200 {
        put(&db, n, &format!("v{n}")).unwrap();
        // Retention is in whole seconds; force the next commit to prune.
        db.inner.lock().unwrap().receipt_prune_at = 0;
    }
    assert!(db.inner.lock().unwrap().state.receipts.hot_len() <= 2);
}
