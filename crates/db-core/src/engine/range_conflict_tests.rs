//! Range reads are checked by key range, not by table: a commit elsewhere in the table no
//! longer aborts a range reader, while a write or insert inside the range still does.
use super::*;

fn items() -> Table {
    let column = |name: &str| Column {
        name: name.into(),
        data_type: DataType::Int,
        nullable: false,
    };
    Table::new(
        "items",
        vec![column("id"), column("v")],
        vec!["id".into()],
        StoragePolicy::Durable,
    )
}

fn row(id: i64, v: i64) -> Row {
    Row::from([("id".into(), Value::Int(id)), ("v".into(), Value::Int(v))])
}

fn setup() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [31; 32]).unwrap();
    let session = db.admin_session("a");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(items()).unwrap();
    let mut other = items();
    other.name = "log".into();
    tx.create_table(other).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in (0..1_000).step_by(2) {
        tx.put("items", row(id, 0)).unwrap();
    }
    tx.commit("load").unwrap();
    (directory, db)
}

/// Reads ids 10..=20 in `tx` and writes their sum to another table, so the commit depends
/// on the range.
fn read_range_and_write(tx: &mut Transaction) {
    let (low, high) = (vec![Value::Int(10)], vec![Value::Int(20)]);
    let mut sum = 0;
    tx.visit_rows(
        "items",
        None,
        Some((&low, true)),
        Some((&high, true)),
        |_, r| {
            if let Value::Int(v) = r.values()["v"] {
                sum += v;
            }
            Ok(true)
        },
    )
    .unwrap();
    tx.put("log", row(1, sum)).unwrap();
}

/// A fresh request id: a commit label is its request id, and a reused one is a retry.
fn label() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "request-{}",
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn concurrent(db: &Database, session: &Session, write: impl FnOnce(&mut Transaction)) {
    let mut tx = db.begin(session).unwrap();
    write(&mut tx);
    tx.commit(label()).unwrap();
}

#[test]
fn a_write_outside_the_range_does_not_abort_the_reader() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    assert!(reader.read_ranges.len() == 1 && reader.read_tables.is_empty());
    concurrent(&db, &session, |tx| {
        tx.put("items", row(500, 9)).unwrap();
        tx.put("items", row(21, 9)).unwrap();
        tx.delete("items", &vec![Value::Int(8)]).unwrap();
    });
    reader.commit(label()).unwrap();
}

#[test]
fn an_update_inside_the_range_aborts_the_reader() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    concurrent(&db, &session, |tx| tx.put("items", row(14, 9)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn an_insert_into_a_gap_of_the_range_aborts_the_reader() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    // 15 was absent when the range was read: a phantom.
    concurrent(&db, &session, |tx| tx.put("items", row(15, 9)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn a_delete_at_the_range_bound_aborts_the_reader() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    concurrent(&db, &session, |tx| {
        tx.delete("items", &vec![Value::Int(20)]).unwrap();
    });
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn a_limited_range_covers_only_the_rows_it_reached() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    let rows = reader
        .range("items", Some(&vec![Value::Int(100)]), None, 3)
        .unwrap();
    assert_eq!(rows.rows.len(), 3);
    reader.put("log", row(1, 1)).unwrap();
    // Past the third row (104): no conflict.
    concurrent(&db, &session, |tx| tx.put("items", row(105, 9)).unwrap());
    reader.commit(label()).unwrap();
    // Within it: conflict.
    let mut reader = db.begin(&session).unwrap();
    reader
        .range("items", Some(&vec![Value::Int(100)]), None, 3)
        .unwrap();
    reader.put("log", row(2, 1)).unwrap();
    concurrent(&db, &session, |tx| tx.put("items", row(103, 9)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn a_scan_conflicts_with_its_own_tenant_only() {
    let (_dir, db) = setup();
    let (a, b) = (db.admin_session("a"), db.admin_session("b"));
    let mut reader = db.begin(&a).unwrap();
    assert_eq!(reader.scan("items").unwrap().rows.len(), 500);
    reader.put("log", row(1, 1)).unwrap();
    concurrent(&db, &b, |tx| tx.put("items", row(1, 1)).unwrap());
    reader.commit(label()).unwrap();
    let mut reader = db.begin(&a).unwrap();
    reader.scan("items").unwrap();
    reader.put("log", row(2, 1)).unwrap();
    concurrent(&db, &a, |tx| tx.put("items", row(999, 1)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn a_catalog_change_aborts_a_range_reader() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    concurrent(&db, &session, |tx| {
        let mut table = items();
        table.name = "other".into();
        tx.create_table(table).unwrap();
    });
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn a_reader_older_than_the_window_conflicts() {
    let (_dir, db) = setup();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    read_range_and_write(&mut reader);
    // Shrink the window so the next commit pushes the window past the reader's snapshot.
    {
        let mut inner = db.inner.lock().unwrap();
        let mut next = (*inner.state).clone();
        next.recent_writes = RecentWrites::with_budget(1);
        inner.state = Arc::new(next);
    }
    concurrent(&db, &session, |tx| tx.put("items", row(700, 1)).unwrap());
    concurrent(&db, &session, |tx| tx.put("items", row(702, 1)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

#[test]
fn the_window_forgets_oldest_commits_first_and_reports_how_far_it_reaches() {
    let key = |s: &str| -> Identity { s.into() };
    let range = |a: &str, b: &str| {
        (
            std::ops::Bound::Included(key(a)),
            std::ops::Bound::Included(key(b)),
        )
    };
    let mut window = RecentWrites::with_budget(3 * (1 + 64));
    window.record(1, [key("a")]);
    window.record(2, [key("b")]);
    window.record(3, [key("c")]);
    assert!(window.written_since(0, range("a", "a")));
    assert!(
        !window.written_since(1, range("a", "a")),
        "written at 1, not after"
    );
    window.record(4, [key("a")]);
    // Commit 1 is forgotten; `a` keeps its newer write; a snapshot at 0 cannot be cleared.
    assert!(window.written_since(0, range("x", "z")));
    assert!(window.written_since(3, range("a", "a")));
    assert!(!window.written_since(3, range("b", "c")));
    assert!(window.written_since(2, range("b", "c")));
}

#[test]
fn an_expiry_inside_the_range_aborts_the_reader() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [32; 32]).unwrap();
    let session = db.admin_session("a");
    let mut tx = db.begin(&session).unwrap();
    let mut cache = items();
    cache.storage = StoragePolicy::MemoryOnly;
    tx.create_table(cache).unwrap();
    tx.commit(label()).unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in 0..40 {
        tx.put("items", row(id, 0)).unwrap();
    }
    tx.commit(label()).unwrap();
    let mut reader = db.begin(&session).unwrap();
    let (low, high) = (vec![Value::Int(10)], vec![Value::Int(20)]);
    reader
        .visit_rows(
            "items",
            None,
            Some((&low, true)),
            Some((&high, true)),
            |_, _| Ok(true),
        )
        .unwrap();
    reader.put("items", row(30, 1)).unwrap();
    // Row 15 expires; expiry runs on the next admission. Records are edited directly to
    // inject an elapsed deadline, so derived totals follow by hand.
    {
        let mut inner = db.inner.lock().unwrap();
        let mut next = (*inner.state).clone();
        let key = next
            .records
            .iter()
            .map(Result::unwrap)
            .find(|(_, r)| r.row.get("id") == Some(&Value::Int(15)))
            .unwrap()
            .0;
        let mut record = (*next.records.get(&key).unwrap().unwrap()).clone();
        record.expires_unix_ms = Some(0);
        next.records.insert(key, Arc::new(record)).unwrap();
        next.totals = build_totals(&next).unwrap();
        inner.state = Arc::new(next);
        inner.next_expiry = Some(0);
    }
    let mut other = db.begin(&session).unwrap();
    assert!(other.get("items", &vec![Value::Int(15)]).unwrap().is_none());
    drop(other);
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}

/// `items` with an ordered index on `v`; rows 0..100 hold v = id * 10.
fn indexed() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [33; 32]).unwrap();
    let session = db.admin_session("a");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(items()).unwrap();
    let mut log = items();
    log.name = "log".into();
    tx.create_table(log).unwrap();
    tx.create_index(
        "items",
        OrderedIndex {
            name: "by_v".into(),
            columns: vec!["v".into()],
            unique: false,
            state: IndexState::Ready,
        },
    )
    .unwrap();
    tx.commit(label()).unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in 0..100 {
        tx.put("items", row(id, id * 10)).unwrap();
    }
    tx.commit(label()).unwrap();
    (directory, db)
}

/// Reads v in 200..=300 by the index (ids 20..=30), then writes elsewhere.
fn index_range_reader(db: &Database) -> Transaction {
    let mut tx = db.begin(&db.admin_session("a")).unwrap();
    let rows = tx
        .range_index(
            "items",
            "by_v",
            &vec![],
            Some((&Value::Int(200), true)),
            Some((&Value::Int(300), true)),
        )
        .unwrap();
    assert_eq!(rows.rows.len(), 11);
    assert!(
        tx.read_tables.is_empty(),
        "an entry range, not a table fence"
    );
    tx.put("log", row(1, 1)).unwrap();
    tx
}

#[test]
fn an_index_range_reader_survives_writes_outside_its_entries() {
    let (_dir, db) = indexed();
    let session = db.admin_session("a");
    let reader = index_range_reader(&db);
    concurrent(&db, &session, |tx| {
        tx.put("items", row(50, 999)).unwrap(); // v 500 -> 999
        tx.put("items", row(1_000, 5)).unwrap(); // new row, v 5
        tx.delete("items", &vec![Value::Int(90)]).unwrap();
    });
    reader.commit(label()).unwrap();
}

#[test]
fn an_index_range_reader_conflicts_with_rows_joining_leaving_or_changing_in_range() {
    let writes: [fn(&mut Transaction); 4] = [
        // A row moves into the range.
        |tx| tx.put("items", row(60, 250)).unwrap(),
        // A row moves out of it.
        |tx| tx.put("items", row(25, 999)).unwrap(),
        // A row in it is rewritten with its indexed value unchanged (its entry stays put).
        |tx| tx.put("items", row(22, 220)).unwrap(),
        // A row in it is deleted.
        |tx| {
            tx.delete("items", &vec![Value::Int(30)]).unwrap();
        },
    ];
    for (case, write) in writes.into_iter().enumerate() {
        let (_dir, db) = indexed();
        let session = db.admin_session("a");
        let reader = index_range_reader(&db);
        concurrent(&db, &session, write);
        assert!(
            matches!(reader.commit(label()), Err(Error::Conflict)),
            "case {case}"
        );
    }
}

#[test]
fn an_index_lookup_conflicts_only_with_its_key() {
    let (_dir, db) = indexed();
    let session = db.admin_session("a");
    let mut reader = db.begin(&session).unwrap();
    let found = reader
        .lookup_index("items", "by_v", &vec![Value::Int(70)])
        .unwrap();
    assert_eq!(found.rows.len(), 1);
    reader.put("log", row(1, 1)).unwrap();
    concurrent(&db, &session, |tx| tx.put("items", row(8, 81)).unwrap());
    reader.commit(label()).unwrap();
    let mut reader = db.begin(&session).unwrap();
    // Absent key: a row arriving with it is a phantom.
    assert!(
        reader
            .lookup_index("items", "by_v", &vec![Value::Int(75)])
            .unwrap()
            .rows
            .is_empty()
    );
    reader.put("log", row(2, 1)).unwrap();
    concurrent(&db, &session, |tx| tx.put("items", row(9, 75)).unwrap());
    assert!(matches!(reader.commit(label()), Err(Error::Conflict)));
}
