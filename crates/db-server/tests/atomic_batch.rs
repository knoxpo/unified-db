mod support;
use db_client::{Client, ClientError};
use db_core::{
    Column, DataType, Error, Expr, IndexState, Instruction, JsonPathIndex, Routine, Row,
    SearchIndex, StoragePolicy, Table, Value, VersionToken,
    wire::{Operation, Output},
};
use std::collections::BTreeMap;
use support::*;

fn key_of(id: &str) -> Vec<Value> {
    vec![Value::Text(id.into())]
}
fn doc(id: &str, caption: &str, n: i64) -> Row {
    BTreeMap::from([
        ("id".into(), Value::Text(id.into())),
        ("caption".into(), Value::Text(caption.into())),
        ("payload".into(), Value::Json(serde_json::json!({"n":n}))),
    ])
}
fn docs(client: &mut Client) {
    let mut descriptor = Table::new(
        "docs",
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "caption".into(),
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
    );
    descriptor.json_indexes.push(JsonPathIndex {
        name: "n_idx".into(),
        field: "payload".into(),
        path: "$.n".into(),
        data_type: DataType::Int,
        state: IndexState::Ready,
    });
    descriptor
        .search
        .push(SearchIndex::new("caption_text", [("caption".into(), 1.0)]));
    receipt(
        client
            .execute(None, "docs-schema", Operation::CreateTable(descriptor))
            .unwrap(),
    );
    receipt(
        client
            .execute(
                None,
                "docs-routine",
                Operation::RegisterRoutine(Routine {
                    name: "replace_doc".into(),
                    params: vec!["id".into(), "caption".into(), "payload".into()],
                    param_types: vec![
                        DataType::Text,
                        DataType::Text,
                        DataType::Json { schema: None },
                    ],
                    return_type: None,
                    read_only: false,
                    body: vec![Instruction::Put {
                        table: "docs".into(),
                        fields: ["id", "caption", "payload"]
                            .map(|name| (name.into(), Expr::column(name)))
                            .into(),
                    }],
                }),
            )
            .unwrap(),
    );
}
fn get(
    client: &mut Client,
    tx: Option<u64>,
    table: &str,
    id: &str,
) -> (Option<Row>, Option<VersionToken>) {
    match client
        .execute(
            tx,
            format!("get-{table}-{id}"),
            Operation::Get {
                table: table.into(),
                key: key_of(id),
            },
        )
        .unwrap()
    {
        Output::Record { row, version } => (row, version),
        output => panic!("expected record, got {output:?}"),
    }
}
fn outcome(client: &mut Client, id: &str) -> Option<db_core::CommitReceipt> {
    match client
        .execute(
            None,
            format!("lookup-{id}"),
            Operation::Outcome { id: id.into() },
        )
        .unwrap()
    {
        Output::Outcome(value) => value,
        output => panic!("expected outcome, got {output:?}"),
    }
}
fn records(client: &mut Client) {
    receipt(
        client
            .execute(
                None,
                "records-schema",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
}
fn insert(id: &str, value: &str) -> Operation {
    Operation::Insert {
        table: "records".into(),
        row: row(id, value),
    }
}

#[test]
fn mixed_protocol_batch_publishes_once_replays_and_survives_server_restart() {
    let running = Running::new();
    let mut client = running.client("admin");
    docs(&mut client);
    client
        .atomic_batch(
            "seed",
            vec![
                Operation::Insert {
                    table: "docs".into(),
                    row: doc("p1", "old", 1),
                },
                Operation::Insert {
                    table: "docs".into(),
                    row: doc("gone", "discard", 0),
                },
            ],
        )
        .unwrap()
        .unwrap();
    let mut old = running.client("admin");
    let old_tx = old.begin().unwrap();
    assert_eq!(
        get(&mut old, Some(old_tx), "docs", "p1").0,
        Some(doc("p1", "old", 1))
    );
    let expected = get(&mut client, None, "docs", "p1").1;
    let operations = vec![
        Operation::Cas {
            table: "docs".into(),
            key: key_of("p1"),
            expected,
            row: doc("p1", "cas", 1),
        },
        Operation::PatchJson {
            table: "docs".into(),
            key: key_of("p1"),
            field: "payload".into(),
            path: "$.n".into(),
            replacement: Some(Value::Json(serde_json::json!(2))),
        },
        Operation::Sql {
            query: "UPDATE docs SET caption = $1 WHERE id = $2".into(),
            params: vec![Value::Text("sql".into()), Value::Text("p1".into())],
        },
        Operation::Call {
            routine: "replace_doc".into(),
            args: vec![
                Value::Text("p1".into()),
                Value::Text("called".into()),
                Value::Json(serde_json::json!({"n":2})),
            ],
        },
        Operation::Insert {
            table: "docs".into(),
            row: doc("p2", "inserted", 3),
        },
        Operation::Put {
            table: "docs".into(),
            row: doc("p2", "put", 4),
        },
        Operation::Delete {
            table: "docs".into(),
            key: key_of("gone"),
        },
        Operation::Sql {
            query: "SELECT id FROM docs ORDER BY id".into(),
            params: vec![],
        },
    ];
    let committed = client
        .atomic_batch("mixed-batch", operations.clone())
        .unwrap()
        .unwrap();
    assert_eq!(
        get(&mut old, Some(old_tx), "docs", "p1").0,
        Some(doc("p1", "old", 1))
    );
    assert_eq!(get(&mut old, Some(old_tx), "docs", "p2").0, None);
    assert_eq!(
        get(&mut client, None, "docs", "p1").0,
        Some(doc("p1", "called", 2))
    );
    assert_eq!(
        get(&mut client, None, "docs", "p2").0,
        Some(doc("p2", "put", 4))
    );
    assert_eq!(get(&mut client, None, "docs", "gone").0, None);
    assert!(
        matches!(client.execute(None,"search-current",Operation::Search{table:"docs".into(),index:"caption_text".into(),query:"called".into(),limit:10}).unwrap(),Output::Search(hits) if hits.len()==1 && hits[0].key==key_of("p1"))
    );
    assert_eq!(
        client
            .atomic_batch("mixed-batch", operations.clone())
            .unwrap(),
        Some(committed.clone())
    );
    let mut mismatch = operations.clone();
    mismatch.push(Operation::Delete {
        table: "docs".into(),
        key: key_of("absent"),
    });
    assert!(matches!(
        client.atomic_batch("mixed-batch", mismatch),
        Err(ClientError::Database(Error::RequestMismatch))
    ));
    assert_eq!(outcome(&mut client, "mixed-batch"), Some(committed.clone()));
    old.rollback(old_tx).unwrap();
    drop(old);
    drop(client);
    running.handle.database().check_integrity().unwrap();
    let restarted = running.restart();
    let mut client = restarted.client("admin");
    assert_eq!(outcome(&mut client, "mixed-batch"), Some(committed.clone()));
    assert_eq!(
        client.atomic_batch("mixed-batch", operations).unwrap(),
        Some(committed)
    );
    assert_eq!(
        get(&mut client, None, "docs", "p1").0,
        Some(doc("p1", "called", 2))
    );
    assert_eq!(
        get(&mut client, None, "docs", "p2").0,
        Some(doc("p2", "put", 4))
    );
    assert_eq!(get(&mut client, None, "docs", "gone").0, None);
    restarted.handle.database().check_integrity().unwrap();
}

#[test]
fn late_batch_constraint_failure_leaves_no_rows_or_receipt() {
    let running = Running::new();
    let mut client = running.client("admin");
    records(&mut client);
    client
        .atomic_batch("seed", vec![insert("existing", "original")])
        .unwrap()
        .unwrap();
    let failed = client.atomic_batch(
        "late-failure",
        vec![
            insert("first", "must-rollback"),
            Operation::Sql {
                query: "INSERT INTO records VALUES ('second', 'must-rollback')".into(),
                params: vec![],
            },
            insert("existing", "duplicate"),
        ],
    );
    assert!(matches!(
        failed,
        Err(ClientError::Database(Error::Constraint))
    ));
    assert_eq!(get(&mut client, None, "records", "first").0, None);
    assert_eq!(get(&mut client, None, "records", "second").0, None);
    assert_eq!(
        get(&mut client, None, "records", "existing").0,
        Some(row("existing", "original"))
    );
    assert_eq!(outcome(&mut client, "late-failure"), None);
    client
        .atomic_batch("late-failure", vec![insert("first", "later-valid")])
        .unwrap()
        .unwrap();
    assert_eq!(
        get(&mut client, None, "records", "first").0,
        Some(row("first", "later-valid"))
    );
}

#[test]
fn explicit_transaction_batches_obey_savepoints_and_publish_only_at_commit() {
    let running = Running::new();
    let mut owner = running.client("admin");
    records(&mut owner);
    owner
        .atomic_batch("seed", vec![insert("existing", "original")])
        .unwrap()
        .unwrap();
    let mut observer = running.client("admin");
    let old = observer.begin().unwrap();
    let tx = owner.begin().unwrap();
    owner
        .execute(Some(tx), "prefix", insert("prefix", "survives"))
        .unwrap();
    let Output::Savepoint(point) = owner
        .execute(Some(tx), "save-before-batch", Operation::Savepoint)
        .unwrap()
    else {
        panic!("expected savepoint")
    };
    assert!(matches!(
        owner.execute(
            Some(tx),
            "failing-batch",
            Operation::AtomicBatch {
                operations: vec![
                    insert("discard", "temporary"),
                    insert("existing", "duplicate")
                ]
            }
        ),
        Err(ClientError::Database(Error::Constraint))
    ));
    assert!(matches!(
        owner.execute(
            Some(tx),
            "failed-read",
            Operation::Get {
                table: "records".into(),
                key: key_of("prefix")
            }
        ),
        Err(ClientError::Database(Error::TransactionFailed))
    ));
    owner
        .execute(
            Some(tx),
            "recover",
            Operation::RollbackTo { savepoint: point },
        )
        .unwrap();
    assert_eq!(
        get(&mut owner, Some(tx), "records", "prefix").0,
        Some(row("prefix", "survives"))
    );
    assert_eq!(get(&mut owner, Some(tx), "records", "discard").0, None);
    assert!(matches!(
        owner
            .execute(
                Some(tx),
                "staged-batch",
                Operation::AtomicBatch {
                    operations: vec![
                        insert("staged", "temporary"),
                        Operation::Sql {
                            query: "UPDATE records SET secret = 'changed' WHERE id = 'prefix'"
                                .into(),
                            params: vec![]
                        }
                    ]
                }
            )
            .unwrap(),
        Output::Ok
    ));
    assert_eq!(
        get(&mut owner, Some(tx), "records", "staged").0,
        Some(row("staged", "temporary"))
    );
    assert_eq!(get(&mut observer, Some(old), "records", "staged").0, None);
    owner
        .execute(
            Some(tx),
            "undo-successful-batch",
            Operation::RollbackTo { savepoint: point },
        )
        .unwrap();
    assert_eq!(get(&mut owner, Some(tx), "records", "staged").0, None);
    assert_eq!(
        get(&mut owner, Some(tx), "records", "prefix").0,
        Some(row("prefix", "survives"))
    );
    owner.commit(tx, "outer-commit").unwrap();
    assert_eq!(get(&mut observer, Some(old), "records", "prefix").0, None);
    observer.rollback(old).unwrap();
    assert_eq!(
        get(&mut observer, None, "records", "prefix").0,
        Some(row("prefix", "survives"))
    );
    assert_eq!(outcome(&mut owner, "staged-batch"), None);
    assert!(outcome(&mut owner, "outer-commit").is_some());
}

#[test]
fn no_write_batches_have_no_receipt_and_false_cas_does_not_abort_other_writes() {
    let running = Running::new();
    let mut client = running.client("admin");
    records(&mut client);
    client
        .atomic_batch("seed", vec![insert("existing", "original")])
        .unwrap()
        .unwrap();
    let noops = [
        Operation::Delete {
            table: "records".into(),
            key: key_of("missing"),
        },
        Operation::Cas {
            table: "records".into(),
            key: key_of("existing"),
            expected: None,
            row: row("existing", "must-not-write"),
        },
        Operation::Sql {
            query: "SELECT id FROM records".into(),
            params: vec![],
        },
        Operation::Sql {
            query: "UPDATE records SET secret = 'unused' WHERE id = 'missing'".into(),
            params: vec![],
        },
    ];
    for (number, operation) in noops.into_iter().enumerate() {
        let id = format!("no-write-{number}");
        assert_eq!(client.atomic_batch(&id, vec![operation]).unwrap(), None);
        assert_eq!(outcome(&mut client, &id), None);
    }
    let committed = client
        .atomic_batch(
            "false-cas-plus-write",
            vec![
                Operation::Cas {
                    table: "records".into(),
                    key: key_of("existing"),
                    expected: None,
                    row: row("existing", "must-not-write"),
                },
                insert("other", "committed"),
            ],
        )
        .unwrap();
    assert!(committed.is_some());
    assert_eq!(
        get(&mut client, None, "records", "existing").0,
        Some(row("existing", "original"))
    );
    assert_eq!(
        get(&mut client, None, "records", "other").0,
        Some(row("other", "committed"))
    );
}

#[test]
fn operation_count_and_nested_control_errors_roll_back_the_whole_batch() {
    let running = Running::new();
    let mut client = running.client("admin");
    records(&mut client);
    assert!(matches!(
        client.atomic_batch("empty", vec![]),
        Err(ClientError::Database(Error::ResourceLimit(_)))
    ));
    assert!(matches!(
        client.atomic_batch("too-many", vec![insert("limit", "value"); 1001]),
        Err(ClientError::Database(Error::ResourceLimit(_)))
    ));
    for (index, invalid) in [
        Operation::AtomicBatch {
            operations: vec![insert("nested", "discard")],
        },
        Operation::Commit,
        Operation::Savepoint,
        Operation::Scan {
            table: "records".into(),
        },
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("unsupported-{index}");
        assert!(matches!(
            client.atomic_batch(&id, vec![insert("first", "discard"), invalid]),
            Err(ClientError::Database(Error::Unsupported(_)))
        ));
        assert_eq!(get(&mut client, None, "records", "first").0, None);
        assert_eq!(get(&mut client, None, "records", "nested").0, None);
        assert_eq!(outcome(&mut client, &id), None);
    }
    client
        .atomic_batch(
            "maximum",
            vec![
                Operation::Put {
                    table: "records".into(),
                    row: row("limit", "value")
                };
                1000
            ],
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        get(&mut client, None, "records", "limit").0,
        Some(row("limit", "value"))
    );
}
