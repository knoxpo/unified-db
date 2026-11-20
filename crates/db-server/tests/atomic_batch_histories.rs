//! Seeded protocol batches over overlapping server-side transactions and real clients.
//! Scheduling requests serially preserves replayability; both transactions stay live
//! from their initial snapshot through the seeded batch/commit interleavings.
mod support;

use db_client::{Client, ClientError};
use db_core::{
    Error, Row, Value,
    wire::{Operation as WireOperation, Output},
};
use db_sim::{CheckOptions, CheckResult, History, Operation, Seeded, State, check, schedule};
use support::Running;

#[derive(Clone, Copy, Debug)]
enum BatchPath {
    Native,
    Sql,
    JsonRoutine,
}
impl BatchPath {
    fn table(self) -> &'static str {
        if matches!(self, Self::JsonRoutine) {
            "documents"
        } else {
            "records"
        }
    }
    fn row(self, id: &str, value: i64) -> Row {
        row(
            id,
            if matches!(self, Self::JsonRoutine) {
                Value::Json(serde_json::json!({"counter":value}))
            } else {
                Value::Int(value)
            },
        )
    }
    fn batch(self, id: &str, value: i64) -> Vec<WireOperation> {
        match self {
            Self::Native => vec![
                WireOperation::Put {
                    table: "records".into(),
                    row: self.row(id, value),
                },
                WireOperation::Put {
                    table: "companion".into(),
                    row: row(id, Value::Int(value)),
                },
            ],
            Self::Sql => ["records", "companion"]
                .into_iter()
                .map(|table| WireOperation::Sql {
                    query: format!("UPDATE {table} SET value = $2 WHERE id = $1"),
                    params: vec![Value::Text(id.into()), Value::Int(value)],
                })
                .collect(),
            Self::JsonRoutine => vec![
                WireOperation::PatchJson {
                    table: "documents".into(),
                    key: vec![Value::Text(id.into())],
                    field: "value".into(),
                    path: "$.counter".into(),
                    replacement: Some(Value::Json(serde_json::json!(value))),
                },
                WireOperation::Call {
                    routine: "publish_companion".into(),
                    args: vec![Value::Text(id.into()), Value::Int(value)],
                },
            ],
        }
    }
}
fn row(id: &str, value: Value) -> Row {
    Row::from([
        ("id".into(), Value::Text(id.into())),
        ("value".into(), value),
    ])
}
fn scalar(row: &Row) -> i64 {
    match &row["value"] {
        Value::Int(value) => *value,
        Value::Json(value) => value["counter"].as_i64().expect("integer JSON counter"),
        value => panic!("unexpected scalar fixture: {value:?}"),
    }
}
fn get(client: &mut Client, tx: u64, table: &str, id: &str) -> Option<i64> {
    match client
        .execute(
            Some(tx),
            format!("get-{table}-{id}"),
            WireOperation::Get {
                table: table.into(),
                key: vec![Value::Text(id.into())],
            },
        )
        .unwrap()
    {
        Output::Record { row, .. } => row.as_ref().map(scalar),
        output => panic!("expected protocol record, got {output:?}"),
    }
}
fn final_state(client: &mut Client, path: BatchPath) -> State {
    let tx = client.begin().unwrap();
    let mut state = State::new();
    for (prefix, table) in [("main", path.table()), ("companion", "companion")] {
        match client
            .execute(
                Some(tx),
                format!("final-{table}"),
                WireOperation::Scan {
                    table: table.into(),
                },
            )
            .unwrap()
        {
            Output::Records(rows) => {
                assert_eq!(rows.len(), 2);
                for row in rows {
                    let Value::Text(id) = &row["id"] else {
                        panic!("text fixture id")
                    };
                    assert!(
                        state
                            .insert(format!("{prefix}/{id}"), scalar(&row))
                            .is_none()
                    );
                }
            }
            output => panic!("expected protocol scan, got {output:?}"),
        }
    }
    client.rollback(tx).unwrap();
    state
}
#[derive(Default)]
struct Actor {
    transaction: u64,
    operations: Vec<Operation>,
    started: u64,
    finished: u64,
    committed: bool,
}
fn histories(path: BatchPath) {
    let running = Running::new();
    let mut clients = [running.client("admin"), running.client("admin")];
    for sql in [
        "CREATE TABLE records (id TEXT PRIMARY KEY, value INTEGER NOT NULL)",
        "CREATE TABLE documents (id TEXT PRIMARY KEY, value JSON NOT NULL)",
        "CREATE TABLE companion (id TEXT PRIMARY KEY, value INTEGER NOT NULL)",
        "CREATE PROCEDURE publish_companion(target TEXT, amount INTEGER) LANGUAGE CORE_SQL AS $$ BEGIN UPDATE companion SET value = amount WHERE id = target; END $$",
    ] {
        clients[0].sql(None, sql, vec![]).unwrap();
    }
    let mut commits = 0;
    let mut conflicts = 0;
    for seed in 1..=100 {
        let mut random = Seeded::new(seed);
        let initial_values = [random.choose(1000) as i64, random.choose(1000) as i64];
        let mut initial = State::new();
        let mut reset = Vec::new();
        for (id, value) in ["x", "y"].into_iter().zip(initial_values) {
            initial.insert(format!("main/{id}"), value);
            initial.insert(format!("companion/{id}"), value);
            reset.push(WireOperation::Put {
                table: path.table().into(),
                row: path.row(id, value),
            });
            reset.push(WireOperation::Put {
                table: "companion".into(),
                row: row(id, Value::Int(value)),
            });
        }
        clients[0]
            .atomic_batch(format!("{path:?}-{seed}-reset"), reset)
            .unwrap()
            .expect("reset batch must commit mutations");
        let mut actors = [Actor::default(), Actor::default()];
        let mut tick = 0;
        // Both actual server snapshots are created before any batch mutates them.
        for index in 0..2 {
            actors[index].started = tick;
            actors[index].transaction = clients[index].begin().unwrap();
            tick += 1;
        }
        for index in 0..2 {
            let dependency = if index == 0 { "y" } else { "x" };
            let observed = get(
                &mut clients[index],
                actors[index].transaction,
                path.table(),
                dependency,
            );
            assert_eq!(
                observed,
                initial.get(&format!("main/{dependency}")).copied()
            );
            actors[index].operations.push(Operation::Read {
                key: format!("main/{dependency}"),
                observed,
            });
            tick += 1;
        }
        for step in schedule(&[2, 2], seed) {
            let index = step.actor;
            let actor = &mut actors[index];
            let target = if index == 0 { "x" } else { "y" };
            match step.operation {
                0 => {
                    let value = 10_000 + (seed * 10 + index as u64) as i64;
                    let output = clients[index]
                        .execute(
                            Some(actor.transaction),
                            format!("{path:?}-{seed}-{index}-batch"),
                            WireOperation::AtomicBatch {
                                operations: path.batch(target, value),
                            },
                        )
                        .unwrap();
                    assert!(matches!(output, Output::Ok));
                    for (prefix, table) in [("main", path.table()), ("companion", "companion")] {
                        actor.operations.push(Operation::Write {
                            key: format!("{prefix}/{target}"),
                            value: Some(value),
                        });
                        let observed = get(&mut clients[index], actor.transaction, table, target);
                        assert_eq!(observed, Some(value), "{path:?} seed{seed} actor{index}");
                        actor.operations.push(Operation::Read {
                            key: format!("{prefix}/{target}"),
                            observed,
                        });
                    }
                }
                1 => {
                    actor.finished = tick;
                    let request_id = format!("{path:?}-{seed}-{index}-commit");
                    match clients[index].commit(actor.transaction, &request_id) {
                        Ok(receipt) => {
                            assert_eq!(receipt.request_id, request_id);
                            assert!(receipt.durable);
                            match clients[index]
                                .execute(
                                    None,
                                    format!("{request_id}-outcome"),
                                    WireOperation::Outcome { id: request_id },
                                )
                                .unwrap()
                            {
                                Output::Outcome(Some(recorded)) => assert_eq!(recorded, receipt),
                                output => {
                                    panic!("successful receipt missing from outcome: {output:?}")
                                }
                            }
                            actor.committed = true;
                            commits += 1;
                        }
                        Err(ClientError::Database(Error::Conflict)) => conflicts += 1,
                        error => {
                            panic!("unexpected {path:?} seed{seed} actor{index} outcome: {error:?}")
                        }
                    }
                }
                _ => unreachable!(),
            }
            tick += 1;
        }
        assert_eq!(
            actors.iter().filter(|actor| actor.committed).count(),
            1,
            "{path:?} seed{seed} did not exercise a conflict"
        );
        let state = final_state(&mut clients[0], path);
        for id in ["x", "y"] {
            assert_eq!(
                state[&format!("main/{id}")],
                state[&format!("companion/{id}")],
                "partial batch publication at {path:?} seed{seed}"
            );
        }
        let history = History {
            initial,
            transactions: actors
                .into_iter()
                .enumerate()
                .map(|(id, actor)| db_sim::Transaction {
                    id: id as u64,
                    started: actor.started,
                    finished: actor.finished,
                    committed: actor.committed,
                    operations: actor.operations,
                })
                .collect(),
            final_state: Some(state),
        };
        let result = check(
            &history,
            CheckOptions {
                strict: true,
                ..CheckOptions::default()
            },
        );
        assert!(
            matches!(result, CheckResult::Serializable { .. }),
            "{path:?} seed{seed}: {result:?}; {history:?}"
        );
        running.handle.database().check_integrity().unwrap();
    }
    assert_eq!((commits, conflicts), (100, 100));
    eprintln!(
        "{path:?}:100 protocol histories;{commits} commits;{conflicts} conflicts; strict oracle Serializable"
    );
}
#[test]
fn native_protocol_atomic_batch_100_overlapping_histories() {
    histories(BatchPath::Native);
}
#[test]
fn sql_protocol_atomic_batch_100_overlapping_histories() {
    histories(BatchPath::Sql);
}
#[test]
fn json_routine_protocol_atomic_batch_100_overlapping_histories() {
    histories(BatchPath::JsonRoutine);
}
