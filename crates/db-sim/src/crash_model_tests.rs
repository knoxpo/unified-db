//! Crash model: seeded workloads run on a simulated disk that crashes at a random I/O
//! operation, losing unsynced bytes and directory entries and tearing unsynced sectors.
//! After every reopen, every acknowledged commit is present, no refused commit is, at most
//! the one commit of unknown outcome may be present (whole or not at all), and memory-only
//! rows are gone. The oracle is a plain `BTreeMap`; it shares no code with the engine.
use crate::Seeded;
use db_core::{
    AuditPolicy, Column, DataType, Database, Error, Row, StoragePolicy, Table, Value,
    storage::{FileSystem, SimFs},
};
use std::{collections::BTreeMap, path::Path, sync::Arc};

const KEY: [u8; 32] = [0x41; 32];
/// Seeds per run; each crashes at a different point. Raise with `CRASH_MODEL_SEEDS`.
const DEFAULT_SEEDS: u64 = 400;

type Model = BTreeMap<i64, i64>;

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

/// One transaction's effect on the durable table: `Some(v)` puts, `None` deletes.
type Change = Vec<(i64, Option<i64>)>;

fn apply(model: &mut Model, change: &Change) {
    for (id, value) in change {
        match value {
            Some(v) => model.insert(*id, *v),
            None => model.remove(id),
        };
    }
}

fn stored(db: &Database) -> Model {
    let mut tx = db.begin(&db.admin_session("crash")).unwrap();
    tx.scan("items")
        .unwrap()
        .rows
        .into_iter()
        .map(|labeled| {
            let row = labeled.values();
            let int = |name: &str| match row[name] {
                Value::Int(n) => n,
                ref other => panic!("unexpected {other:?}"),
            };
            (int("id"), int("v"))
        })
        .collect()
}

struct Outcome {
    acknowledged: Model,
    unknown: Option<Change>,
}

/// Runs the workload until it ends or the disk dies. Every commit is classified by its
/// reply only: success, unknown, or refused.
fn workload(
    db: &Database,
    random: &mut Seeded,
    model: &mut Model,
    acknowledged: &mut Vec<String>,
    background: bool,
) -> Option<Change> {
    let session = db.admin_session("crash");
    // Half the seeds checkpoint about every third step, so runs pile up and merge often.
    // Background seeds never checkpoint themselves: they commit long enough for the
    // engine to start checkpoints on its own thread while commits go on into a new log.
    let (choices, steps) = if background {
        (10, 400)
    } else if random.choose(2) == 0 {
        (10, 80)
    } else {
        (3, 80)
    };
    for step in 0..steps {
        let choice = random.choose(choices);
        if choice == 0 && !background {
            // A checkpoint writes the changes as a run (merging runs) and starts a new log.
            let _ = db.checkpoint(&session);
            continue;
        }
        let Ok(mut tx) = db.begin(&session) else {
            return None;
        };
        if choice == 1 {
            // Memory-only rows must never come back after a crash.
            let _ = tx.put("cache", row(step, step));
            match tx.commit(format!("cache-{step}")) {
                Err(Error::CommitUnknown) => return None,
                _ => continue,
            }
        }
        let mut change = Change::new();
        for _ in 0..1 + random.choose(4) {
            let id = random.choose(24) as i64;
            if random.choose(4) == 0 {
                if tx.delete("items", &vec![Value::Int(id)]).is_err() {
                    break;
                }
                change.push((id, None));
            } else {
                let v = random.next_u64() as i64 % 1_000_000;
                if tx.put("items", row(id, v)).is_err() {
                    break;
                }
                change.push((id, Some(v)));
            }
        }
        match tx.commit(format!("step-{step}")) {
            Ok(_) => {
                apply(model, &change);
                acknowledged.push(format!("step-{step}"));
            }
            Err(Error::CommitUnknown) => return Some(change),
            // Refused before any byte of it could reach the disk.
            Err(_) => {}
        }
    }
    None
}

/// How a cycle ended.
struct Ending {
    /// The disk died during the workload.
    died: bool,
    /// A commit was left of unknown outcome.
    unknown: bool,
    /// The disk died while a sealed log was still live beside the current one: a background
    /// checkpoint was in flight or not yet installed (or its log not yet removed).
    two_logs: bool,
}

fn cycle(seed: u64, background: bool) -> Ending {
    let mut random = Seeded::new(seed);
    let disk = SimFs::new();
    let path = Path::new("/data/db");
    let db = Database::open_in(Arc::new(disk.clone()), path, KEY).unwrap();
    let session = db.admin_session("crash");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    setup
        .create_table(table("cache", StoragePolicy::MemoryOnly))
        .unwrap();
    if random.choose(2) == 0 {
        // Half the seeds also write an audit event per commit, synced beside the log.
        setup.set_audit_policy(AuditPolicy::AllCommits).unwrap();
    }
    setup.commit("setup").unwrap();
    // The disk dies at a random later operation: every write, sync, rename or removal
    // from there on fails, as after a power cut.
    let span = if background { 1800 } else { 600 };
    let crash_at = disk.operations() + 1 + random.choose(span) as u64;
    disk.fail_from(Some(crash_at));
    let mut acknowledged = Model::new();
    let mut requests = Vec::new();
    let unknown = workload(
        &db,
        &mut random,
        &mut acknowledged,
        &mut requests,
        background,
    );
    let outcome = Outcome {
        acknowledged,
        unknown,
    };
    // Logs live when the disk died: a removed log may come back after the crash, as its
    // removal is not synced at once.
    let logs = disk.list(&path.join("wal")).map_or(0, |names| names.len());
    drop(db);
    let mut tears = Seeded::new(seed ^ 0x5eed);
    let after = disk.crash(|_, _| tears.choose(3) == 0);
    let fs: Arc<dyn FileSystem> = Arc::new(after);
    let reopened = Database::open_in(fs.clone(), path, KEY).unwrap_or_else(|error| {
        let store = db_core::storage::Store::open_in(fs.clone(), path, KEY).err();
        let audit = fs.exists(&path.join("audit"));
        panic!("seed {seed}: reopen failed: {error:?}; data store: {store:?}; audit dir {audit}")
    });
    let recovered = stored(&reopened);
    let mut with_unknown = outcome.acknowledged.clone();
    if let Some(change) = &outcome.unknown {
        apply(&mut with_unknown, change);
    }
    assert!(
        recovered == outcome.acknowledged || recovered == with_unknown,
        "seed {seed} (crash at operation {crash_at}): recovered {recovered:?}, \
         acknowledged {:?}, unknown {:?}",
        outcome.acknowledged,
        outcome.unknown
    );
    let mut tx = reopened.begin(&reopened.admin_session("crash")).unwrap();
    assert!(
        tx.scan("cache").unwrap().rows.is_empty(),
        "seed {seed}: memory-only rows survived a crash"
    );
    // An acknowledged commit's receipt survives too, wherever merges left it.
    for request in &requests {
        let receipt = reopened.lookup_receipt(&reopened.admin_session("crash"), request);
        assert!(
            matches!(receipt, Ok(Some(_))),
            "seed {seed}: receipt of {request} lost: {receipt:?}"
        );
    }
    let died = crash_at <= disk.operations();
    Ending {
        died,
        unknown: outcome.unknown.is_some(),
        two_logs: died && logs >= 2,
    }
}

#[test]
fn every_acknowledged_commit_survives_a_crash_at_any_io_operation() {
    let seeds = std::env::var("CRASH_MODEL_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_SEEDS);
    let (mut crashed, mut unknown) = (0, 0);
    let first = std::env::var("FIRST_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    for seed in first..=seeds {
        let ending = cycle(seed, false);
        crashed += u64::from(ending.died);
        unknown += u64::from(ending.unknown);
    }
    eprintln!(
        "crash model: {seeds} seeds, {crashed} crashed mid-workload, {unknown} left a commit unknown"
    );
    // The crash points must land inside the workload, not only after it ends.
    assert!(
        crashed * 2 >= seeds,
        "only {crashed} of {seeds} seeds crashed mid-workload"
    );
    assert!(unknown > 0, "no seed exercised an unknown commit");
}

/// The same model with checkpoints the engine starts itself: the run and snapshot are written on
/// their own thread while commits go on into a new log, so the disk dies before, during or
/// after the background writes, the install, or the removal of the sealed log. All the
/// seeds: about one in seven dies with a checkpoint in flight, and fewer seeds left the
/// coverage check below at chance.
#[test]
fn every_acknowledged_commit_survives_a_crash_during_a_background_checkpoint() {
    let seeds = std::env::var("CRASH_MODEL_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_SEEDS);
    let first = std::env::var("FIRST_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let (mut crashed, mut two_logs) = (0, 0);
    for seed in first..=seeds {
        let ending = cycle(seed, true);
        crashed += u64::from(ending.died);
        two_logs += u64::from(ending.two_logs);
    }
    eprintln!(
        "background crash model: {seeds} seeds, {crashed} crashed mid-workload, \
         {two_logs} died with a sealed log beside the current one"
    );
    assert!(
        crashed * 2 >= seeds,
        "only {crashed} of {seeds} seeds crashed mid-workload"
    );
    // Some crashes must find a checkpoint started and not yet installed.
    assert!(
        two_logs * 10 >= seeds,
        "only {two_logs} of {seeds} seeds crashed during one"
    );
}

/// Many threads commit at once, so commits share group-commit batches, while the disk dies
/// at a random operation. Every acknowledged commit survives the crash, a refused one is
/// absent, and each two-row commit is present whole or not at all.
fn concurrent_cycle(seed: u64) -> usize {
    let mut random = Seeded::new(seed);
    let disk = SimFs::new();
    let path = Path::new("/data/db");
    let db = Database::open_in(Arc::new(disk.clone()), path, KEY).unwrap();
    let session = db.admin_session("crash");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("items", StoragePolicy::Durable))
        .unwrap();
    setup
        .create_table(table("cache", StoragePolicy::MemoryOnly))
        .unwrap();
    setup.commit("setup").unwrap();
    disk.fail_from(Some(disk.operations() + 1 + random.choose(300) as u64));
    let threads = 4 + random.choose(5);
    let workers: Vec<_> = (0..threads)
        .map(|t| {
            let db = db.clone();
            std::thread::spawn(move || {
                let session = db.admin_session("crash");
                let mut outcomes = Vec::new();
                for i in 0..30 {
                    let id = (t * 100 + i) as i64;
                    let Ok(mut tx) = db.begin(&session) else {
                        break;
                    };
                    if tx.put("items", row(id, id)).is_err()
                        || tx.put("items", row(id + 10_000, id)).is_err()
                    {
                        break;
                    }
                    outcomes.push((id, tx.commit(format!("c-{id}"))));
                }
                outcomes
            })
        })
        .collect();
    let outcomes: Vec<_> = workers
        .into_iter()
        .flat_map(|w| w.join().unwrap())
        .collect();
    drop(db);
    let mut tears = Seeded::new(seed ^ 0xc0ffee);
    let after = disk.crash(|_, _| tears.choose(2) == 0);
    let after: Arc<dyn FileSystem> = Arc::new(after);
    let reopened = Database::open_in(after.clone(), path, KEY).unwrap_or_else(|error| {
        let store = db_core::storage::Store::open_in(after.clone(), path, KEY).err();
        panic!("seed {seed}: reopen failed: {error:?}; data store: {store:?}")
    });
    let recovered = stored(&reopened);
    let mut acknowledged = 0;
    for (id, outcome) in &outcomes {
        let first = recovered.contains_key(id);
        let second = recovered.contains_key(&(id + 10_000));
        assert_eq!(first, second, "seed {seed}: commit {id} recovered in part");
        match outcome {
            Ok(_) => {
                acknowledged += 1;
                if !first {
                    let lost: Vec<_> = outcomes
                        .iter()
                        .filter(|(i, o)| o.is_ok() && !recovered.contains_key(i))
                        .map(|(i, _)| *i)
                        .collect();
                    let kinds: Vec<_> = outcomes
                        .iter()
                        .map(|(i, o)| {
                            format!(
                                "{i}:{}",
                                match o {
                                    Ok(r) => format!("ok{}", r.sequence),
                                    Err(Error::CommitUnknown) => "unk".into(),
                                    Err(e) => format!("{e:?}"),
                                }
                            )
                        })
                        .collect();
                    panic!(
                        "seed {seed}: acknowledged commits lost {lost:?}; recovered {} rows; outcomes {kinds:?}",
                        recovered.len()
                    );
                }
            }
            Err(Error::CommitUnknown) => {}
            Err(_) => assert!(!first, "seed {seed}: refused commit {id} recovered"),
        }
    }
    acknowledged
}

#[test]
fn concurrent_group_commits_survive_a_dying_disk() {
    let seeds = std::env::var("CRASH_MODEL_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_SEEDS / 4);
    let first = std::env::var("FIRST_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let acknowledged: usize = (first..=seeds).map(concurrent_cycle).sum();
    assert!(
        acknowledged > 0,
        "no seed acknowledged anything before the crash"
    );
}
