//! Ordinary batch/ingestion behavior through the existing client transport.
mod support;

use db_client::{Client, ClientError, request_id};
use db_core::{
    Error, Row, StoragePolicy, Value,
    wire::{Operation, Output},
};
use support::{Running, receipt, row, table};

fn create(client: &mut Client, name: &str) {
    receipt(
        client
            .execute(
                None,
                request_id(),
                Operation::CreateTable(table(name, StoragePolicy::Durable)),
            )
            .unwrap(),
    );
}

fn ids(client: &mut Client, name: &str) -> Vec<String> {
    query_rows(client, &format!("SELECT id FROM {name} ORDER BY id"))
        .into_iter()
        .map(|row| match row.into_iter().next().unwrap() {
            Value::Text(id) => id,
            other => panic!("expected text id, got {other:?}"),
        })
        .collect()
}

fn query_rows(client: &mut Client, sql: &str) -> Vec<Vec<Value>> {
    match client.sql(None, sql, vec![]).unwrap() {
        Output::Rows { rows, .. } => rows,
        output => panic!("expected SQL rows, got {output:?}"),
    }
}

fn outcome(client: &mut Client, id: &str) -> Option<db_core::CommitReceipt> {
    match client
        .execute(None, request_id(), Operation::Outcome { id: id.into() })
        .unwrap()
    {
        Output::Outcome(receipt) => receipt,
        output => panic!("expected outcome, got {output:?}"),
    }
}

#[test]
fn failed_ingestion_chunk_preserves_progress_and_reconnect_can_replay_then_resume() {
    let running = Running::new();
    let mut client = running.client("admin");
    create(&mut client, "records");
    let rows = vec![
        row("a", "one"),
        row("b", "two"),
        row("c", "three"),
        row("a", "duplicate"),
    ];
    let first;
    {
        let mut ingest = client
            .ingest_chunks("records", rows, "partial", 0, 2)
            .unwrap();
        first = ingest.next().unwrap().unwrap();
        assert_eq!(
            (first.start_offset, first.rows, ingest.next_offset()),
            (0, 2, 2)
        );
        assert!(matches!(
            ingest.next().unwrap(),
            Err(ClientError::Database(Error::Constraint))
        ));
        assert_eq!(ingest.next_offset(), 2);
        assert!(ingest.next().is_none());
    }
    assert_eq!(ids(&mut client, "records"), ["a", "b"]);
    assert_eq!(
        outcome(&mut client, "partial:0"),
        Some(first.receipt.clone())
    );
    assert!(outcome(&mut client, "partial:2").is_none());
    drop(client);

    let mut reconnected = running.client("admin");
    let corrected = vec![
        row("a", "one"),
        row("b", "two"),
        row("c", "three"),
        row("d", "four"),
    ];
    let chunks = reconnected
        .ingest_chunks("records", corrected, "partial", 0, 2)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].receipt, first.receipt);
    assert_eq!((chunks[1].start_offset, chunks[1].rows), (2, 2));
    assert_eq!(ids(&mut reconnected, "records"), ["a", "b", "c", "d"]);
}

#[test]
fn ingestion_cancel_and_offset_overflow_never_submit_uncommitted_rows() {
    let running = Running::new();
    let mut client = running.client("admin");
    create(&mut client, "records");
    {
        let mut ingest = client
            .ingest_chunks(
                "records",
                [row("a", "one"), row("b", "two")],
                "cancel",
                0,
                1,
            )
            .unwrap();
        assert_eq!(ingest.next().unwrap().unwrap().rows, 1);
        ingest.cancel();
        assert!(ingest.next().is_none());
        assert_eq!(ingest.next_offset(), 1);
    }
    assert_eq!(ids(&mut client, "records"), ["a"]);
    assert!(outcome(&mut client, "cancel:1").is_none());
    {
        let mut ingest = client
            .ingest_chunks("records", [row("b", "two")], "overflow", usize::MAX, 1)
            .unwrap();
        assert!(matches!(
            ingest.next().unwrap(),
            Err(ClientError::Configuration("ingest offset overflow"))
        ));
        assert_eq!(ingest.next_offset(), usize::MAX);
        assert!(ingest.next().is_none());
    }
    assert_eq!(ids(&mut client, "records"), ["a"]);
    assert!(outcome(&mut client, &format!("overflow:{}", usize::MAX)).is_none());
    let resumed = client
        .ingest_chunks("records", [row("b", "two")], "cancel", 1, 1)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(resumed.start_offset, 1);
    assert_eq!(ids(&mut client, "records"), ["a", "b"]);
}

fn serialized_row_at_bytes(id: &str, bytes: usize) -> Row {
    let overhead = serde_json::to_vec(&row(id, "")).unwrap().len();
    let row = row(id, &"x".repeat(bytes - overhead));
    assert_eq!(serde_json::to_vec(&row).unwrap().len(), bytes);
    row
}

#[test]
fn ingestion_honors_exact_row_budget_and_splits_before_combined_buffer_overflow() {
    const LIMIT: usize = 8 * 1024 * 1024;
    let running = Running::new();
    let mut client = running.client("admin");
    create(&mut client, "records");
    let exact = serialized_row_at_bytes("a", LIMIT);
    let exact_chunk = client
        .ingest_chunks("records", [exact], "exact", 0, 1)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(exact_chunk.rows, 1);
    {
        let oversized = serialized_row_at_bytes("b", LIMIT + 1);
        let mut ingest = client
            .ingest_chunks("records", [oversized], "oversized", 0, 1)
            .unwrap();
        assert!(matches!(
            ingest.next().unwrap(),
            Err(ClientError::Configuration(
                "ingest row exceeds the 8 MiB buffer limit"
            ))
        ));
        assert_eq!(ingest.next_offset(), 0);
        assert!(ingest.next().is_none());
    }
    let halves = [
        serialized_row_at_bytes("c", LIMIT / 2 + 1),
        serialized_row_at_bytes("d", LIMIT / 2 + 1),
    ];
    let chunks = client
        .ingest_chunks("records", halves, "split", 0, 2)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        chunks
            .iter()
            .map(|chunk| (chunk.start_offset, chunk.rows))
            .collect::<Vec<_>>(),
        [(0, 1), (1, 1)]
    );
    assert_eq!(ids(&mut client, "records"), ["a", "c", "d"]);
    assert!(outcome(&mut client, "oversized:0").is_none());
}

#[test]
fn sdk_batch_mutation_and_sql_return_one_receipt_and_discard_intermediate_rows() {
    let running = Running::new();
    let mut client = running.client("admin");
    create(&mut client, "records");
    let operations = vec![
        Operation::Insert {
            table: "records".into(),
            row: row("a", "first"),
        },
        Operation::Sql {
            query: "UPDATE records SET secret = $1 WHERE id = $2".into(),
            params: vec![Value::Text("updated".into()), Value::Text("a".into())],
        },
        Operation::Sql {
            query: "SELECT secret FROM records WHERE id = 'a'".into(),
            params: vec![],
        },
    ];
    let batch_receipt = client
        .atomic_batch("mixed-sdk", operations.clone())
        .unwrap()
        .expect("mutating batch receipt");
    assert!(batch_receipt.durable);
    assert_eq!(batch_receipt.request_id, "mixed-sdk");
    assert_eq!(
        query_rows(&mut client, "SELECT secret FROM records WHERE id = 'a'"),
        vec![vec![Value::Text("updated".into())]]
    );
    assert_eq!(
        client.atomic_batch("mixed-sdk", operations).unwrap(),
        Some(batch_receipt.clone())
    );
    assert_eq!(outcome(&mut client, "mixed-sdk"), Some(batch_receipt));
}

#[test]
fn successful_read_only_delete_missing_and_false_cas_batches_return_no_receipt() {
    let running = Running::new();
    let mut client = running.client("admin");
    create(&mut client, "records");
    assert_eq!(
        client
            .atomic_batch(
                "read-only",
                vec![Operation::Sql {
                    query: "SELECT 1".into(),
                    params: vec![]
                }]
            )
            .unwrap(),
        None
    );
    assert_eq!(
        client
            .atomic_batch(
                "delete-missing",
                vec![Operation::Delete {
                    table: "records".into(),
                    key: vec![Value::Text("missing".into())]
                }]
            )
            .unwrap(),
        None
    );
    client
        .atomic_batch(
            "insert-a",
            vec![Operation::Insert {
                table: "records".into(),
                row: row("a", "original"),
            }],
        )
        .unwrap()
        .expect("insert receipt");
    let conditional = Operation::Cas {
        table: "records".into(),
        key: vec![Value::Text("a".into())],
        expected: None,
        row: row("a", "not-applied"),
    };
    assert_eq!(
        client
            .atomic_batch("false-cas", vec![conditional.clone()])
            .unwrap(),
        None
    );
    for id in ["read-only", "delete-missing", "false-cas"] {
        assert!(outcome(&mut client, id).is_none());
    }
    let raw = client
        .execute(
            None,
            "raw-noop",
            Operation::AtomicBatch {
                operations: vec![Operation::Sql {
                    query: "SELECT 1".into(),
                    params: vec![],
                }],
            },
        )
        .unwrap();
    assert!(matches!(raw, Output::Ok));
    let receipt = client
        .atomic_batch(
            "false-cas-and-insert",
            vec![
                conditional,
                Operation::Insert {
                    table: "records".into(),
                    row: row("b", "committed"),
                },
            ],
        )
        .unwrap()
        .expect("remaining mutation committed");
    assert!(receipt.durable);
    assert_eq!(
        query_rows(&mut client, "SELECT id, secret FROM records ORDER BY id"),
        vec![
            vec![Value::Text("a".into()), Value::Text("original".into())],
            vec![Value::Text("b".into()), Value::Text("committed".into())]
        ]
    );
}
