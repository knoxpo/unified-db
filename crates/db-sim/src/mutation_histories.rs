//! Deterministic core histories for mutation paths beyond native and SQL CRUD.
//! Scalar projections feed the independent serial oracle; graph and grouped-write
//! side effects are additionally compared with canonical rows after publication.
use crate::{CheckOptions, CheckResult, History, Operation, Seeded, State, check, schedule};
use db_core::{
    Column, DataType, Database, Datum, EdgeType, Error, Expr, Instruction, LabeledRow, Routine,
    Row, StoragePolicy, Table, Transaction as CoreTransaction, Trigger, TriggerEvent,
    TriggerTiming, Value,
};

#[derive(Clone, Copy, Debug)]
enum Path {
    JsonPatch,
    Routine,
    Trigger,
    StatementGroup,
    EdgeInsert,
    EdgeUpdate,
    EdgeDelete,
}
impl Path {
    fn is_edge(self) -> bool {
        matches!(self, Self::EdgeInsert | Self::EdgeUpdate | Self::EdgeDelete)
    }
    fn table(self) -> &'static str {
        if self.is_edge() { "edges" } else { "records" }
    }
}

fn key(id: &str) -> Vec<Value> {
    vec![Value::Text(id.into())]
}
fn scalar_row(id: &str, value: i64) -> Row {
    Row::from([
        ("id".into(), Value::Text(id.into())),
        ("value".into(), Value::Int(value)),
    ])
}
fn scalar_table(name: &str) -> Table {
    Table::new(
        name,
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "value".into(),
                data_type: DataType::Int,
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    )
}
fn edge_row(id: &str, value: i64, updated: bool) -> Row {
    let mut row = scalar_row(id, value);
    row.insert("source".into(), Value::Text("root".into()));
    row.insert(
        "destination".into(),
        Value::Text(if updated {
            format!("{id}-updated")
        } else {
            id.into()
        }),
    );
    row
}
fn setup(path: Path, initial: &State) -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("histories")).unwrap();
    let mut records = scalar_table(path.table());
    if matches!(path, Path::JsonPatch) {
        records.columns[1].data_type = DataType::Json { schema: None };
    }
    if path.is_edge() {
        tx.create_table(scalar_table("vertices")).unwrap();
        for id in ["root", "x", "y", "x-updated", "y-updated"] {
            tx.insert("vertices", scalar_row(id, 0)).unwrap();
        }
        records
            .columns
            .extend(["source", "destination"].map(|name| Column {
                name: name.into(),
                data_type: DataType::Text,
                nullable: false,
            }));
        records.edge = Some(EdgeType {
            on_delete: Default::default(),
            from_table: "vertices".into(),
            to_table: "vertices".into(),
            from_columns: vec!["source".into()],
            to_columns: vec!["destination".into()],
        });
    }
    tx.create_table(records).unwrap();
    for (id, value) in initial {
        let mut row = scalar_row(id, *value);
        if matches!(path, Path::JsonPatch) {
            row.insert(
                "value".into(),
                Value::Json(serde_json::json!({"counter":value})),
            );
        } else if path.is_edge() {
            row = edge_row(id, *value, false);
        }
        tx.insert(path.table(), row).unwrap();
    }
    if matches!(path, Path::Routine | Path::Trigger) {
        let trigger = matches!(path, Path::Trigger);
        tx.register_routine(Routine {
            name: "publish_value".into(),
            params: if trigger {
                vec![]
            } else {
                vec!["id".into(), "value".into()]
            },
            param_types: if trigger {
                vec![]
            } else {
                vec![DataType::Text, DataType::Int]
            },
            return_type: None,
            read_only: false,
            body: vec![Instruction::Put {
                table: "records".into(),
                fields: ["id", "value"]
                    .map(|name| {
                        (
                            name.into(),
                            Expr::column(if trigger {
                                format!("NEW.{name}")
                            } else {
                                name.into()
                            }),
                        )
                    })
                    .into(),
            }],
        })
        .unwrap();
    }
    if matches!(path, Path::Trigger | Path::StatementGroup) {
        tx.create_table(scalar_table("companion")).unwrap();
        for (id, value) in initial {
            tx.insert("companion", scalar_row(id, *value)).unwrap();
        }
        if matches!(path, Path::Trigger) {
            tx.register_trigger(Trigger {
                name: "publish_after_update".into(),
                table: "companion".into(),
                event: TriggerEvent::Update,
                timing: TriggerTiming::After,
                order: 1,
                routine: "publish_value".into(),
            })
            .unwrap();
        }
    }
    tx.commit("setup").unwrap();
    (directory, db)
}
fn project(path: Path, row: Option<LabeledRow>) -> Option<i64> {
    row.map(|row| match row.fields["value"].value() {
        Value::Int(value) => *value,
        Value::Json(value) if matches!(path, Path::JsonPatch) => value["counter"].as_i64().unwrap(),
        value => panic!("unexpected {path:?} value: {value:?}"),
    })
}
fn read(path: Path, tx: &mut CoreTransaction, id: &str) -> Option<i64> {
    project(path, tx.get(path.table(), &key(id)).unwrap())
}
fn state(path: Path, tx: &mut CoreTransaction) -> State {
    tx.scan(path.table())
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            let Value::Text(id) = row.fields["id"].value() else {
                panic!("nontext key")
            };
            (id.clone(), project(path, Some(row.clone())).unwrap())
        })
        .collect()
}
fn mutate(path: Path, tx: &mut CoreTransaction, id: &str, value: i64) {
    match path {
        Path::JsonPatch => tx
            .patch_json(
                "records",
                &key(id),
                "value",
                "$.counter",
                Some(Datum::input(Value::Json(serde_json::json!(value)))),
            )
            .unwrap(),
        Path::Routine => {
            tx.call(
                "publish_value",
                &[
                    Datum::input(Value::Text(id.into())),
                    Datum::input(Value::Int(value)),
                ],
            )
            .unwrap();
        }
        Path::Trigger => tx.put("companion", scalar_row(id, value)).unwrap(),
        Path::StatementGroup => tx
            .statement(|tx| {
                tx.put("records", scalar_row(id, value))?;
                tx.put("companion", scalar_row(id, value))
            })
            .unwrap(),
        Path::EdgeInsert => tx.insert("edges", edge_row(id, value, false)).unwrap(),
        Path::EdgeUpdate => tx.put("edges", edge_row(id, value, true)).unwrap(),
        Path::EdgeDelete => {
            assert!(tx.delete("edges", &key(id)).unwrap());
        }
    }
}
fn check_side_effects(path: Path, tx: &mut CoreTransaction, expected: &State) {
    if matches!(path, Path::StatementGroup | Path::Trigger) {
        let companion: State = tx
            .scan("companion")
            .unwrap()
            .rows
            .into_iter()
            .map(|row| {
                let Value::Text(id) = row.fields["id"].value() else {
                    panic!("nontext companion key")
                };
                let Value::Int(value) = row.fields["value"].value() else {
                    panic!("noninteger companion")
                };
                (id.clone(), *value)
            })
            .collect();
        assert_eq!(
            &companion, expected,
            "{path:?} companion published separately"
        );
    }
    if path.is_edge() {
        let edges = tx.scan("edges").unwrap();
        let canonical: std::collections::BTreeMap<_, _> = edges
            .rows
            .iter()
            .map(|row| {
                let Value::Text(id) = row.fields["id"].value() else {
                    panic!("edge id")
                };
                let Value::Text(destination) = row.fields["destination"].value() else {
                    panic!("edge destination")
                };
                (id.clone(), destination.clone())
            })
            .collect();
        let traversed: std::collections::BTreeMap<_, _> = tx
            .traverse("edges", &key("root"), 1, false)
            .unwrap()
            .rows
            .into_iter()
            .map(|row| {
                let Value::Array(id) = row.fields["__edge_id"].value() else {
                    panic!("traversal edge id")
                };
                let Value::Text(id) = &id[0] else {
                    panic!("traversal key")
                };
                let Value::Text(destination) = row.fields["id"].value() else {
                    panic!("traversal destination")
                };
                (id.clone(), destination.clone())
            })
            .collect();
        assert_eq!(
            canonical, traversed,
            "{path:?} traversal differs from canonical edge rows"
        );
        for (id, destination) in canonical {
            let inbound = tx.traverse("edges", &key(&destination), 1, true).unwrap();
            assert_eq!(inbound.rows.len(), 1);
            assert_eq!(
                inbound.rows[0].fields["__edge_id"].value(),
                &Value::Array(key(&id))
            );
        }
    }
}
#[derive(Default)]
struct Actor {
    tx: Option<CoreTransaction>,
    operations: Vec<Operation>,
    started: u64,
    finished: u64,
    committed: bool,
}
fn run(path: Path) {
    let mut commits = 0;
    let mut conflicts = 0;
    for seed in 1..=100 {
        let initial = if matches!(path, Path::EdgeInsert) {
            State::default()
        } else {
            State::from([("x".into(), seed as i64), ("y".into(), -(seed as i64))])
        };
        let (_directory, db) = setup(path, &initial);
        let session = db.admin_session("histories");
        let mut actors = [Actor::default(), Actor::default()];
        let mut random = Seeded::new(seed);
        let reverse_targets = random.choose(2) == 1;
        // Complete both read phases before either mutation to guarantee overlapping snapshots.
        let prefix = schedule(&[2, 2], seed);
        let suffix = schedule(&[2, 2], seed.wrapping_add(1000));
        let order = prefix.into_iter().chain(suffix.into_iter().map(|mut step| {
            step.operation += 2;
            step
        }));
        for (tick, step) in order.enumerate() {
            let actor = &mut actors[step.actor];
            let target = if (step.actor == 0) ^ reverse_targets {
                "x"
            } else {
                "y"
            };
            let dependency = if target == "x" { "y" } else { "x" };
            match step.operation {
                0 => {
                    actor.started = tick as u64;
                    actor.tx = Some(db.begin(&session).unwrap());
                }
                1 => {
                    let observed = read(path, actor.tx.as_mut().unwrap(), dependency);
                    actor.operations.push(Operation::Read {
                        key: dependency.into(),
                        observed,
                    });
                }
                2 => {
                    let tx = actor.tx.as_mut().unwrap();
                    let value = (seed * 10 + step.actor as u64) as i64;
                    mutate(path, tx, target, value);
                    let expected = (!matches!(path, Path::EdgeDelete)).then_some(value);
                    actor.operations.push(Operation::Write {
                        key: target.into(),
                        value: expected,
                    });
                    let observed = read(path, tx, target);
                    assert_eq!(observed, expected, "{path:?} own writes seed {seed}");
                    actor.operations.push(Operation::Read {
                        key: target.into(),
                        observed,
                    });
                    let own_state = state(path, tx);
                    actor.operations.push(Operation::Scan {
                        start: None,
                        end: None,
                        limit: None,
                        observed: own_state
                            .iter()
                            .map(|(key, value)| (key.clone(), *value))
                            .collect(),
                    });
                    check_side_effects(path, tx, &own_state);
                }
                3 => {
                    actor.finished = tick as u64;
                    match actor
                        .tx
                        .take()
                        .unwrap()
                        .commit(format!("{path:?}-{seed}-{}", step.actor))
                    {
                        Ok(_) => {
                            actor.committed = true;
                            commits += 1;
                        }
                        Err(Error::Conflict) => conflicts += 1,
                        Err(error) => panic!("unexpected {path:?} commit seed {seed}: {error}"),
                    }
                }
                _ => unreachable!(),
            }
        }
        let mut reader = db.begin(&session).unwrap();
        let final_state = state(path, &mut reader);
        check_side_effects(path, &mut reader, &final_state);
        let history = History {
            initial,
            final_state: Some(final_state),
            transactions: actors
                .into_iter()
                .enumerate()
                .map(|(id, actor)| crate::Transaction {
                    id: id as u64,
                    started: actor.started,
                    finished: actor.finished,
                    committed: actor.committed,
                    operations: actor.operations,
                })
                .collect(),
        };
        let checked = check(
            &history,
            CheckOptions {
                strict: true,
                ..CheckOptions::default()
            },
        );
        assert!(
            matches!(checked, CheckResult::Serializable { .. }),
            "{path:?} seed {seed}: {checked:?}; {history:?}"
        );
        db.check_integrity().unwrap();
    }
    assert_eq!(
        commits, 100,
        "{path:?} expected one committed actor per overlapping history"
    );
    assert_eq!(
        conflicts, 100,
        "{path:?} did not exercise expected overlap conflicts"
    );
}

#[test]
fn json_patch_100_seeded_concurrent_histories() {
    run(Path::JsonPatch);
}
#[test]
fn routine_call_100_seeded_concurrent_histories() {
    run(Path::Routine);
}
#[test]
fn row_trigger_100_seeded_concurrent_histories() {
    run(Path::Trigger);
}
#[test]
fn statement_group_100_seeded_concurrent_histories() {
    run(Path::StatementGroup);
}
#[test]
fn graph_edge_insert_100_seeded_concurrent_histories() {
    run(Path::EdgeInsert);
}
#[test]
fn graph_edge_update_100_seeded_concurrent_histories() {
    run(Path::EdgeUpdate);
}
#[test]
fn graph_edge_delete_100_seeded_concurrent_histories() {
    run(Path::EdgeDelete);
}
