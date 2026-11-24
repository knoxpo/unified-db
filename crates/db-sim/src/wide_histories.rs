//! Serializability of wider histories than `mutation_histories`: 3 to 8 transactions over up
//! to 64 keys, mixing point reads, range scans (with and without limits), puts and deletes.
//! Two modes: a seeded interleaving on one thread, and real threads that commit through
//! group commit at the same time. Every history is checked by the independent serial-order
//! checker in this crate, in strict (real-time) mode; it shares no code with the engine.
use crate::{
    CheckOptions, CheckResult, History, Operation, Seeded, State, Transaction as Recorded, check,
    schedule,
};
use db_core::{Column, DataType, Database, Error, Row, StoragePolicy, Table, Transaction, Value};
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicU64, Ordering},
};

const KEY: [u8; 32] = [0x57; 32];

fn name(index: usize) -> String {
    // Zero-padded, so text order is numeric order in both the engine and the model.
    format!("k{index:02}")
}

fn setup(path: &std::path::Path, initial: &State) -> Database {
    let db = Database::open(path, KEY).unwrap();
    let session = db.admin_session("histories");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(Table::new(
        "kv",
        vec![
            Column {
                name: "k".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "v".into(),
                data_type: DataType::Int,
                nullable: false,
            },
        ],
        vec!["k".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    for (key, value) in initial {
        tx.put(
            "kv",
            Row::from([
                ("k".into(), Value::Text(key.clone())),
                ("v".into(), Value::Int(*value)),
            ]),
        )
        .unwrap();
    }
    tx.commit("setup").unwrap();
    db
}

fn value_of(row: &Row) -> i64 {
    match row["v"] {
        Value::Int(v) => v,
        ref other => panic!("unexpected {other:?}"),
    }
}

fn key_of(row: &Row) -> String {
    match &row["k"] {
        Value::Text(k) => k.clone(),
        other => panic!("unexpected {other:?}"),
    }
}

/// An operation to run, before its result is known.
#[derive(Clone, Debug)]
enum Planned {
    Read(String),
    Scan(String, String, Option<usize>),
    Write(String, Option<i64>),
}

fn plan(random: &mut Seeded, keys: usize, actor: usize) -> Vec<Planned> {
    (0..2 + random.choose(4))
        .map(|n| match random.choose(5) {
            0 | 1 => Planned::Read(name(random.choose(keys))),
            2 => {
                let a = random.choose(keys);
                let b = a + 1 + random.choose(keys.min(8));
                let limit = (random.choose(3) == 0).then(|| 1 + random.choose(3));
                Planned::Scan(name(a), name(b.min(keys)), limit)
            }
            3 => Planned::Write(name(random.choose(keys)), None),
            // Values name the writer and step, so the checker can tell writes apart.
            _ => Planned::Write(
                name(random.choose(keys)),
                Some((actor * 1000 + n) as i64 + 1),
            ),
        })
        .collect()
}

/// Runs one planned operation and records what it observed.
fn run(tx: &mut Transaction, planned: &Planned) -> Result<Operation, Error> {
    Ok(match planned {
        Planned::Read(key) => Operation::Read {
            key: key.clone(),
            observed: tx
                .get("kv", &vec![Value::Text(key.clone())])?
                .map(|row| value_of(&row.values())),
        },
        Planned::Scan(start, end, limit) => {
            let rows = tx.range(
                "kv",
                Some(&vec![Value::Text(start.clone())]),
                Some(&vec![Value::Text(end.clone())]),
                limit.unwrap_or(usize::MAX),
            )?;
            Operation::Scan {
                start: Some(start.clone()),
                end: Some(end.clone()),
                limit: *limit,
                observed: rows
                    .rows
                    .iter()
                    .map(|row| {
                        let values = row.values();
                        (key_of(&values), value_of(&values))
                    })
                    .collect(),
            }
        }
        Planned::Write(key, value) => {
            match value {
                Some(v) => tx.put(
                    "kv",
                    Row::from([
                        ("k".into(), Value::Text(key.clone())),
                        ("v".into(), Value::Int(*v)),
                    ]),
                )?,
                None => {
                    tx.delete("kv", &vec![Value::Text(key.clone())])?;
                }
            }
            Operation::Write {
                key: key.clone(),
                value: *value,
            }
        }
    })
}

fn final_state(db: &Database) -> State {
    let mut tx = db.begin(&db.admin_session("histories")).unwrap();
    tx.range("kv", None, None, usize::MAX)
        .unwrap()
        .rows
        .iter()
        .map(|row| {
            let values = row.values();
            (key_of(&values), value_of(&values))
        })
        .collect()
}

fn initial(random: &mut Seeded, keys: usize) -> State {
    (0..keys)
        .filter(|_| random.choose(3) != 0)
        .map(|k| (name(k), -(k as i64) - 1))
        .collect()
}

/// Tallies of a batch of histories; any non-serializable one fails the test at once.
#[derive(Default, Debug)]
struct Tally {
    committed: usize,
    aborted: usize,
    inconclusive: usize,
}

fn verdict(seed: u64, history: &History, tally: &mut Tally) {
    let options = CheckOptions {
        strict: true,
        max_states: 2_000_000,
    };
    match check(history, options) {
        CheckResult::Serializable { .. } => {}
        CheckResult::Inconclusive { .. } => tally.inconclusive += 1,
        other => panic!("seed {seed}: {other:?}\n{history:#?}"),
    }
}

/// One thread interleaves every transaction by a seeded schedule; each commits as its last
/// step. Transactions begin at their first step, so their snapshots overlap.
fn interleaved(seed: u64, tally: &mut Tally) {
    let mut random = Seeded::new(seed);
    let actors = 3 + random.choose(6);
    let keys = 8 + random.choose(57);
    let start = initial(&mut random, keys);
    let directory = tempfile::tempdir().unwrap();
    let db = setup(&directory.path().join("db"), &start);
    let session = db.admin_session("histories");
    let plans: Vec<_> = (0..actors).map(|a| plan(&mut random, keys, a)).collect();
    let lengths: Vec<_> = plans.iter().map(|p| p.len() + 1).collect();
    let mut open: Vec<Option<Transaction>> = (0..actors).map(|_| None).collect();
    let mut recorded: Vec<Recorded> = (0..actors)
        .map(|a| Recorded {
            id: a as u64,
            started: 0,
            finished: 0,
            committed: false,
            operations: Vec::new(),
        })
        .collect();
    let mut failed = vec![false; actors];
    for (tick, step) in schedule(&lengths, seed).into_iter().enumerate() {
        let (a, tick) = (step.actor, tick as u64);
        if failed[a] {
            continue;
        }
        if open[a].is_none() && step.operation == 0 {
            open[a] = Some(db.begin(&session).unwrap());
            recorded[a].started = tick;
        }
        let Some(tx) = open[a].as_mut() else {
            continue;
        };
        if step.operation < plans[a].len() {
            match run(tx, &plans[a][step.operation]) {
                Ok(operation) => recorded[a].operations.push(operation),
                // A statement refused mid-transaction ends it uncommitted.
                Err(_) => {
                    failed[a] = true;
                    recorded[a].finished = tick;
                    open[a] = None;
                }
            }
        } else {
            let tx = open[a].take().unwrap();
            recorded[a].finished = tick;
            match tx.commit(format!("s{seed}-a{a}")) {
                Ok(_) => recorded[a].committed = true,
                Err(Error::Conflict) => {}
                Err(other) => panic!("seed {seed}: unexpected {other:?}"),
            }
        }
    }
    for r in &recorded {
        if r.committed {
            tally.committed += 1;
        } else {
            tally.aborted += 1;
        }
    }
    let history = History {
        initial: start,
        transactions: recorded,
        final_state: Some(final_state(&db)),
    };
    verdict(seed, &history, tally);
}

/// Every transaction runs on its own thread, released together, so commits meet in group
/// commit. Ticks come from one counter: a transaction starts before `begin` and finishes
/// after `commit` returns, which can only widen its interval.
fn threaded(seed: u64, tally: &mut Tally) {
    let mut random = Seeded::new(seed);
    let actors = 3 + random.choose(6);
    let keys = 8 + random.choose(24);
    let start = initial(&mut random, keys);
    let directory = tempfile::tempdir().unwrap();
    let db = setup(&directory.path().join("db"), &start);
    let plans: Vec<_> = (0..actors).map(|a| plan(&mut random, keys, a)).collect();
    let clock = Arc::new(AtomicU64::new(0));
    let barrier = Arc::new(Barrier::new(actors));
    let workers: Vec<_> = plans
        .into_iter()
        .enumerate()
        .map(|(a, plan)| {
            let (db, clock, barrier) = (db.clone(), clock.clone(), barrier.clone());
            std::thread::spawn(move || {
                let session = db.admin_session("histories");
                barrier.wait();
                let started = clock.fetch_add(1, Ordering::SeqCst);
                let mut tx = db.begin(&session).unwrap();
                let mut operations = Vec::new();
                let mut refused = false;
                for planned in &plan {
                    match run(&mut tx, planned) {
                        Ok(operation) => operations.push(operation),
                        Err(_) => {
                            refused = true;
                            break;
                        }
                    }
                    std::thread::yield_now();
                }
                let committed = !refused
                    && match tx.commit(format!("t{seed}-a{a}")) {
                        Ok(_) => true,
                        Err(Error::Conflict) => false,
                        Err(other) => panic!("seed {seed}: unexpected {other:?}"),
                    };
                let finished = clock.fetch_add(1, Ordering::SeqCst);
                Recorded {
                    id: a as u64,
                    started,
                    finished,
                    committed,
                    operations,
                }
            })
        })
        .collect();
    let recorded: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    for r in &recorded {
        if r.committed {
            tally.committed += 1;
        } else {
            tally.aborted += 1;
        }
    }
    let history = History {
        initial: start,
        transactions: recorded,
        final_state: Some(final_state(&db)),
    };
    verdict(seed, &history, tally);
}

fn seeds(default: u64) -> u64 {
    std::env::var("WIDE_HISTORY_SEEDS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default)
}

#[test]
fn interleaved_wide_histories_with_range_reads_are_serializable() {
    let mut tally = Tally::default();
    let runs = seeds(300);
    for seed in 1..=runs {
        interleaved(seed, &mut tally);
    }
    eprintln!("interleaved histories: {runs} seeds, {tally:?}");
    assert!(tally.committed > 0 && tally.aborted > 0, "{tally:?}");
    assert!(
        tally.inconclusive * 10 <= runs as usize,
        "too many inconclusive checks: {tally:?}"
    );
}

#[test]
fn threaded_wide_histories_through_group_commit_are_serializable() {
    let mut tally = Tally::default();
    let runs = seeds(150);
    for seed in 1..=runs {
        threaded(seed, &mut tally);
    }
    eprintln!("threaded histories: {runs} seeds, {tally:?}");
    assert!(tally.committed > 0, "{tally:?}");
    assert!(
        tally.inconclusive * 10 <= runs as usize,
        "too many inconclusive checks: {tally:?}"
    );
}
