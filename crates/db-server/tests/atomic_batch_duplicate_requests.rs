//! Ordinary replay correctness for concurrent clients submitting one logical batch.
//! Thread barriers synchronize submission, not the server's internal snapshots.
mod support;

use db_core::{
    StoragePolicy, Value,
    wire::{Operation, Output},
};
use std::sync::{Arc, Barrier};
use support::{Running, receipt, row, table};

#[test]
fn duplicate_autocommit_insert_batches_return_one_receipt_for_100_request_ids() {
    let running = Running::new();
    let mut observer = running.client("admin");
    receipt(
        observer
            .execute(
                None,
                "duplicate-batch-schema",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let mut first = running.client("admin");
    let mut second = running.client("admin");
    for seed in 1..=100 {
        let request_id = format!("duplicate-batch-{seed}");
        let id = format!("row-{seed}");
        let expected = row(&id, "same payload");
        let operations = vec![Operation::Insert {
            table: "records".into(),
            row: expected.clone(),
        }];
        let barrier = Arc::new(Barrier::new(2));
        let first_barrier = Arc::clone(&barrier);
        let first_id = request_id.clone();
        let first_operations = operations.clone();
        let second_id = request_id.clone();
        let (left, right) = std::thread::scope(|scope| {
            let left = scope.spawn(move || {
                first_barrier.wait();
                let result = first.atomic_batch(first_id, first_operations);
                (first, result)
            });
            let right = scope.spawn(move || {
                barrier.wait();
                let result = second.atomic_batch(second_id, operations);
                (second, result)
            });
            (left.join().unwrap(), right.join().unwrap())
        });
        first = left.0;
        second = right.0;
        let first_receipt = left
            .1
            .unwrap_or_else(|error| panic!("seed{seed}, first client failed replay: {error:?}"))
            .expect("INSERT batch must return a mutation receipt");
        let second_receipt = right
            .1
            .unwrap_or_else(|error| panic!("seed{seed}, second client failed replay: {error:?}"))
            .expect("INSERT batch must return a mutation receipt");
        assert_eq!(
            first_receipt, second_receipt,
            "seed{seed}: duplicate logical request returned different receipts"
        );
        assert_eq!(first_receipt.request_id, request_id);
        assert!(first_receipt.durable);
        match observer
            .execute(
                None,
                format!("duplicate-batch-{seed}-outcome"),
                Operation::Outcome { id: request_id },
            )
            .unwrap()
        {
            Output::Outcome(Some(recorded)) => assert_eq!(recorded, first_receipt),
            output => panic!("seed{seed}: expected persisted outcome, got {output:?}"),
        }
        match observer
            .execute(
                None,
                format!("duplicate-batch-{seed}-read"),
                Operation::Get {
                    table: "records".into(),
                    key: vec![Value::Text(id)],
                },
            )
            .unwrap()
        {
            Output::Record {
                row: Some(actual), ..
            } => assert_eq!(actual, expected),
            output => panic!("seed{seed}: expected one canonical record, got {output:?}"),
        }
    }
    match observer
        .execute(
            None,
            "duplicate-batch-final-scan",
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap()
    {
        Output::Records(rows) => assert_eq!(rows.len(), 100),
        output => panic!("expected canonical rows, got {output:?}"),
    }
    running.handle.database().check_integrity().unwrap();
    eprintln!(
        "100 barrier-synchronized duplicate autocommit request pairs returned identical receipts and100 canonical rows"
    );
}
