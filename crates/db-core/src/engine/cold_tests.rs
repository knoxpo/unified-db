//! Durable records written out at a run checkpoint leave memory and are read from the run.
//! Changes after it layer over the run in memory, survive a reopen, and fold into the next
//! run; snapshots keep reading the run they began with; memory-only rows never reach it.
use super::*;

const KEY: [u8; 32] = [21; 32];

fn table(name: &str, storage: StoragePolicy) -> Table {
    let column = |name: &str| Column {
        name: name.into(),
        data_type: DataType::Int,
        nullable: false,
    };
    Table::new(
        name,
        vec![column("id"), column("v")],
        vec!["id".into()],
        storage,
    )
}

fn row(id: i64, v: i64) -> Row {
    Row::from([("id".into(), Value::Int(id)), ("v".into(), Value::Int(v))])
}

fn stored(db: &Database, name: &str) -> BTreeMap<i64, i64> {
    let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
    tx.scan(name)
        .unwrap()
        .rows
        .into_iter()
        .map(|r| {
            let values = r.values();
            let int = |c: &str| match values[c] {
                Value::Int(n) => n,
                _ => unreachable!(),
            };
            (int("id"), int("v"))
        })
        .collect()
}

fn hot(db: &Database) -> usize {
    db.inner.lock().unwrap().state.records.hot_len()
}

#[test]
fn checkpointed_rows_leave_memory_and_later_changes_layer_over_the_run() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    tx.create_table(table("cache", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.commit("schema").unwrap();
    let mut model = BTreeMap::new();
    for chunk in 0..10 {
        let mut tx = db.begin(&session).unwrap();
        for id in chunk * 500..(chunk + 1) * 500 {
            tx.put("items", row(id, id * 2)).unwrap();
            model.insert(id, id * 2);
        }
        tx.commit(format!("load-{chunk}")).unwrap();
    }
    let mut tx = db.begin(&session).unwrap();
    for id in 0..7 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache").unwrap();
    assert!(hot(&db) >= 5_000);
    // A snapshot from before the checkpoint must keep reading after the run replaces memory.
    let mut before = db.begin(&session).unwrap();
    db.checkpoint(&session).unwrap();
    assert_eq!(hot(&db), 7, "only the memory-only rows stay in memory");
    assert_eq!(stored(&db, "items"), model);
    assert_eq!(stored(&db, "cache").len(), 7);
    assert!(
        before
            .get("items", &vec![Value::Int(4_321)])
            .unwrap()
            .is_some()
    );
    // Changes over the run: an update, a delete, an insert.
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(10, -1)).unwrap();
    tx.delete("items", &vec![Value::Int(20)]).unwrap();
    tx.put("items", row(9_999, 9)).unwrap();
    tx.commit("changes").unwrap();
    model.insert(10, -1);
    model.remove(&20);
    model.insert(9_999, 9);
    let mut tx = db.begin(&session).unwrap();
    assert!(tx.get("items", &vec![Value::Int(20)]).unwrap().is_none());
    assert_eq!(stored(&db, "items"), model);
    drop(tx);
    drop(before);
    drop(db);
    // Reopen: the run, then the log of changes over it.
    let db = Database::open(&path, KEY).unwrap();
    assert_eq!(stored(&db, "items"), model);
    assert!(
        stored(&db, "cache").is_empty(),
        "memory-only rows do not survive a restart"
    );
    let session = db.admin_session("tenant");
    db.checkpoint(&session).unwrap();
    assert_eq!(hot(&db), 0, "the next run folds the changes in");
    assert_eq!(stored(&db, "items"), model);
    db.check_integrity().unwrap();
}

#[test]
fn a_key_rotation_rewrites_the_run_under_the_new_key() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    for id in 0..300 {
        tx.put("items", row(id, id)).unwrap();
    }
    tx.commit("load").unwrap();
    db.checkpoint(&session).unwrap();
    db.rotate_key(&session, [22; 32]).unwrap();
    drop(db);
    assert!(
        Database::open(&path, KEY).is_err(),
        "the old key no longer opens it"
    );
    let db = Database::open(&path, [22; 32]).unwrap();
    assert_eq!(stored(&db, "items").len(), 300);
}

#[test]
fn a_backup_carries_the_run() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path().join("db"), KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    for id in 0..300 {
        tx.put("items", row(id, id)).unwrap();
    }
    tx.commit("load").unwrap();
    db.checkpoint(&session).unwrap();
    let copy = directory.path().join("copy");
    db.backup(&session, &copy).unwrap();
    drop(db);
    let restored = Database::open(&copy, KEY).unwrap();
    assert_eq!(stored(&restored, "items").len(), 300);
}

#[test]
fn the_open_check_covers_changed_records_and_the_full_check_covers_the_run_too() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path().join("db"), KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    for id in 0..50 {
        tx.put("items", row(id, id)).unwrap();
    }
    tx.commit("load").unwrap();
    db.checkpoint(&session).unwrap();
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(100, 1)).unwrap();
    tx.commit("change").unwrap();
    db.check_changes().unwrap();
    db.check_integrity().unwrap();
    // Damage the changed record's stored derived entries: the open check must see it.
    {
        let mut inner = db.inner.lock().unwrap();
        let mut next = (*inner.state).clone();
        let (identity, record) = next.records.changed().next().unwrap();
        let mut damaged = (*record).clone();
        damaged
            .derived
            .ordered
            .push("not derived from the row".into());
        next.records.insert(identity, Arc::new(damaged)).unwrap();
        inner.state = Arc::new(next);
    }
    assert!(matches!(db.check_changes(), Err(Error::Corruption)));
    assert!(matches!(db.check_integrity(), Err(Error::Corruption)));
}
