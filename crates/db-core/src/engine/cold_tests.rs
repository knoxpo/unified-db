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

#[test]
fn derived_entries_saved_with_a_run_and_replayed_equal_a_fresh_derivation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("docs");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let docs = || {
        let mut t = Table::new(
            "docs",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "title".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        );
        t.indexes.push(OrderedIndex {
            name: "by_title".into(),
            columns: vec!["title".into()],
            unique: false,
            state: IndexState::Ready,
        });
        t
    };
    let doc = |id: i64, title: &str| {
        Row::from([
            ("id".into(), Value::Int(id)),
            ("title".into(), Value::Text(title.into())),
        ])
    };
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(docs()).unwrap();
    tx.create_search_index("docs", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    tx.create_table(table("cache", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in 0..400 {
        tx.put("docs", doc(id, &format!("cotton shirt {id}")))
            .unwrap();
    }
    tx.commit("load").unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in 0..5 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache").unwrap();
    db.checkpoint(&session).unwrap();
    // Changes in the log over the run: an update that changes index and search terms, a
    // delete, an insert.
    let mut tx = db.begin(&session).unwrap();
    tx.put("docs", doc(7, "linen trousers")).unwrap();
    tx.delete("docs", &vec![Value::Int(8)]).unwrap();
    tx.put("docs", doc(1000, "linen scarf")).unwrap();
    tx.commit("changes").unwrap();
    let search = |db: &Database| {
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        let hits: Vec<_> = tx
            .search("docs", "text", "linen", 10)
            .unwrap()
            .hits
            .into_iter()
            .map(|h| h.key)
            .collect();
        let titled = tx
            .lookup_index("docs", "by_title", &vec![Value::Text("linen scarf".into())])
            .unwrap()
            .rows
            .len();
        (hits, titled)
    };
    let before = search(&db);
    assert_eq!(before.0.len(), 2);
    // The counts kept as records change equal a fresh count.
    db.check_integrity().unwrap();
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    db.check_integrity().unwrap();
    assert_eq!(search(&db), before);
}

fn run_sizes(db: &Database) -> Vec<u64> {
    let inner = db.inner.lock().unwrap();
    inner
        .state
        .records
        .runs()
        .iter()
        .map(|run| run.entries())
        .collect()
}

#[test]
fn merge_policy_grows_runs_geometrically_and_stays_within_the_bound() {
    // A small change over a large run leaves the large run alone.
    let tiered =
        |changes, runs: &[u64]| runs_to_merge(changes, runs, runs.len(), storage::MAX_RUNS);
    assert_eq!(tiered(10, &[1_000]), 0);
    // Comparable sizes merge, and the merged size carries on down the tiers.
    assert_eq!(tiered(10, &[20, 40, 1_000]), 2);
    assert_eq!(tiered(10, &[30, 1_000]), 0);
    // At the bound, enough runs merge to keep room for the new one.
    let full: Vec<u64> = (0..storage::MAX_RUNS as u32)
        .map(|i| 1_000 * 4u64.pow(i))
        .collect();
    assert_eq!(tiered(1, &full), 1);
    // Only the runs it may take: none while a merge has the older ones, below the bound.
    assert_eq!(runs_to_merge(1, &[], full.len() - 1, storage::MAX_RUNS), 0);
    // A background merge waits for a full tier of like-sized runs, and takes every newer
    // run with it.
    assert_eq!(tiers_to_merge(&[100, 100, 100], 4, 16), 0);
    assert_eq!(tiers_to_merge(&[100, 90, 120, 100, 400], 4, 16), 4);
    assert_eq!(tiers_to_merge(&[100, 400, 380, 410, 420, 9_000], 4, 16), 5);
    assert_eq!(tiers_to_merge(&[100, 400, 380, 410, 9_000], 4, 16), 0);
    // With no tier full, enough to leave fewer runs than the bound.
    let spread: Vec<u64> = (0..16).map(|i| 3u64.pow(i)).collect();
    assert_eq!(tiers_to_merge(&spread, 4, 16), 2);
    // Simulated checkpoints of changes of varying size, each writing only its changes, then
    // a merge of the newest runs: runs stay below the bound, and each entry is rewritten
    // about once a tier (log4 of 1,000 is 5), where merging whenever the next run is at most
    // twice the merged size wrote each about 6.8 times.
    let mut runs: Vec<u64> = Vec::new();
    let mut rewritten = 0;
    for i in 0..1_000u64 {
        let changes = 80 + i * 7_919 % 41;
        runs.insert(0, changes);
        rewritten += changes;
        let k = tiers_to_merge(&runs, MERGE_FAN_IN, MERGE_RUNS);
        if k >= 2 {
            let merged = runs[..k].iter().sum::<u64>();
            rewritten += merged;
            runs.splice(..k, [merged]);
        }
        assert!(runs.len() < MERGE_RUNS);
    }
    let written: u64 = runs.iter().sum();
    assert!(rewritten <= written * 5, "rewrote {rewritten} of {written}");
}

#[test]
fn tiered_checkpoints_write_only_changes_and_keep_deletes_hidden() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    let mut model = BTreeMap::new();
    for id in 0..2_000 {
        tx.put("items", row(id, id)).unwrap();
        model.insert(id, id);
    }
    tx.commit("load").unwrap();
    db.checkpoint(&session).unwrap();
    // Runs also hold each durable commit's receipt: 2,000 rows and the load's receipt (a
    // schema-only commit writes no durable row, so its receipt stays in memory).
    assert_eq!(run_sizes(&db), vec![2_001]);
    // A small change becomes a small newer run; the large run is not rewritten.
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(5, -5)).unwrap();
    tx.delete("items", &vec![Value::Int(6)]).unwrap();
    tx.commit("small").unwrap();
    model.insert(5, -5);
    model.remove(&6);
    db.checkpoint(&session).unwrap();
    assert_eq!(
        run_sizes(&db),
        vec![3, 2_001],
        "an update, a tombstone and a receipt"
    );
    assert_eq!(stored(&db, "items"), model);
    let mut tx = db.begin(&session).unwrap();
    assert!(tx.get("items", &vec![Value::Int(6)]).unwrap().is_none());
    assert_eq!(
        tx.get("items", &vec![Value::Int(5)])
            .unwrap()
            .unwrap()
            .values()["v"],
        Value::Int(-5)
    );
    drop(tx);
    // Many seeded rounds of changes: contents always match the model, across reopens, and
    // the runs stay within the bound.
    let mut seed = 0x9e37_79b9_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut db = db;
    // Durable commits so far, each leaving a receipt in a run: the load and the small change.
    let mut receipts = 2u64;
    for round in 0..40 {
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        let operations = next() % 60;
        receipts += u64::from(operations > 0);
        for _ in 0..operations {
            let id = (next() % 2_500) as i64;
            if next() % 3 == 0 {
                tx.delete("items", &vec![Value::Int(id)]).unwrap();
                model.remove(&id);
            } else {
                let v = (next() % 1_000) as i64;
                tx.put("items", row(id, v)).unwrap();
                model.insert(id, v);
            }
        }
        tx.commit(format!("round-{round}")).unwrap();
        db.checkpoint(&session).unwrap();
        assert!(run_sizes(&db).len() <= storage::MAX_RUNS);
        assert_eq!(stored(&db, "items"), model, "round {round}");
        if round % 7 == 0 {
            drop(db);
            db = Database::open(&path, KEY).unwrap();
            assert_eq!(stored(&db, "items"), model, "reopen after round {round}");
        }
    }
    db.check_integrity().unwrap();
    // Obsolete runs are removed: only the ones the manifest names remain on disk.
    let on_disk = std::fs::read_dir(path.join("runs"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".run")
        })
        .count();
    assert_eq!(on_disk, run_sizes(&db).len());
    // A key rotation merges every run into one, with no tombstones left.
    let session = db.admin_session("tenant");
    db.rotate_key(&session, [23; 32]).unwrap();
    // The rows and the durable receipts (all still live).
    assert_eq!(run_sizes(&db), vec![model.len() as u64 + receipts]);
    drop(db);
    let db = Database::open(&path, [23; 32]).unwrap();
    assert_eq!(stored(&db, "items"), model);
}

#[test]
fn a_key_rotation_with_no_runs_still_moves_the_snapshot_to_the_new_key() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    // No commit at all: any durable commit leaves a receipt, which a run would hold.
    db.rotate_key(&session, [24; 32]).unwrap();
    assert!(run_sizes(&db).is_empty());
    drop(db);
    assert!(
        Database::open(&path, KEY).is_err(),
        "the old key no longer opens it"
    );
    Database::open(&path, [24; 32]).unwrap();
}

fn admitted(db: &Database) -> usize {
    memory_bytes(&db.inner.lock().unwrap().state)
}

#[test]
fn admission_counts_memory_not_rows_written_out_to_runs() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let limits = Limits {
        instance_bytes: Some(512 << 10),
        ..Limits::default()
    };
    let db = Database::open(&path, KEY)
        .unwrap()
        .with_limits(limits.clone());
    let session = db.admin_session("tenant");
    let mut indexed = table("items", StoragePolicy::Durable);
    indexed.indexes.push(OrderedIndex {
        name: "by_v".into(),
        columns: vec!["v".into()],
        unique: false,
        state: IndexState::Ready,
    });
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(indexed.clone()).unwrap();
    let mut cache = table("cache", StoragePolicy::MemoryOnly);
    cache.indexes = indexed.indexes.clone();
    tx.create_table(cache).unwrap();
    tx.commit("schema").unwrap();
    // Each chunk fits the budget while in memory; ten chunks are far over it.
    let load = |db: &Database, chunk: i64| {
        let mut tx = db.begin(&session).unwrap();
        for id in chunk * 100..(chunk + 1) * 100 {
            tx.put("items", row(id, id)).unwrap();
        }
        tx.commit(format!("load-{chunk}"))
    };
    for chunk in 0..10 {
        load(&db, chunk).unwrap();
        db.checkpoint(&session).unwrap();
    }
    assert_eq!(stored(&db, "items").len(), 1_000);
    let resident = admitted(&db);
    assert_eq!(
        resident, 0,
        "rows and their index entries in runs cost nothing"
    );
    // The same rows held in memory are refused: the budget is real.
    let mut tx = db.begin(&session).unwrap();
    let refused = (|| {
        for id in 10_000..11_000 {
            tx.put("items", row(id, id))?;
        }
        tx.commit("too-much")
    })();
    assert!(
        matches!(refused, Err(Error::ResourceLimit(_))),
        "{refused:?}"
    );
    // Memory-only rows and their index entries never leave memory, so a checkpoint does
    // not free them.
    let mut tx = db.begin(&session).unwrap();
    for id in 0..100 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache").unwrap();
    let with_cache = admitted(&db);
    // Overwriting rows in memory replaces their cost rather than adding to it.
    let mut tx = db.begin(&session).unwrap();
    for id in 0..100 {
        tx.put("cache", row(id, id + 1)).unwrap();
    }
    tx.commit("cache-again").unwrap();
    assert_eq!(admitted(&db), with_cache);
    db.checkpoint(&session).unwrap();
    assert_eq!(admitted(&db), with_cache);
    db.check_integrity().unwrap();
    // Reopen holds nothing of the durable part in memory.
    drop(db);
    let db = Database::open(&path, KEY).unwrap().with_limits(limits);
    assert_eq!(admitted(&db), resident);
    db.check_integrity().unwrap();
    // Expiry deadlines are held beside the rows and count too.
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    for id in 0..100 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache-3").unwrap();
    let before = admitted(&db);
    let mut tx = db.begin(&session).unwrap();
    for id in 0..100 {
        tx.expire("cache", &vec![Value::Int(id)], Some(3_600_000))
            .unwrap();
    }
    tx.commit("expire").unwrap();
    assert!(admitted(&db) >= before + 100 * 128);
}

/// Commits rows until one starts a background checkpoint; returns the next free id.
fn load_until_checkpoint_starts(
    db: &Database,
    session: &Session,
    model: &mut BTreeMap<i64, i64>,
) -> i64 {
    let mut id = 0;
    while db.inner.lock().unwrap().checkpoint.is_none() {
        assert!(id < 10_000, "no background checkpoint started");
        let mut tx = db.begin(session).unwrap();
        tx.put("items", row(id, id)).unwrap();
        tx.commit(format!("load-{id}")).unwrap();
        model.insert(id, id);
        id += 1;
    }
    id
}

fn wait_for_checkpoint_files(db: &Database) {
    for _ in 0..10_000 {
        let inner = db.inner.lock().unwrap();
        if inner
            .checkpoint
            .as_ref()
            .is_none_or(|job| job.work.is_finished())
        {
            return;
        }
        drop(inner);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("background checkpoint never finished");
}

/// Changes made while a checkpoint is in flight, over records it is writing out: an update,
/// a delete of a record no run holds yet (so memory has no tombstone for it), an insert and
/// a memory-only row.
fn change_during_checkpoint(db: &Database, session: &Session, model: &mut BTreeMap<i64, i64>) {
    let mut tx = db.begin(session).unwrap();
    tx.put("items", row(0, -1)).unwrap();
    tx.delete("items", &vec![Value::Int(1)]).unwrap();
    tx.put("items", row(50_000, 7)).unwrap();
    tx.commit("during").unwrap();
    let mut tx = db.begin(session).unwrap();
    tx.put("cache", row(1, 1)).unwrap();
    tx.commit("during-cache").unwrap();
    model.insert(0, -1);
    model.remove(&1);
    model.insert(50_000, 7);
}

fn items_and_cache(db: &Database, session: &Session) {
    let mut tx = db.begin(session).unwrap();
    tx.create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    tx.create_table(table("cache", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.commit("schema").unwrap();
}

#[test]
fn commits_go_on_during_a_background_checkpoint_and_keep_their_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    items_and_cache(&db, &session);
    let writing = db.checkpoint_gate.write().unwrap();
    let mut model = BTreeMap::new();
    load_until_checkpoint_starts(&db, &session, &mut model);
    change_during_checkpoint(&db, &session, &mut model);
    assert!(
        db.inner.lock().unwrap().checkpoint.is_some(),
        "commits do not wait for the checkpoint"
    );
    assert_eq!(stored(&db, "items"), model);
    drop(writing);
    wait_for_checkpoint_files(&db);
    // The next leader installs it.
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(60_000, 8)).unwrap();
    tx.commit("after").unwrap();
    model.insert(60_000, 8);
    {
        let inner = db.inner.lock().unwrap();
        assert!(inner.checkpoint.is_none());
        assert_eq!(inner.store.as_ref().unwrap().run_count(), 1);
    }
    // Only what changed after it began stays in memory: four records (one a tombstone),
    // the memory-only row.
    assert_eq!(hot(&db), 5);
    assert_eq!(stored(&db, "items"), model);
    assert_eq!(stored(&db, "cache").len(), 1);
    db.check_integrity().unwrap();
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    assert_eq!(stored(&db, "items"), model);
    db.check_integrity().unwrap();
}

#[test]
fn a_background_checkpoint_that_fails_to_install_leaves_both_logs_to_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    items_and_cache(&db, &session);
    db.inject_storage_fault(Some(storage::FaultPoint::BeforeManifestInstall))
        .unwrap();
    let writing = db.checkpoint_gate.write().unwrap();
    let mut model = BTreeMap::new();
    let next = load_until_checkpoint_starts(&db, &session, &mut model);
    change_during_checkpoint(&db, &session, &mut model);
    drop(writing);
    wait_for_checkpoint_files(&db);
    // The leader trips the fault installing it: writes stop, nothing acknowledged is lost.
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(next, 0)).unwrap();
    assert!(matches!(
        tx.commit("refused"),
        Err(Error::StorageUnavailable)
    ));
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    assert_eq!(stored(&db, "items"), model);
    db.check_integrity().unwrap();
}

/// Every index entry the records hold, derived from scratch with no run under it.
fn entries_from_scratch(state: &State) -> Access {
    let mut derived = Vec::new();
    for entry in state.records.iter() {
        let (k, r) = entry.unwrap();
        if let Some(t) = state.tables.get(&r.table) {
            visit_access_keys(t, &r, state.text_postings, |key| {
                derived.push((key, k.clone()))
            });
        }
    }
    shared_state::rederived(&[], derived).unwrap()
}

/// Fails if any run holds a key of a memory-only table: a record, a hidden record or an
/// index entry.
fn assert_no_memory_only_key_in_runs(db: &Database) {
    let inner = db.inner.lock().unwrap();
    let memory_only = memory_only_tables(&inner.state);
    assert!(!memory_only.is_empty());
    for run in inner.state.records.runs() {
        for entry in run.range_bounds(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded) {
            let (key, _) = entry.unwrap();
            let identity = match key.strip_prefix(ENTRY_PREFIX) {
                Some(pair) => shared_state::pair_record(pair).to_owned(),
                None if key.starts_with(shared_state::RECEIPT_PREFIX) => continue,
                None => key.clone(),
            };
            let table = identity_table(&identity).unwrap();
            assert!(!memory_only.contains(&table), "{key} reached a run");
        }
    }
}

fn by_v() -> OrderedIndex {
    OrderedIndex {
        name: "by_v".into(),
        columns: vec!["v".into()],
        unique: false,
        state: IndexState::Ready,
    }
}

#[test]
fn index_entries_live_in_runs_and_keep_lookups_and_constraints_exact() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut items = table("items", StoragePolicy::Durable);
    items.indexes.push(by_v());
    items.unique.push(vec!["v".into()]);
    let mut cache = table("cache", StoragePolicy::MemoryOnly);
    cache.indexes.push(by_v());
    let mut refs = table("refs", StoragePolicy::Durable);
    refs.foreign_keys.push(ForeignKey {
        columns: vec!["v".into()],
        parent_table: "items".into(),
        parent_columns: vec!["v".into()],
        on_delete: Default::default(),
    });
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(items).unwrap();
    tx.create_table(cache).unwrap();
    tx.create_table(refs).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    for id in 0..500 {
        tx.put("items", row(id, id * 2)).unwrap();
    }
    tx.commit("items").unwrap();
    let cached = |db: &Database, base: i64| {
        let mut tx = db.begin(&session).unwrap();
        for id in 0..50 {
            tx.put("cache", row(id, base + id)).unwrap();
        }
        tx.commit(format!("cache-{base}")).unwrap();
    };
    cached(&db, 0);
    db.checkpoint(&session).unwrap();
    // Only memory-only rows' entries stay in memory.
    {
        let inner = db.inner.lock().unwrap();
        let memory_only = memory_only_tables(&inner.state);
        let hot: Vec<_> = inner.state.access.hot_entries().collect();
        assert_eq!(hot.len(), 50);
        for (pair, held) in hot {
            assert!(held);
            let table = identity_table(shared_state::pair_record(pair)).unwrap();
            assert!(memory_only.contains(&table));
        }
    }
    // Changes over the runs: a removal, a changed key, a new row, memory-only overwrites
    // and a memory-only removal.
    let mut tx = db.begin(&session).unwrap();
    tx.delete("items", &vec![Value::Int(5)]).unwrap();
    tx.put("items", row(6, 13)).unwrap();
    tx.put("items", row(9_000, 10_001)).unwrap();
    tx.commit("changes").unwrap();
    cached(&db, 100);
    let mut tx = db.begin(&session).unwrap();
    tx.delete("cache", &vec![Value::Int(0)]).unwrap();
    tx.commit("cache-delete").unwrap();
    let check = |db: &Database| {
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        let count = |tx: &mut Transaction, table: &str, v: i64| {
            tx.lookup_index(table, "by_v", &vec![Value::Int(v)])
                .unwrap()
                .rows
                .len()
        };
        assert_eq!(
            count(&mut tx, "items", 10),
            0,
            "a removed row's entry is hidden"
        );
        assert_eq!(
            count(&mut tx, "items", 12),
            0,
            "a changed row's old entry is hidden"
        );
        assert_eq!(count(&mut tx, "items", 13), 1);
        assert_eq!(count(&mut tx, "items", 14), 1, "read from the run");
        assert_eq!(count(&mut tx, "items", 10_001), 1);
        assert_eq!(count(&mut tx, "cache", 120), 1, "memory-only entries stay");
        assert_eq!(count(&mut tx, "cache", 20), 0);
        assert_eq!(count(&mut tx, "cache", 100), 0, "a removed memory-only row");
        let ranged = tx
            .range_index(
                "items",
                "by_v",
                &vec![],
                Some((&Value::Int(8), true)),
                Some((&Value::Int(20), true)),
            )
            .unwrap()
            .rows
            .len();
        // 8, 12 and 10 gone, 13 added: 8, 13, 14, 16, 18, 20.
        assert_eq!(ranged, 6);
        // The unique claim held in a run refuses a duplicate; a freed one admits it.
        let duplicate = (|| {
            tx.put("items", row(7_000, 14))?;
            Ok::<_, Error>(())
        })();
        assert!(matches!(duplicate, Err(Error::Constraint)), "{duplicate:?}");
        drop(tx);
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        tx.put("items", row(7_001, 12)).unwrap();
        // A foreign key on a unique column finds its parent entry in the run.
        tx.put("refs", row(1, 16)).unwrap();
        assert!(matches!(tx.put("refs", row(2, 17)), Err(Error::Constraint)));
        drop(tx);
        let inner = db.inner.lock().unwrap();
        assert_eq!(inner.state.access, entries_from_scratch(&inner.state));
    };
    check(&db);
    db.check_integrity().unwrap();
    db.checkpoint(&session).unwrap();
    check(&db);
    assert_no_memory_only_key_in_runs(&db);
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    db.check_integrity().unwrap();
    let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
    let hit = tx
        .lookup_index("items", "by_v", &vec![Value::Int(14)])
        .unwrap();
    assert_eq!(hit.rows.len(), 1);
}

#[test]
fn a_schema_change_over_runs_hides_entries_no_record_holds() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut items = table("items", StoragePolicy::Durable);
    items.indexes.push(by_v());
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(items).unwrap();
    for id in 0..300 {
        tx.put("items", row(id, id)).unwrap();
    }
    tx.commit("load").unwrap();
    db.checkpoint(&session).unwrap();
    let mut tx = db.begin(&session).unwrap();
    tx.drop_index("items", "by_v").unwrap();
    tx.commit("drop").unwrap();
    let mut tx = db.begin(&session).unwrap();
    let mut by_w = by_v();
    by_w.name = "by_w".into();
    tx.create_index("items", by_w).unwrap();
    tx.commit("create").unwrap();
    let same = |db: &Database| {
        let inner = db.inner.lock().unwrap();
        assert_eq!(inner.state.access, entries_from_scratch(&inner.state));
    };
    same(&db);
    db.checkpoint(&session).unwrap();
    same(&db);
    assert_eq!(admitted(&db), 0, "the rebuilt entries went to the run");
    drop(db);
    let db = Database::open(&path, KEY).unwrap();
    db.check_integrity().unwrap();
    same(&db);
    let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
    let hit = tx
        .lookup_index("items", "by_w", &vec![Value::Int(7)])
        .unwrap();
    assert_eq!(hit.rows.len(), 1);
}

#[test]
fn a_memory_layer_grown_by_durable_commits_starts_a_checkpoint_before_the_log_does() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = Database::open(&path, KEY).unwrap();
    let session = db.admin_session("tenant");
    let mut items = table("items", StoragePolicy::Durable);
    items.indexes.push(by_v());
    let mut cache = table("cache", StoragePolicy::MemoryOnly);
    cache.indexes.push(by_v());
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(items).unwrap();
    tx.create_table(cache).unwrap();
    tx.commit("schema").unwrap();
    // Memory-only rows never leave memory: they never count toward the trigger.
    let mut tx = db.begin(&session).unwrap();
    for id in 0..20_000 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache").unwrap();
    assert_eq!(db.inner.lock().unwrap().layer_since_checkpoint, 0);
    // Few large durable commits: far fewer than 64, and less log than the layer budget.
    let trigger = db.limits.budget().layer;
    let mut commits = 0;
    let mut id = 0;
    let (mut wal, mut layer) = (0, 0);
    while db.inner.lock().unwrap().checkpoint.is_none() {
        {
            let inner = db.inner.lock().unwrap();
            (wal, layer) = (inner.wal_since_checkpoint, inner.layer_since_checkpoint);
        }
        let mut tx = db.begin(&session).unwrap();
        for _ in 0..20_000 {
            tx.put("items", row(id, id)).unwrap();
            id += 1;
        }
        tx.commit(format!("load-{commits}")).unwrap();
        commits += 1;
        assert!(commits < 64, "no checkpoint started");
    }
    // The commit that started it took the layer past the trigger; the log was far short.
    assert!(layer > 0 && layer < trigger, "{layer}");
    assert!(wal < trigger / 2, "{wal}");
    assert_eq!(db.inner.lock().unwrap().layer_since_checkpoint, 0);
    wait_for_checkpoint_files(&db);
    let mut tx = db.begin(&session).unwrap();
    tx.put("items", row(id, id)).unwrap();
    tx.commit("after").unwrap();
    assert_eq!(stored(&db, "items").len() as i64, id + 1);
    assert_eq!(stored(&db, "cache").len(), 20_000);
    db.check_integrity().unwrap();
}

/// Durable commits of 1,000 rows each until a background checkpoint starts; how many.
fn commits_until_checkpoint(db: &Database, session: &Session) -> usize {
    let mut commits = 0;
    while db.inner.lock().unwrap().checkpoint.is_none() && commits < 64 {
        let mut tx = db.begin(session).unwrap();
        for i in 0..1_000 {
            let id = (commits * 1_000 + i) as i64;
            tx.put("items", row(id, id)).unwrap();
        }
        tx.commit(format!("load-{commits}")).unwrap();
        commits += 1;
    }
    commits
}

#[test]
fn one_memory_budget_sizes_the_checkpoint_layer_and_admission() {
    let directory = tempfile::tempdir().unwrap();
    let limits = Limits {
        memory_bytes: Some(48 << 20),
        ..Limits::default()
    };
    let budget = limits.budget();
    assert_eq!(budget.layer, 4 << 20);
    let small = Database::open(directory.path().join("small"), KEY)
        .unwrap()
        .with_limits(limits);
    let session = small.admin_session("tenant");
    items_and_cache(&small, &session);
    let early = commits_until_checkpoint(&small, &session);
    // The same load at the default budget runs far longer before its first checkpoint.
    let default = Database::open(directory.path().join("default"), KEY).unwrap();
    let default_session = default.admin_session("tenant");
    items_and_cache(&default, &default_session);
    let late = commits_until_checkpoint(&default, &default_session);
    assert!(
        early * 4 <= late,
        "small budget {early} commits, default {late}"
    );
    // Memory-only rows are refused once they pass the admission share, which the default
    // budget would still admit.
    let mut refused = None;
    for round in 0..64 {
        let mut tx = small.begin(&session).unwrap();
        for i in 0..1_000 {
            let id = round * 1_000 + i;
            tx.put("cache", row(id, id)).unwrap();
        }
        if let Err(error) = tx.commit(format!("cache-{round}")) {
            refused = Some((round, error));
            break;
        }
    }
    let (round, error) = refused.expect("admission never refused");
    assert!(matches!(error, Error::ResourceLimit(_)), "{error:?}");
    assert!(admitted(&small) <= budget.admission);
    let mut tx = default.begin(&default_session).unwrap();
    for id in 0..(round + 1) * 1_000 {
        tx.put("cache", row(id, id)).unwrap();
    }
    tx.commit("cache").unwrap();
    // The process caches follow the last limits set; put the defaults back for other tests.
    storage::runs::set_cache_budgets(&Limits::default().budget());
}

/// Commits rows from `*id` on, 200 a commit over 20,000 keys, until `done` holds of the store's state.
fn load_until(
    db: &Database,
    session: &Session,
    model: &mut BTreeMap<i64, i64>,
    id: &mut i64,
    done: impl Fn(&Inner) -> bool,
) {
    while !done(&db.inner.lock().unwrap()) {
        assert!(
            *id < 200_000,
            "the store never reached the state waited for"
        );
        let mut tx = db.begin(session).unwrap();
        // Keys cycle, so later commits update rows older runs hold, within the scan cap.
        for _ in 0..200 {
            tx.put("items", row(*id % 20_000, *id)).unwrap();
            model.insert(*id % 20_000, *id);
            *id += 1;
        }
        tx.commit(format!("load-{id}")).unwrap();
    }
}

#[test]
fn checkpoints_go_on_while_a_merge_of_older_runs_is_written() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    // A 1 MiB checkpoint layer: a checkpoint every few commits.
    let limits = Limits {
        memory_bytes: Some(12 << 20),
        ..Limits::default()
    };
    let db = Database::open(&path, KEY)
        .unwrap()
        .with_limits(limits.clone());
    let session = db.admin_session("tenant");
    items_and_cache(&db, &session);
    let merging = db.merge_gate.write().unwrap();
    let (mut model, mut id) = (BTreeMap::new(), 0);
    load_until(&db, &session, &mut model, &mut id, |inner| {
        inner.merge.is_some()
    });
    let runs_at_start = db.inner.lock().unwrap().store.as_ref().unwrap().run_count();
    // Changes over records the merge is rewriting, then enough load for several checkpoints.
    change_during_checkpoint(&db, &session, &mut model);
    load_until(&db, &session, &mut model, &mut id, |inner| {
        inner.checkpoint.is_none() && inner.store.as_ref().unwrap().run_count() >= runs_at_start + 3
    });
    assert!(
        db.inner.lock().unwrap().merge.is_some(),
        "checkpoints were installed without waiting for the merge"
    );
    assert_eq!(stored(&db, "items"), model);
    drop(merging);
    // A leader installs the merge once it is written; the checkpoints' runs stay in front.
    let before = db.inner.lock().unwrap().store.as_ref().unwrap().run_count();
    load_until(&db, &session, &mut model, &mut id, |inner| {
        inner.merge.is_none() && inner.store.as_ref().unwrap().run_count() < before
    });
    {
        let inner = db.inner.lock().unwrap();
        let store = inner.store.as_ref().unwrap();
        assert_eq!(inner.state.records.runs().len(), store.run_count());
        assert!(store.run_count() <= storage::MAX_RUNS);
    }
    assert_eq!(stored(&db, "items"), model);
    assert_eq!(stored(&db, "cache").len(), 1);
    assert_no_memory_only_key_in_runs(&db);
    db.check_integrity().unwrap();
    drop(db);
    // The merged runs' files are gone, and the generation reads the same after a reopen.
    let db = Database::open(&path, KEY).unwrap();
    assert_eq!(stored(&db, "items"), model);
    db.check_integrity().unwrap();
    let named = db.inner.lock().unwrap().store.as_ref().unwrap().run_count();
    let files = std::fs::read_dir(path.join("runs"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().extension() == Some("run".as_ref()))
        .count();
    assert_eq!(files, named);
    assert_eq!(std::fs::read_dir(path.join("merge")).unwrap().count(), 0);
    storage::runs::set_cache_budgets(&Limits::default().budget());
}
