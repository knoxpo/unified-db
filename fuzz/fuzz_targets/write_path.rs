#![no_main]
//! Write-path fuzzing: each 3-byte step of the input is one operation (put, delete,
//! savepoint, roll back to it, commit, roll back the transaction) applied both to the
//! engine and to a plain `BTreeMap` with a stack of savepoints. After every commit and
//! rollback the engine's committed rows must equal the model's.
use db_core::{Column, DataType, Database, Row, StoragePolicy, Table, Value};
use libfuzzer_sys::fuzz_target;
use std::collections::BTreeMap;

type Model = BTreeMap<i64, i64>;

fn table() -> Table {
    let column = |name: &str| Column {
        name: name.into(),
        data_type: DataType::Int,
        nullable: false,
    };
    // Memory-only: a memory database has no log to commit durable rows to.
    Table::new(
        "items",
        vec![column("id"), column("v")],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    )
}

fn committed(db: &Database) -> Model {
    let mut tx = db.begin(&db.admin_session("fuzz")).unwrap();
    tx.scan("items")
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            let values = row.values();
            let int = |name: &str| match values[name] {
                Value::Int(n) => n,
                _ => unreachable!(),
            };
            (int("id"), int("v"))
        })
        .collect()
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }
    let db = Database::memory().unwrap();
    let session = db.admin_session("fuzz");
    let mut setup = db.begin(&session).unwrap();
    setup.create_table(table()).unwrap();
    setup.commit("setup").unwrap();
    let mut model = Model::new();
    let mut tx = db.begin(&session).unwrap();
    // The transaction's view, and one saved view per open savepoint.
    let mut working = model.clone();
    let mut savepoints: Vec<(u64, Model)> = Vec::new();
    for (step, op) in data.chunks(3).enumerate() {
        let (kind, a, b) = (op[0], *op.get(1).unwrap_or(&0), *op.get(2).unwrap_or(&0));
        let id = i64::from(a % 32);
        match kind % 6 {
            0 => {
                let row = Row::from([
                    ("id".into(), Value::Int(id)),
                    ("v".into(), Value::Int(i64::from(b))),
                ]);
                tx.put("items", row).unwrap();
                working.insert(id, i64::from(b));
            }
            1 => {
                let existed = tx.delete("items", &vec![Value::Int(id)]).unwrap();
                assert_eq!(existed, working.remove(&id).is_some());
            }
            2 => savepoints.push((tx.savepoint(), working.clone())),
            3 => {
                if let Some((point, saved)) = savepoints.pop() {
                    tx.rollback_to(point).unwrap();
                    working = saved;
                }
            }
            4 => {
                tx.commit(format!("c{step}")).unwrap();
                model = working.clone();
                assert_eq!(committed(&db), model, "after commit {step}");
                tx = db.begin(&session).unwrap();
                savepoints.clear();
            }
            _ => {
                tx.rollback().unwrap();
                working = model.clone();
                assert_eq!(committed(&db), model, "after rollback {step}");
                tx = db.begin(&session).unwrap();
                savepoints.clear();
            }
        }
        // Reads inside the transaction see its own writes and nothing else.
        let seen = tx
            .get("items", &vec![Value::Int(id)])
            .unwrap()
            .map(|row| match row.values()["v"] {
                Value::Int(n) => n,
                _ => unreachable!(),
            });
        assert_eq!(seen, working.get(&id).copied(), "read at step {step}");
    }
});
