use crate::{CheckOptions, CheckResult, History, Operation, Seeded, State, check, schedule};
use db_core::{
    Column, DataType, Database, Datum, Error, LabeledRow, Provenance, Row, StoragePolicy, Table,
    Transaction as CoreTransaction, Value, VersionToken,
};

fn table(name: &str, storage: StoragePolicy) -> Table {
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
        storage,
    )
}

fn row(id: &str, value: i64) -> Row {
    Row::from([
        ("id".into(), Value::Text(id.into())),
        ("value".into(), Value::Int(value)),
    ])
}

#[test]
fn primary_foreign_key_appends_preserve_constraints_tenants_and_indexes() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut child = table("children", StoragePolicy::Durable);
    child.columns.push(Column {
        name: "parent_id".into(),
        data_type: DataType::Text,
        nullable: true,
    });
    child.foreign_keys.push(db_core::ForeignKey {
        on_delete: Default::default(),
        columns: vec!["parent_id".into()],
        parent_table: "parents".into(),
        parent_columns: vec!["id".into()],
    });
    child.indexes.push(db_core::OrderedIndex {
        name: "by_value".into(),
        columns: vec!["value".into()],
        unique: false,
        state: db_core::IndexState::Ready,
    });
    let referenced = |id: &str, parent: Value| {
        let mut record = row(id, 7);
        record.insert("parent_id".into(), parent);
        record
    };
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("parents", StoragePolicy::Durable))
        .unwrap();
    setup.create_table(child).unwrap();
    setup.insert("parents", row("parent", 1)).unwrap();
    for n in 0..512 {
        setup
            .insert(
                "children",
                referenced(&format!("c{n}"), Value::Text("parent".into())),
            )
            .unwrap();
    }
    setup.commit("append-setup").unwrap();
    let bounded = db.clone();
    let mut insert = bounded.begin(&session).unwrap();
    insert
        .insert("children", referenced("new", Value::Text("parent".into())))
        .unwrap();
    insert
        .insert("children", referenced("nullable", Value::Null))
        .unwrap();
    insert.commit("bounded-appends").unwrap();
    let mut invalid = bounded.begin(&session).unwrap();
    assert_eq!(
        invalid.insert("children", referenced("bad", Value::Text("missing".into()))),
        Err(Error::Constraint)
    );
    assert_eq!(
        invalid.commit("missing-parent"),
        Err(Error::TransactionFailed)
    );
    let other = db.admin_session("other-tenant");
    let mut cross_tenant = bounded.begin(&other).unwrap();
    assert_eq!(
        cross_tenant.insert("children", referenced("bad", Value::Text("parent".into()))),
        Err(Error::Constraint)
    );
    let mut duplicate = bounded.begin(&session).unwrap();
    assert_eq!(
        duplicate.insert("children", referenced("new", Value::Text("parent".into()))),
        Err(Error::Constraint)
    );
    let mut check = db.begin(&session).unwrap();
    assert!(check.get("children", &key("bad")).unwrap().is_none());
    assert_eq!(
        check
            .lookup_index("children", "by_value", &vec![Value::Int(7)])
            .unwrap()
            .rows
            .len(),
        514
    );
    drop(check);
    let mut parent = db.begin(&session).unwrap();
    parent.insert("parents", row("concurrent", 1)).unwrap();
    parent.commit("new-parent").unwrap();
    let mut child = db.begin(&session).unwrap();
    child
        .insert(
            "children",
            referenced("concurrent-child", Value::Text("concurrent".into())),
        )
        .unwrap();
    let mut delete = db.begin(&session).unwrap();
    assert!(delete.delete("parents", &key("concurrent")).unwrap());
    delete.commit("delete-parent").unwrap();
    assert_eq!(child.commit("stale-parent-reference"), Err(Error::Conflict));
    let mut grant = db.begin(&session).unwrap();
    grant
        .grant(
            "writer",
            "tenant",
            "children",
            db_core::AccessPolicy {
                read: true,
                write: true,
                ..Default::default()
            },
        )
        .unwrap();
    grant.commit("child-writer").unwrap();
    let writer = db.session("writer", "tenant");
    let mut denied = db.begin(&writer).unwrap();
    assert_eq!(
        denied.insert(
            "children",
            referenced("denied", Value::Text("parent".into()))
        ),
        Err(Error::Denied)
    );
    db.check_integrity().unwrap();
}

fn key(id: &str) -> Vec<Value> {
    vec![Value::Text(id.into())]
}

fn scalar(row: Option<LabeledRow>) -> Option<i64> {
    row.map(|row| match row.fields["value"].value() {
        Value::Int(value) => *value,
        other => panic!("expected integer value, got {other:?}"),
    })
}

fn state(tx: &mut CoreTransaction) -> State {
    tx.scan("records")
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            let Value::Text(id) = row.fields["id"].value() else {
                panic!("expected text key")
            };
            let Value::Int(value) = row.fields["value"].value() else {
                panic!("expected integer")
            };
            (id.clone(), *value)
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Path {
    Put,
    Insert,
    Delete,
    Cas,
}

#[derive(Default)]
struct Actor {
    tx: Option<CoreTransaction>,
    operations: Vec<Operation>,
    token: Option<VersionToken>,
    observed: Option<i64>,
    started: u64,
    finished: u64,
    committed: bool,
}

#[test]
fn core_100_seeded_histories_per_native_mutation_path() {
    let directory = tempfile::tempdir().unwrap();
    let mut total_commits = 0;
    let mut total_conflicts = 0;
    for path in [Path::Put, Path::Insert, Path::Delete, Path::Cas] {
        for seed in 1..=100 {
            let mut random = Seeded::new(seed);
            let db =
                Database::open(directory.path().join(format!("{path:?}-{seed}")), [7; 32]).unwrap();
            let session = db.admin_session("tenant");
            let initial = if matches!(path, Path::Insert) {
                State::default()
            } else {
                State::from([
                    ("x".into(), random.choose(1000) as i64),
                    ("y".into(), random.choose(1000) as i64),
                ])
            };
            let mut setup = db.begin(&session).unwrap();
            setup
                .create_table(table("records", StoragePolicy::Durable))
                .unwrap();
            for (id, value) in &initial {
                setup.insert("records", row(id, *value)).unwrap();
            }
            setup.commit("setup").unwrap();
            let mut actors = [Actor::default(), Actor::default()];
            let order = schedule(&[4, 4], seed);
            for (tick, step) in order.into_iter().enumerate() {
                let actor = &mut actors[step.actor];
                let target = if matches!(path, Path::Cas) || step.actor == 0 {
                    "x"
                } else {
                    "y"
                };
                let dependency = if matches!(path, Path::Cas) {
                    target
                } else if step.actor == 0 {
                    "y"
                } else {
                    "x"
                };
                match step.operation {
                    0 => {
                        actor.started = tick as u64;
                        actor.tx = Some(db.begin(&session).unwrap());
                    }
                    1 => {
                        let tx = actor.tx.as_mut().unwrap();
                        let current = tx.get_versioned("records", &key(dependency)).unwrap();
                        actor.token = current.as_ref().map(|current| current.version.clone());
                        actor.observed = scalar(current.map(|current| current.row));
                        actor.operations.push(Operation::Read {
                            key: dependency.into(),
                            observed: actor.observed,
                        });
                    }
                    2 => {
                        let tx = actor.tx.as_mut().unwrap();
                        let value = (seed * 10 + step.actor as u64) as i64;
                        let mutation = match path {
                            Path::Put => tx.put("records", row(target, value)),
                            Path::Insert => tx.insert("records", row(target, value)),
                            Path::Delete => tx.delete("records", &key(target)).map(|_| ()),
                            Path::Cas => {
                                let applied = tx
                                    .compare_and_set(
                                        "records",
                                        &key(target),
                                        actor.token.as_ref(),
                                        row(target, value),
                                    )
                                    .unwrap();
                                actor.operations.push(Operation::CompareAndSet {
                                    key: target.into(),
                                    expected: actor.observed,
                                    replacement: Some(value),
                                    applied,
                                });
                                Ok(())
                            }
                        };
                        if let Err(error) = mutation {
                            panic!("unexpected staging error for {path:?} seed {seed}: {error}");
                        }
                        if !matches!(path, Path::Cas) {
                            actor.operations.push(Operation::Write {
                                key: target.into(),
                                value: (!matches!(path, Path::Delete)).then_some(value),
                            });
                        }
                        let own_value = scalar(tx.get("records", &key(target)).unwrap());
                        actor.operations.push(Operation::Read {
                            key: target.into(),
                            observed: own_value,
                        });
                    }
                    3 => {
                        actor.finished = tick as u64;
                        let outcome = actor
                            .tx
                            .take()
                            .unwrap()
                            .commit(format!("{path:?}-{seed}-{}", step.actor));
                        match outcome {
                            Ok(_) => {
                                actor.committed = true;
                                total_commits += 1;
                            }
                            Err(Error::Conflict) => {
                                total_conflicts += 1;
                            }
                            Err(error) => {
                                panic!("unexpected commit for {path:?} seed {seed}: {error}")
                            }
                        }
                    }
                    _ => unreachable!(),
                }
            }
            let mut reader = db.begin(&session).unwrap();
            let final_state = state(&mut reader);
            let history = History {
                initial,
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
                final_state: Some(final_state),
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
                "{path:?} seed {seed}: {checked:?}; history {history:?}"
            );
            db.check_integrity().unwrap();
        }
    }
    assert!(total_commits >= 400);
    assert!(
        total_conflicts > 100,
        "schedules did not exercise enough overlapping commits"
    );
}

#[test]
fn sql_100_seeded_histories_per_insert_update_delete_path() {
    let directory = tempfile::tempdir().unwrap();
    for path in [Path::Put, Path::Insert, Path::Delete] {
        for seed in 1..=100 {
            let db = Database::open(
                directory.path().join(format!("sql-{path:?}-{seed}")),
                [7; 32],
            )
            .unwrap();
            let session = db.admin_session("tenant");
            let initial = if matches!(path, Path::Insert) {
                State::default()
            } else {
                State::from([("x".into(), seed as i64), ("y".into(), -(seed as i64))])
            };
            let mut setup = db.begin(&session).unwrap();
            setup
                .create_table(table("records", StoragePolicy::Durable))
                .unwrap();
            for (id, value) in &initial {
                setup.insert("records", row(id, *value)).unwrap();
            }
            setup.commit("setup").unwrap();
            let mut actors = [Actor::default(), Actor::default()];
            for (tick, step) in schedule(&[4, 4], seed).into_iter().enumerate() {
                let actor = &mut actors[step.actor];
                let target = if step.actor == 0 { "x" } else { "y" };
                let dependency = if step.actor == 0 { "y" } else { "x" };
                let query_value = |tx: &mut CoreTransaction, id: &str| {
                    let result = db_sql::execute(
                        tx,
                        "SELECT value FROM records WHERE id = $1",
                        &[Value::Text(id.into())],
                    )
                    .unwrap();
                    match result.rows.first().map(|row| &row[0]) {
                        Some(Value::Int(value)) => Some(*value),
                        None => None,
                        other => panic!("unexpected SQL observation {other:?}"),
                    }
                };
                match step.operation {
                    0 => {
                        actor.started = tick as u64;
                        actor.tx = Some(db.begin(&session).unwrap());
                    }
                    1 => {
                        let observed = query_value(actor.tx.as_mut().unwrap(), dependency);
                        actor.operations.push(Operation::Read {
                            key: dependency.into(),
                            observed,
                        });
                    }
                    2 => {
                        let tx = actor.tx.as_mut().unwrap();
                        let value = (seed * 10 + step.actor as u64) as i64;
                        let (sql, params) = match path {
                            Path::Put => (
                                "UPDATE records SET value = $2 WHERE id = $1",
                                vec![Value::Text(target.into()), Value::Int(value)],
                            ),
                            Path::Insert => (
                                "INSERT INTO records(id, value) VALUES ($1, $2)",
                                vec![Value::Text(target.into()), Value::Int(value)],
                            ),
                            Path::Delete => (
                                "DELETE FROM records WHERE id = $1",
                                vec![Value::Text(target.into())],
                            ),
                            Path::Cas => unreachable!(),
                        };
                        let result = db_sql::execute(tx, sql, &params).unwrap();
                        assert_eq!(result.affected, 1, "SQL mutation path {path:?} seed {seed}");
                        actor.operations.push(Operation::Write {
                            key: target.into(),
                            value: (!matches!(path, Path::Delete)).then_some(value),
                        });
                        actor.operations.push(Operation::Read {
                            key: target.into(),
                            observed: query_value(tx, target),
                        });
                    }
                    3 => {
                        actor.finished = tick as u64;
                        match actor
                            .tx
                            .take()
                            .unwrap()
                            .commit(format!("sql-{path:?}-{seed}-{}", step.actor))
                        {
                            Ok(_) => actor.committed = true,
                            Err(Error::Conflict) => {}
                            Err(error) => panic!("SQL {path:?} seed {seed}: {error}"),
                        }
                    }
                    _ => unreachable!(),
                }
            }
            let history = History {
                initial,
                final_state: Some(state(&mut db.begin(&session).unwrap())),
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
                "SQL {path:?} seed {seed}: {checked:?}; {history:?}"
            );
        }
    }
}

#[test]
fn empty_scan_phantom_and_write_skew_cannot_both_commit() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    setup.commit("setup").unwrap();
    let mut first = db.begin(&session).unwrap();
    let mut second = db.begin(&session).unwrap();
    assert!(
        first
            .range("records", Some(&key("a")), Some(&key("b")), 10)
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(second.get("records", &key("marker")).unwrap().is_none());
    first.insert("records", row("marker", 1)).unwrap();
    second.insert("records", row("apple", 2)).unwrap();
    first.commit("first").unwrap();
    assert_eq!(second.commit("second"), Err(Error::Conflict));
}

#[test]
fn older_snapshot_and_savepoint_survive_concurrent_publication() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    setup.insert("records", row("x", 1)).unwrap();
    setup.commit("setup").unwrap();
    let mut old = db.begin(&session).unwrap();
    let mut writer = db.begin(&session).unwrap();
    let point = writer.savepoint();
    writer.put("records", row("x", 99)).unwrap();
    assert_eq!(scalar(writer.get("records", &key("x")).unwrap()), Some(99));
    writer.rollback_to(point).unwrap();
    assert_eq!(scalar(writer.get("records", &key("x")).unwrap()), Some(1));
    writer.put("records", row("x", 2)).unwrap();
    writer.commit("new").unwrap();
    assert_eq!(scalar(old.get("records", &key("x")).unwrap()), Some(1));
    let mut latest = db.begin(&session).unwrap();
    assert_eq!(scalar(latest.get("records", &key("x")).unwrap()), Some(2));
}

fn provenance_fixture() -> (tempfile::TempDir, Database, db_core::Session) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("durable", StoragePolicy::Durable))
        .unwrap();
    setup
        .create_table(table("volatile", StoragePolicy::MemoryOnly))
        .unwrap();
    setup.commit("schema").unwrap();
    (directory, db, session)
}

#[test]
fn absent_volatile_values_and_empty_relations_carry_provenance() {
    let (_directory, db, session) = provenance_fixture();
    let mut tx = db.begin(&session).unwrap();
    let missing = tx.exists("volatile", &key("missing")).unwrap();
    assert_eq!(missing.value(), &Value::Bool(false));
    assert_eq!(missing.provenance(), Provenance::Volatile);
    let empty = tx.scan("volatile").unwrap();
    assert!(empty.rows.is_empty());
    assert_eq!(empty.provenance, Provenance::Volatile);
    // An independent operation does not inherit a transaction-wide read ban.
    tx.insert("durable", row("independent", 1)).unwrap();
    tx.commit("independent").unwrap();
}

#[test]
fn volatile_data_control_and_rollback_cannot_authorize_persistence() {
    let (_directory, db, session) = provenance_fixture();
    let mut tx = db.begin(&session).unwrap();
    let mut input = LabeledRow::input(row("copy", 1));
    input.fields.insert(
        "value".into(),
        Datum::derived(Value::Int(1), [Provenance::Volatile]),
    );
    assert_eq!(
        tx.insert_labeled("durable", input),
        Err(Error::VolatilePersistence)
    );
    assert_eq!(tx.commit("blocked"), Err(Error::TransactionFailed));

    let mut tx = db.begin(&session).unwrap();
    let result = tx.statement(|tx| {
        let point = tx.savepoint();
        let absent = tx.exists("volatile", &key("missing"))?;
        tx.observe_control(absent.provenance());
        tx.rollback_to(point)?;
        tx.insert("durable", row("implicit", 2))
    });
    assert_eq!(result, Err(Error::VolatilePersistence));
    let mut read = db.begin(&session).unwrap();
    assert!(read.scan("durable").unwrap().rows.is_empty());
}

#[test]
fn mixed_write_policies_fail_atomically_and_restart_drops_volatile_contents() {
    let (directory, db, session) = provenance_fixture();
    let mut tx = db.begin(&session).unwrap();
    tx.insert("durable", row("d", 1)).unwrap();
    assert_eq!(
        tx.insert("volatile", row("v", 2)),
        Err(Error::MixedDurability)
    );
    assert_eq!(tx.commit("mixed"), Err(Error::TransactionFailed));
    let mut volatile = db.begin(&session).unwrap();
    volatile.insert("volatile", row("v", 2)).unwrap();
    assert!(!volatile.commit("volatile").unwrap().durable);
    db.checkpoint(&session).unwrap();
    drop(session);
    drop(db);
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut read = db.begin(&session).unwrap();
    assert!(read.scan("durable").unwrap().rows.is_empty());
    assert!(read.scan("volatile").unwrap().rows.is_empty());
}

#[test]
fn durable_receipt_is_identical_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    let before = tx.commit("stable-id").unwrap();
    assert_eq!(
        db.lookup_receipt(&session, "stable-id").unwrap(),
        Some(before.clone())
    );
    drop(session);
    drop(db);
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    assert_eq!(
        db.lookup_receipt(&session, "stable-id").unwrap(),
        Some(before)
    );
}

#[test]
fn volatile_writes_do_not_append_or_persist_receipts_or_payloads() {
    let (directory, db, session) = provenance_fixture();
    let canary = "VOLATILE_CANARY_c98f40c0";
    db.inject_storage_fault(Some(db_core::storage::FaultPoint::AfterSync))
        .unwrap();
    let mut volatile = db.begin(&session).unwrap();
    volatile.insert("volatile", row(canary, 17)).unwrap();
    let receipt = volatile.commit("volatile-receipt").unwrap();
    assert!(!receipt.durable);
    // The append hook must remain unused by the memory-only commit.
    let mut durable = db.begin(&session).unwrap();
    durable.insert("durable", row("recoverable", 23)).unwrap();
    assert_eq!(durable.commit("after-sync"), Err(Error::CommitUnknown));
    drop(session);
    drop(db);
    {
        let (_store, recovery) = db_core::storage::Store::open(directory.path(), [7; 32]).unwrap();
        for payload in recovery.checkpoint.into_iter().chain(recovery.batches) {
            assert!(
                !payload
                    .windows(canary.len())
                    .any(|bytes| bytes == canary.as_bytes())
            );
            assert!(
                !payload
                    .windows("volatile-receipt".len())
                    .any(|bytes| bytes == b"volatile-receipt")
            );
        }
    }
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    assert!(
        db.lookup_receipt(&session, "volatile-receipt")
            .unwrap()
            .is_none()
    );
    let mut read = db.begin(&session).unwrap();
    assert!(read.scan("volatile").unwrap().rows.is_empty());
    assert_eq!(
        scalar(read.get("durable", &key("recoverable")).unwrap()),
        Some(23)
    );
}

#[test]
fn tenant_identity_field_denial_and_revocation_apply_to_native_reads() {
    let (_directory, db, session) = provenance_fixture();
    let second_tenant = db.admin_session("other-tenant");
    let mut first = db.begin(&session).unwrap();
    first.insert("durable", row("same-key", 11)).unwrap();
    first
        .grant(
            "reader",
            "tenant",
            "durable",
            db_core::AccessPolicy {
                read: true,
                denied_fields: ["value".into()].into(),
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    first.commit("first-tenant").unwrap();
    let mut second = db.begin(&second_tenant).unwrap();
    second.insert("durable", row("same-key", 99)).unwrap();
    second.commit("second-tenant").unwrap();
    let reader = db.session("reader", "tenant");
    let mut tx = db.begin(&reader).unwrap();
    let records = tx.scan("durable").unwrap();
    assert_eq!(records.rows.len(), 1);
    assert_eq!(
        records.rows[0].fields["id"].value(),
        &Value::Text("same-key".into())
    );
    assert!(!records.rows[0].fields.contains_key("value"));
    assert_eq!(tx.check_field("durable", "value"), Err(Error::Denied));
    let spoofed_tenant = db.session("reader", "other-tenant");
    assert!(matches!(
        db.begin(&spoofed_tenant).unwrap().scan("durable"),
        Err(Error::Denied)
    ));
    let mut revoke = db.begin(&session).unwrap();
    revoke
        .grant(
            "reader",
            "tenant",
            "durable",
            db_core::AccessPolicy::default(),
        )
        .unwrap();
    revoke.commit("revoke").unwrap();
    assert!(matches!(
        tx.get("durable", &key("same-key")),
        Err(Error::Denied)
    ));
}

fn durable_instruction(id: &str) -> db_core::Instruction {
    db_core::Instruction::Insert {
        table: "durable".into(),
        fields: [
            ("id".into(), db_core::Expr::Literal(Value::Text(id.into()))),
            ("value".into(), db_core::Expr::Literal(Value::Int(1))),
        ]
        .into(),
    }
}

#[test]
fn routines_propagate_false_branch_empty_loop_and_nested_return_control() {
    use db_core::{Expr, Instruction, Routine};
    let (_directory, db, session) = provenance_fixture();
    let mut setup = db.begin(&session).unwrap();
    let routines = [
        Routine {
            name: "false_branch".into(),
            params: vec!["flag".into()],
            param_types: vec![DataType::Bool],
            return_type: None,
            read_only: false,
            body: vec![
                Instruction::If {
                    condition: Expr::column("flag"),
                    then_body: vec![],
                    else_body: vec![],
                },
                durable_instruction("branch"),
            ],
        },
        Routine {
            name: "empty_loop".into(),
            params: vec![],
            param_types: vec![],
            return_type: None,
            read_only: false,
            body: vec![
                Instruction::ForEach {
                    table: "volatile".into(),
                    binding: "v".into(),
                    body: vec![],
                },
                durable_instruction("loop"),
            ],
        },
        Routine {
            name: "child".into(),
            params: vec!["flag".into()],
            param_types: vec![DataType::Bool],
            return_type: Some(DataType::Bool),
            read_only: true,
            body: vec![Instruction::Return(Expr::column("flag"))],
        },
        Routine {
            name: "parent".into(),
            params: vec!["flag".into()],
            param_types: vec![DataType::Bool],
            return_type: None,
            read_only: false,
            body: vec![
                Instruction::Call {
                    routine: "child".into(),
                    args: vec![Expr::column("flag")],
                },
                durable_instruction("nested"),
            ],
        },
    ];
    for routine in routines {
        setup.register_routine(routine).unwrap();
    }
    setup.commit("routines").unwrap();
    let flag = Datum::derived(Value::Bool(false), [Provenance::Volatile]);
    for (name, args) in [
        ("false_branch", vec![flag.clone()]),
        ("empty_loop", vec![]),
        ("parent", vec![flag]),
    ] {
        let mut tx = db.begin(&session).unwrap();
        assert_eq!(
            tx.call(name, &args),
            Err(Error::VolatilePersistence),
            "routine {name}"
        );
        assert_eq!(tx.commit(name), Err(Error::TransactionFailed));
    }
    assert!(
        db.begin(&session)
            .unwrap()
            .scan("durable")
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn after_trigger_control_cannot_make_durable_outcome_depend_on_volatile_data() {
    use db_core::{BinaryOp, Expr, Instruction, Routine, Trigger, TriggerEvent, TriggerTiming};
    let (_directory, db, session) = provenance_fixture();
    let mut memory = db.begin(&session).unwrap();
    memory.insert("volatile", row("flag", -1)).unwrap();
    memory.commit("memory").unwrap();
    let mut setup = db.begin(&session).unwrap();
    setup
        .register_routine(Routine {
            name: "conditional_validation".into(),
            params: vec![],
            param_types: vec![],
            return_type: None,
            read_only: false,
            body: vec![Instruction::ForEach {
                table: "volatile".into(),
                binding: "v".into(),
                body: vec![Instruction::If {
                    condition: Expr::Binary {
                        left: Box::new(Expr::column("v.value")),
                        op: BinaryOp::Gt,
                        right: Box::new(Expr::Literal(Value::Int(0))),
                    },
                    then_body: vec![Instruction::Raise],
                    else_body: vec![],
                }],
            }],
        })
        .unwrap();
    setup
        .register_trigger(Trigger {
            name: "after_validation".into(),
            table: "durable".into(),
            event: TriggerEvent::Insert,
            timing: TriggerTiming::After,
            order: 10,
            routine: "conditional_validation".into(),
        })
        .unwrap();
    setup.commit("trigger").unwrap();
    let mut tx = db.begin(&session).unwrap();
    assert_eq!(
        tx.insert("durable", row("outcome", 1)),
        Err(Error::VolatilePersistence)
    );
    assert_eq!(tx.commit("must-not-persist"), Err(Error::TransactionFailed));
}

#[test]
fn copy_requires_explicit_permission_and_preserves_completed_chunks() {
    let (_directory, db, session) = provenance_fixture();
    let mut memory = db.begin(&session).unwrap();
    memory.insert("volatile", row("x", 1)).unwrap();
    memory.insert("volatile", row("y", 2)).unwrap();
    memory.commit("memory").unwrap();
    assert!(matches!(
        db.start_copy(&session, "volatile", "durable", 1),
        Err(Error::Denied)
    ));
    let mut setup = db.begin(&session).unwrap();
    setup
        .grant(
            "bootstrap",
            "tenant",
            "volatile",
            db_core::AccessPolicy {
                read: true,
                write: true,
                export_volatile: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup.commit("export-grant").unwrap();
    let mut source = db.begin(&session).unwrap();
    let source_row = source.get("volatile", &key("x")).unwrap().unwrap();
    assert_eq!(
        source.insert_labeled("durable", source_row),
        Err(Error::VolatilePersistence)
    );
    drop(source);
    let mut copy = db.start_copy(&session, "volatile", "durable", 1).unwrap();
    let first = copy.next_chunk("copy-first").unwrap();
    assert_eq!(first.copied, 1);
    assert!(!first.complete);
    assert_eq!(first.receipts.len(), 1);
    assert!(first.receipts[0].durable);
    copy.cancel();
    assert!(matches!(
        copy.next_chunk("copy-second"),
        Err(Error::Cancelled)
    ));
    assert!(copy.progress().cancelled);
    let mut read = db.begin(&session).unwrap();
    assert_eq!(read.scan("durable").unwrap().rows.len(), 1);
    assert_eq!(scalar(read.get("durable", &key("x")).unwrap()), Some(1));
    assert!(read.get("durable", &key("y")).unwrap().is_none());
}

#[test]
fn copy_trigger_does_not_inherit_declassification() {
    use db_core::{Expr, Instruction, Routine, Trigger, TriggerEvent, TriggerTiming};
    let (_directory, db, session) = provenance_fixture();
    let mut memory = db.begin(&session).unwrap();
    memory.insert("volatile", row("x", 1)).unwrap();
    memory.commit("memory").unwrap();
    let mut setup = db.begin(&session).unwrap();
    setup
        .grant(
            "bootstrap",
            "tenant",
            "volatile",
            db_core::AccessPolicy {
                read: true,
                write: true,
                export_volatile: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup
        .register_routine(Routine {
            name: "tainted_new".into(),
            params: vec![],
            param_types: vec![],
            return_type: None,
            read_only: false,
            body: vec![
                Instruction::ForEach {
                    table: "volatile".into(),
                    binding: "v".into(),
                    body: vec![],
                },
                Instruction::SetNew {
                    field: "value".into(),
                    value: Expr::Literal(Value::Int(99)),
                },
            ],
        })
        .unwrap();
    setup
        .register_trigger(Trigger {
            name: "before_copy".into(),
            table: "durable".into(),
            event: TriggerEvent::Insert,
            timing: TriggerTiming::Before,
            order: 10,
            routine: "tainted_new".into(),
        })
        .unwrap();
    setup.commit("copy-trigger").unwrap();
    let mut copy = db.start_copy(&session, "volatile", "durable", 1).unwrap();
    assert!(matches!(
        copy.next_chunk("copy-rejected"),
        Err(Error::VolatilePersistence)
    ));
    assert_eq!(copy.progress().copied, 0);
    assert!(
        db.begin(&session)
            .unwrap()
            .scan("durable")
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn field_scoped_search_does_not_score_other_fields() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(Table::new(
            "products",
            ["id", "title", "body"]
                .into_iter()
                .map(|name| Column {
                    name: name.into(),
                    data_type: DataType::Text,
                    nullable: false,
                })
                .collect(),
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    setup
        .create_search_index(
            "products",
            db_core::SearchIndex::new("text", [("title".into(), 1.0), ("body".into(), 1.0)]),
        )
        .unwrap();
    for (id, body) in [
        ("x", "cotton cotton cotton cotton"),
        ("y", "unrelated material"),
    ] {
        setup
            .insert(
                "products",
                Row::from([
                    ("id".into(), Value::Text(id.into())),
                    ("title".into(), Value::Text("cotton".into())),
                    ("body".into(), Value::Text(body.into())),
                ]),
            )
            .unwrap();
    }
    setup.commit("search-setup").unwrap();
    let hits = db
        .begin(&session)
        .unwrap()
        .search("products", "text", "title:cotton", 10)
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 2);
    assert!(
        (hits[0].score - hits[1].score).abs() < 1e-12,
        "unselected field influenced score: {hits:?}"
    );
}

#[test]
fn graph_identity_includes_collection_when_endpoint_keys_match() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("suppliers", StoragePolicy::Durable))
        .unwrap();
    setup
        .create_table(table("products", StoragePolicy::Durable))
        .unwrap();
    let mut edge = Table::new(
        "supplies",
        ["id", "supplier", "product"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                data_type: DataType::Text,
                nullable: false,
            })
            .collect(),
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    edge.edge = Some(db_core::EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "products".into(),
        from_columns: vec!["supplier".into()],
        to_columns: vec!["product".into()],
    });
    setup.create_table(edge).unwrap();
    setup.insert("suppliers", row("same-key", 1)).unwrap();
    setup.insert("products", row("same-key", 2)).unwrap();
    setup
        .insert(
            "supplies",
            Row::from([
                ("id".into(), Value::Text("edge".into())),
                ("supplier".into(), Value::Text("same-key".into())),
                ("product".into(), Value::Text("same-key".into())),
            ]),
        )
        .unwrap();
    setup.commit("graph-setup").unwrap();
    let reachable = db
        .begin(&session)
        .unwrap()
        .traverse("supplies", &key("same-key"), 1, false)
        .unwrap();
    assert_eq!(reachable.rows.len(), 1);
    assert_eq!(reachable.rows[0].fields["value"].value(), &Value::Int(2));
}

#[test]
fn filtered_writes_require_explicit_constraint_probe_permission() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    let mut definition = table("records", StoragePolicy::Durable);
    definition.unique.push(vec!["value".into()]);
    setup.create_table(definition).unwrap();
    setup.insert("records", row("hidden", 7)).unwrap();
    setup.commit("setup").unwrap();
    let predicate = db_core::Expr::eq(
        db_core::Expr::column("id"),
        db_core::Expr::Literal(Value::Text("visible".into())),
    );
    let mut policy = db_core::AccessPolicy {
        read: true,
        write: true,
        using: Some(predicate.clone()),
        check: Some(predicate),
        ..db_core::AccessPolicy::default()
    };
    let mut rejected = db.begin(&session).unwrap();
    assert!(matches!(
        rejected.grant("writer", "tenant", "records", policy.clone()),
        Err(Error::Validation(_))
    ));
    assert_eq!(
        rejected.commit("rejected-grant"),
        Err(Error::TransactionFailed)
    );
    policy.constraint_probe = true;
    let mut allowed = db.begin(&session).unwrap();
    allowed
        .grant("writer", "tenant", "records", policy)
        .unwrap();
    allowed.commit("explicit-probe-grant").unwrap();
    let writer = db.session("writer", "tenant");
    let mut tx = db.begin(&writer).unwrap();
    assert!(tx.scan("records").unwrap().rows.is_empty());
    // Explicit probe permission acknowledges this observable constraint result.
    assert_eq!(
        tx.insert("records", row("visible", 7)),
        Err(Error::Constraint)
    );
}

#[test]
fn completed_privileged_copy_is_durable_after_source_restart() {
    let (directory, db, session) = provenance_fixture();
    let mut memory = db.begin(&session).unwrap();
    memory.insert("volatile", row("x", 1)).unwrap();
    memory.insert("volatile", row("y", 2)).unwrap();
    memory.commit("memory").unwrap();
    let mut setup = db.begin(&session).unwrap();
    setup
        .grant(
            "bootstrap",
            "tenant",
            "volatile",
            db_core::AccessPolicy {
                read: true,
                write: true,
                export_volatile: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup.commit("export-grant").unwrap();
    let mut copy = db.start_copy(&session, "volatile", "durable", 1).unwrap();
    assert!(!copy.next_chunk("copy-1").unwrap().complete);
    let complete = copy.next_chunk("copy-2").unwrap();
    assert!(complete.complete);
    assert_eq!(complete.copied, 2);
    assert_eq!(complete.receipts.len(), 2);
    drop(copy);
    drop(session);
    drop(db);
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    assert!(tx.scan("volatile").unwrap().rows.is_empty());
    assert_eq!(tx.scan("durable").unwrap().rows.len(), 2);
    assert_eq!(scalar(tx.get("durable", &key("x")).unwrap()), Some(1));
    assert_eq!(scalar(tx.get("durable", &key("y")).unwrap()), Some(2));
    assert_eq!(
        db.lookup_receipt(&session, "copy-2").unwrap(),
        complete.receipts.last().cloned()
    );
}

#[test]
fn cross_model_indexes_share_overlay_snapshot_commit_and_restore() {
    use db_core::{EdgeType, IndexState, JsonPathIndex, OrderedIndex, SearchIndex};
    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("database");
    let backup_path = directory.path().join("backup");
    let db = Database::open(&database_path, [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("suppliers", StoragePolicy::Durable))
        .unwrap();
    setup
        .create_table(Table::new(
            "products",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
                Column {
                    name: "title".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
                Column {
                    name: "attributes".into(),
                    data_type: DataType::Json { schema: None },
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    setup
        .create_index(
            "products",
            OrderedIndex {
                name: "title".into(),
                columns: vec!["title".into()],
                unique: false,
                state: IndexState::Ready,
            },
        )
        .unwrap();
    setup
        .create_json_index(
            "products",
            JsonPathIndex {
                name: "gsm".into(),
                field: "attributes".into(),
                path: "$.gsm".into(),
                data_type: DataType::Int,
                state: IndexState::Ready,
            },
        )
        .unwrap();
    setup
        .create_search_index(
            "products",
            SearchIndex::new("text", [("title".into(), 1.0)]),
        )
        .unwrap();
    let mut edge = Table::new(
        "supplies",
        ["id", "supplier", "product"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                data_type: DataType::Text,
                nullable: false,
            })
            .collect(),
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    edge.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "suppliers".into(),
        to_table: "products".into(),
        from_columns: vec!["supplier".into()],
        to_columns: vec!["product".into()],
    });
    setup.create_table(edge).unwrap();
    setup.insert("suppliers", row("s1", 1)).unwrap();
    setup.commit("schema").unwrap();
    let product = |title: &str, gsm: i64| {
        Row::from([
            ("id".into(), Value::Text("p1".into())),
            ("title".into(), Value::Text(title.into())),
            (
                "attributes".into(),
                Value::Json(serde_json::json!({"gsm":gsm})),
            ),
        ])
    };
    let edge_row = |id: &str| {
        Row::from([
            ("id".into(), Value::Text(id.into())),
            ("supplier".into(), Value::Text("s1".into())),
            ("product".into(), Value::Text("p1".into())),
        ])
    };
    let verify = |tx: &mut CoreTransaction, title: &str, gsm: i64, edge: &str| {
        let scan = tx.scan("products").unwrap();
        assert_eq!(scan.rows.len(), 1);
        let ordered = tx.lookup_index("products", "title", &key(title)).unwrap();
        let json = tx
            .lookup_index("products", "gsm", &vec![Value::Int(gsm)])
            .unwrap();
        assert_eq!(
            ordered
                .rows
                .iter()
                .map(LabeledRow::values)
                .collect::<Vec<_>>(),
            scan.rows.iter().map(LabeledRow::values).collect::<Vec<_>>()
        );
        assert_eq!(
            json.rows.iter().map(LabeledRow::values).collect::<Vec<_>>(),
            scan.rows.iter().map(LabeledRow::values).collect::<Vec<_>>()
        );
        let hits = tx
            .search(
                "products",
                "text",
                title.split_whitespace().next().unwrap(),
                10,
            )
            .unwrap();
        assert_eq!(hits.hits.len(), 1);
        assert_eq!(hits.hits[0].row.values(), scan.rows[0].values());
        // Independent one-document BM25 oracle: tf=1, df=N=1, dl=avgdl.
        assert!((hits.hits[0].score - (4.0_f64 / 3.0).ln()).abs() < 1e-12);
        let graph = tx.traverse("supplies", &key("s1"), 1, false).unwrap();
        assert_eq!(graph.rows.len(), 1);
        assert_eq!(
            graph.rows[0].fields["title"].value(),
            &Value::Text(title.into())
        );
        assert_eq!(
            graph.rows[0].fields["__edge_id"].value(),
            &Value::Array(key(edge))
        );
    };
    let mut old_empty = db.begin(&session).unwrap();
    let mut writer = db.begin(&session).unwrap();
    writer
        .insert("products", product("cotton fabric", 180))
        .unwrap();
    writer.insert("supplies", edge_row("e1")).unwrap();
    verify(&mut writer, "cotton fabric", 180, "e1");
    assert!(old_empty.scan("products").unwrap().rows.is_empty());
    assert!(
        old_empty
            .search("products", "text", "cotton", 10)
            .unwrap()
            .hits
            .is_empty()
    );
    writer.commit("publication").unwrap();
    assert!(
        old_empty
            .lookup_index("products", "gsm", &vec![Value::Int(180)])
            .unwrap()
            .rows
            .is_empty()
    );
    let mut old_product = db.begin(&session).unwrap();
    verify(&mut old_product, "cotton fabric", 180, "e1");
    let mut update = db.begin(&session).unwrap();
    update
        .put("products", product("polyester yarn", 220))
        .unwrap();
    update.delete("supplies", &key("e1")).unwrap();
    update.insert("supplies", edge_row("e2")).unwrap();
    verify(&mut update, "polyester yarn", 220, "e2");
    assert!(
        update
            .lookup_index("products", "gsm", &vec![Value::Int(180)])
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        update
            .search("products", "text", "cotton", 10)
            .unwrap()
            .hits
            .is_empty()
    );
    update.commit("update").unwrap();
    verify(&mut old_product, "cotton fabric", 180, "e1");
    db.check_integrity().unwrap();
    db.backup(&session, &backup_path).unwrap();
    drop(old_product);
    drop(old_empty);
    drop(session);
    drop(db);
    let db = Database::open(&database_path, [7; 32]).unwrap();
    verify(
        &mut db.begin(&db.admin_session("tenant")).unwrap(),
        "polyester yarn",
        220,
        "e2",
    );
    let restored = Database::open(&backup_path, [7; 32]).unwrap();
    verify(
        &mut restored.begin(&restored.admin_session("tenant")).unwrap(),
        "polyester yarn",
        220,
        "e2",
    );
    restored.check_integrity().unwrap();
}

#[test]
fn empty_catch_handler_does_not_clear_volatile_error_provenance() {
    use db_core::{BinaryOp, Expr, Instruction, Routine};
    let (_directory, db, session) = provenance_fixture();
    let mut setup = db.begin(&session).unwrap();
    setup
        .register_routine(Routine {
            name: "caught_volatile_error".into(),
            params: vec!["divisor".into()],
            param_types: vec![DataType::Int],
            return_type: None,
            read_only: false,
            body: vec![
                Instruction::TryCatch {
                    body: vec![Instruction::Let {
                        name: "result".into(),
                        value: Expr::Binary {
                            left: Box::new(Expr::Literal(Value::Int(1))),
                            op: BinaryOp::Div,
                            right: Box::new(Expr::column("divisor")),
                        },
                    }],
                    handler: vec![],
                },
                durable_instruction("after-catch"),
            ],
        })
        .unwrap();
    setup.commit("exception-routine").unwrap();
    let mut tx = db.begin(&session).unwrap();
    let zero = Datum::derived(Value::Int(0), [Provenance::Volatile]);
    assert_eq!(
        tx.call("caught_volatile_error", &[zero]),
        Err(Error::VolatilePersistence)
    );
    assert_eq!(
        tx.commit("caught-error-must-not-persist"),
        Err(Error::TransactionFailed)
    );
}

#[test]
fn receipt_scope_encoding_separates_tenant_and_request_delimiters() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let mut setup = db.begin(&db.admin_session("a")).unwrap();
    setup
        .create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    for tenant in ["a", "a:b"] {
        setup
            .grant(
                "p",
                tenant,
                "records",
                db_core::AccessPolicy {
                    read: true,
                    write: true,
                    ..db_core::AccessPolicy::default()
                },
            )
            .unwrap();
    }
    setup.commit("setup").unwrap();
    let first_session = db.session("p", "a");
    let second_session = db.session("p", "a:b");
    let mut first = db.begin(&first_session).unwrap();
    first.insert("records", row("x", 1)).unwrap();
    first.bind_request_digest([0x44; 32]);
    let receipt_a = first.commit("b:c").unwrap();
    let mut second = db.begin(&second_session).unwrap();
    second.insert("records", row("x", 2)).unwrap();
    second.bind_request_digest([0x44; 32]);
    let receipt_b = second.commit("c").unwrap();
    assert_ne!(receipt_a.sequence, receipt_b.sequence);
    assert_eq!(
        scalar(
            db.begin(&first_session)
                .unwrap()
                .get("records", &key("x"))
                .unwrap()
        ),
        Some(1)
    );
    assert_eq!(
        scalar(
            db.begin(&second_session)
                .unwrap()
                .get("records", &key("x"))
                .unwrap()
        ),
        Some(2)
    );
    assert_eq!(
        db.lookup_receipt(&first_session, "b:c").unwrap(),
        Some(receipt_a)
    );
    assert_eq!(
        db.lookup_receipt(&second_session, "c").unwrap(),
        Some(receipt_b)
    );
    assert!(db.lookup_receipt(&first_session, "c").unwrap().is_none());
}

#[test]
fn volatile_rebuild_receipt_digest_is_independent_of_volatile_keys_and_values() {
    let directory = tempfile::tempdir().unwrap();
    let mut digests = Vec::new();
    for (case, canary, value) in [
        (0, "VOLATILE_METADATA_CANARY_ALPHA", 17),
        (1, "VOLATILE_METADATA_CANARY_BETA", 29),
    ] {
        let path = directory.path().join(case.to_string());
        let db = Database::open(&path, [7; 32]).unwrap();
        let session = db.admin_session("tenant");
        let mut setup = db.begin(&session).unwrap();
        setup
            .create_table(table("volatile", StoragePolicy::MemoryOnly))
            .unwrap();
        setup
            .create_index(
                "volatile",
                db_core::OrderedIndex {
                    name: "by_value".into(),
                    columns: vec!["value".into()],
                    unique: false,
                    state: db_core::IndexState::Ready,
                },
            )
            .unwrap();
        setup.commit("schema-control").unwrap();
        let mut memory = db.begin(&session).unwrap();
        memory.insert("volatile", row(canary, value)).unwrap();
        memory.commit("memory-control").unwrap();
        let mut rebuild = db.begin(&session).unwrap();
        rebuild.rebuild_index("volatile").unwrap();
        digests.push(rebuild.commit("rebuild-control").unwrap().digest);
        drop(session);
        drop(db);
        let (_store, recovery) = db_core::storage::Store::open(&path, [7; 32]).unwrap();
        let key_hex = canary
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        for bytes in recovery.checkpoint.into_iter().chain(recovery.batches) {
            assert!(
                !bytes
                    .windows(canary.len())
                    .any(|part| part == canary.as_bytes())
            );
            assert!(
                !bytes
                    .windows(key_hex.len())
                    .any(|part| part == key_hex.as_bytes())
            );
        }
    }
    assert_eq!(
        digests[0], digests[1],
        "durable metadata digest encoded volatile payload or key"
    );
}

#[test]
fn native_ddl_rejects_missing_foreign_key_and_invalid_edge_columns() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("parents", StoragePolicy::Durable))
        .unwrap();
    setup.commit("parent").unwrap();
    let mut bad_fk = table("bad_fk", StoragePolicy::Durable);
    bad_fk.foreign_keys.push(db_core::ForeignKey {
        on_delete: Default::default(),
        columns: vec!["missing".into()],
        parent_table: "parents".into(),
        parent_columns: vec!["id".into()],
    });
    let mut bad_edge = table("bad_edge", StoragePolicy::Durable);
    bad_edge.edge = Some(db_core::EdgeType {
        on_delete: Default::default(),
        from_table: "parents".into(),
        to_table: "parents".into(),
        from_columns: vec!["id".into()],
        to_columns: vec!["missing".into()],
    });
    let mut wrong_type = table("wrong_type", StoragePolicy::Durable);
    wrong_type.edge = Some(db_core::EdgeType {
        on_delete: Default::default(),
        from_table: "parents".into(),
        to_table: "parents".into(),
        from_columns: vec!["value".into()],
        to_columns: vec!["id".into()],
    });
    for definition in [bad_fk, bad_edge, wrong_type] {
        let name = definition.name.clone();
        let mut tx = db.begin(&session).unwrap();
        assert!(
            matches!(tx.create_table(definition), Err(Error::Validation(_))),
            "invalid descriptor accepted: {name}"
        );
        assert_eq!(tx.commit(name.clone()), Err(Error::TransactionFailed));
        assert!(matches!(
            db.begin(&session).unwrap().table(&name),
            Err(Error::NotFound)
        ));
    }
}

#[test]
fn denied_json_array_paths_redact_without_shifting_and_guard_final_trigger_values() {
    use db_core::{Expr, Instruction, Routine, Trigger, TriggerEvent, TriggerTiming};
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let original = serde_json::json!({"items":[{"secret":"hidden","public":"shown"},"hidden-element","visible-element"]});
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(Table::new(
            "documents",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
                Column {
                    name: "payload".into(),
                    data_type: DataType::Json { schema: None },
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    setup
        .insert(
            "documents",
            Row::from([
                ("id".into(), Value::Text("d".into())),
                ("payload".into(), Value::Json(original.clone())),
            ]),
        )
        .unwrap();
    setup
        .grant(
            "writer",
            "tenant",
            "documents",
            db_core::AccessPolicy {
                read: true,
                write: true,
                denied_paths: [(
                    "payload".into(),
                    vec!["$.items[0].secret".into(), "$.items[1]".into()],
                )]
                .into(),
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup.register_routine(Routine { name: "tamper_hidden".into(), params: vec![], param_types: vec![], return_type: None, read_only: false,
        body: vec![Instruction::SetNew { field: "payload".into(), value: Expr::Literal(Value::Json(serde_json::json!({"items":[{"secret":"changed","public":"shown"},"hidden-element","visible-element"]}))) }],
    }).unwrap();
    setup
        .register_trigger(Trigger {
            name: "before_update".into(),
            table: "documents".into(),
            event: TriggerEvent::Update,
            timing: TriggerTiming::Before,
            order: 1,
            routine: "tamper_hidden".into(),
        })
        .unwrap();
    setup.commit("setup").unwrap();
    let writer = db.session("writer", "tenant");
    let mut read = db.begin(&writer).unwrap();
    let visible = read.get("documents", &key("d")).unwrap().unwrap();
    assert_eq!(
        visible.fields["payload"].value(),
        &Value::Json(serde_json::json!({"items":[{"public":"shown"},null,"visible-element"]}))
    );
    let mut update = db.begin(&writer).unwrap();
    assert_eq!(
        update.patch_labeled("documents", &key("d"), LabeledRow::default()),
        Err(Error::Denied)
    );
    assert_eq!(update.commit("tamper"), Err(Error::TransactionFailed));
    let stored = db
        .begin(&session)
        .unwrap()
        .get("documents", &key("d"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.fields["payload"].value(), &Value::Json(original));
}

#[test]
fn routine_revocation_and_credential_callback_stop_stale_transactions() {
    use db_core::{Expr, Instruction, Routine};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (_directory, db, session) = provenance_fixture();
    let mut setup = db.begin(&session).unwrap();
    setup
        .register_routine(Routine {
            name: "answer".into(),
            params: vec![],
            param_types: vec![],
            return_type: Some(DataType::Int),
            read_only: true,
            body: vec![Instruction::Return(Expr::Literal(Value::Int(42)))],
        })
        .unwrap();
    setup
        .grant(
            "reader",
            "tenant",
            "@routine:answer",
            db_core::AccessPolicy {
                read: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup
        .grant(
            "reader",
            "tenant",
            "durable",
            db_core::AccessPolicy {
                read: true,
                write: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    setup.commit("grants").unwrap();
    let reader = db.session("reader", "tenant");
    let mut stale = db.begin(&reader).unwrap();
    assert_eq!(stale.call("answer", &[]).unwrap().value(), &Value::Int(42));
    let mut revoke = db.begin(&session).unwrap();
    revoke
        .grant(
            "reader",
            "tenant",
            "@routine:answer",
            db_core::AccessPolicy::default(),
        )
        .unwrap();
    revoke.commit("revoke-routine").unwrap();
    assert_eq!(stale.call("answer", &[]), Err(Error::Denied));
    assert_eq!(
        db.begin(&reader).unwrap().call("answer", &[]),
        Err(Error::Denied)
    );
    let valid = Arc::new(AtomicBool::new(true));
    let captured = valid.clone();
    let credential = reader.with_revalidator(move || captured.load(Ordering::SeqCst));
    let mut staged = db.begin(&credential).unwrap();
    staged.insert("durable", row("credential", 7)).unwrap();
    let mut pending_read = db.begin(&credential).unwrap();
    valid.store(false, Ordering::SeqCst);
    assert!(matches!(pending_read.scan("durable"), Err(Error::Denied)));
    assert_eq!(staged.commit("expired-credential"), Err(Error::Denied));
    assert!(matches!(db.begin(&credential), Err(Error::Denied)));
    assert!(
        db.begin(&session)
            .unwrap()
            .scan("durable")
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn copy_chunk_replay_returns_original_progress_without_advancing() {
    let (_directory, db, session) = provenance_fixture();
    let mut memory = db.begin(&session).unwrap();
    memory.insert("volatile", row("x", 1)).unwrap();
    memory.insert("volatile", row("y", 2)).unwrap();
    memory.commit("memory").unwrap();
    let mut grant = db.begin(&session).unwrap();
    grant
        .grant(
            "bootstrap",
            "tenant",
            "volatile",
            db_core::AccessPolicy {
                read: true,
                write: true,
                export_volatile: true,
                ..db_core::AccessPolicy::default()
            },
        )
        .unwrap();
    grant.commit("export").unwrap();
    let mut copy = db.start_copy(&session, "volatile", "durable", 1).unwrap();
    let first = copy.next_chunk("chunk-first").unwrap();
    let replay = copy.next_chunk("chunk-first").unwrap();
    assert_eq!(replay.copied, first.copied);
    assert_eq!(replay.complete, first.complete);
    assert_eq!(replay.receipts, first.receipts);
    assert_eq!(copy.progress().copied, 1);
    assert_eq!(
        db.begin(&session)
            .unwrap()
            .scan("durable")
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(copy.next_chunk("chunk-second").unwrap().complete);
    assert_eq!(copy.next_chunk("chunk-first").unwrap().copied, 1);
    assert_eq!(copy.progress().copied, 2);
}

#[test]
fn dropping_redundant_unique_index_preserves_declared_constraint() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    let mut descriptor = table("records", StoragePolicy::Durable);
    descriptor.unique.push(vec!["value".into()]);
    setup.create_table(descriptor).unwrap();
    setup
        .create_index(
            "records",
            db_core::OrderedIndex {
                name: "redundant".into(),
                columns: vec!["value".into()],
                unique: true,
                state: db_core::IndexState::Ready,
            },
        )
        .unwrap();
    setup.insert("records", row("x", 7)).unwrap();
    setup.commit("setup").unwrap();
    let mut drop = db.begin(&session).unwrap();
    drop.drop_index("records", "redundant").unwrap();
    drop.commit("drop").unwrap();
    let mut tx = db.begin(&session).unwrap();
    assert_eq!(
        tx.table("records").unwrap().unique,
        vec![vec!["value".to_owned()]]
    );
    assert_eq!(tx.insert("records", row("y", 7)), Err(Error::Constraint));
}

#[test]
fn zero_retention_receipt_cannot_silently_replay_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let limits = db_core::Limits {
        receipt_retention_seconds: 0,
        ..db_core::Limits::default()
    };
    let db = Database::open(directory.path(), [7; 32])
        .unwrap()
        .with_limits(limits.clone());
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    setup.commit("schema").unwrap();
    let mut first = db.begin(&session).unwrap();
    first.insert("records", row("x", 1)).unwrap();
    first.commit("expired-id").unwrap();
    assert_eq!(
        db.lookup_receipt(&session, "expired-id"),
        Err(Error::ReceiptExpired)
    );
    drop(session);
    drop(db);
    let db = Database::open(directory.path(), [7; 32])
        .unwrap()
        .with_limits(limits);
    let session = db.admin_session("tenant");
    assert_eq!(
        db.lookup_receipt(&session, "expired-id"),
        Err(Error::ReceiptExpired)
    );
    let mut retry = db.begin(&session).unwrap();
    retry.put("records", row("x", 1)).unwrap();
    assert_eq!(retry.commit("expired-id"), Err(Error::ReceiptExpired));
    assert_eq!(
        scalar(
            db.begin(&session)
                .unwrap()
                .get("records", &key("x"))
                .unwrap()
        ),
        Some(1)
    );
}
