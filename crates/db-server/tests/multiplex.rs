//! Several requests in flight on one connection: replies are matched by request ID, a slow
//! request does not hold up a fast one, and the orders a client may rely on still hold.
mod support;

use db_client::request_id;
use db_core::{
    Error, StoragePolicy, Value,
    wire::{self, Operation, Output, Request, Response},
};
use support::{Running, raw_stream, receipt, row, table};

fn request(transaction: Option<u64>, operation: Operation) -> Request {
    Request {
        version: wire::VERSION,
        request_id: request_id(),
        transaction,
        deadline_ms: None,
        operation,
    }
}

fn put(transaction: Option<u64>, id: &str, secret: &str) -> Request {
    request(
        transaction,
        Operation::Put {
            table: "records".into(),
            row: row(id, secret),
        },
    )
}

fn get(id: &str) -> Operation {
    Operation::Get {
        table: "records".into(),
        key: vec![Value::Text(id.into())],
    }
}

fn started() -> Running {
    let running = Running::new();
    receipt(
        running
            .client("admin")
            .execute(
                None,
                request_id(),
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    running
}

#[test]
fn a_slow_request_does_not_hold_up_a_fast_one_on_the_same_connection() {
    let running = started();
    let mut client = running.client("admin");
    // Enough rows that scanning and encoding them takes far longer than one lookup.
    let filler = "x".repeat(2_000);
    for batch in 0..3 {
        let operations = (0..1_000)
            .map(|n| Operation::Insert {
                table: "records".into(),
                row: row(&format!("row-{batch}-{n}"), &filler),
            })
            .collect();
        client.atomic_batch(request_id(), operations).unwrap();
    }
    let mut stream = raw_stream(&running.config("admin"));
    let slow = request(
        None,
        Operation::Scan {
            table: "records".into(),
        },
    );
    let fast = request(None, get("row-0-0"));
    wire::write_frame(&mut stream, &slow).unwrap();
    wire::write_frame(&mut stream, &fast).unwrap();
    let first: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(first.request_id, fast.request_id, "the lookup waited");
    assert!(matches!(
        first.result,
        Ok(Output::Record { row: Some(_), .. })
    ));
    let waited = std::time::Instant::now();
    let second: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(second.request_id, slow.request_id);
    // The slow request really ran, and was still running when the lookup was answered.
    assert!(second.result.is_ok(), "{:?}", second.result);
    assert!(waited.elapsed() > std::time::Duration::from_millis(20));
}

/// A connection whose requests have been quick runs a lone request without handing it to a
/// worker. That shortcut must not be taken for a request that has another right behind it.
#[test]
fn a_connection_that_has_been_quick_still_answers_a_lookup_ahead_of_a_scan_sent_with_it() {
    use std::io::Write;
    let running = started();
    let mut client = running.client("admin");
    let filler = "x".repeat(2_000);
    for batch in 0..3 {
        let operations = (0..1_000)
            .map(|n| Operation::Insert {
                table: "records".into(),
                row: row(&format!("row-{batch}-{n}"), &filler),
            })
            .collect();
        client.atomic_batch(request_id(), operations).unwrap();
    }
    let mut stream = raw_stream(&running.config("admin"));
    // Lone quick requests, one at a time: each is answered before the next is sent.
    for _ in 0..8 {
        let lookup = request(None, get("row-0-0"));
        wire::write_frame(&mut stream, &lookup).unwrap();
        let reply: Response = wire::read_frame(&mut stream).unwrap();
        assert_eq!(reply.request_id, lookup.request_id);
        assert!(matches!(
            reply.result,
            Ok(Output::Record { row: Some(_), .. })
        ));
    }
    let slow = request(
        None,
        Operation::Scan {
            table: "records".into(),
        },
    );
    let fast = request(None, get("row-1-1"));
    // One write, so the lookup has arrived by the time the scan is looked at.
    let mut both = Vec::new();
    wire::write_frame(&mut both, &slow).unwrap();
    wire::write_frame(&mut both, &fast).unwrap();
    stream.write_all(&both).unwrap();
    stream.flush().unwrap();
    let first: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(first.request_id, fast.request_id, "the lookup waited");
    let second: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(second.request_id, slow.request_id);
    assert!(second.result.is_ok(), "{:?}", second.result);
    // The scan was slow, so the connection is no longer taken to be quick: a scan sent on
    // its own is followed by a lookup that overtakes it, as on a fresh connection.
    let slow = request(
        None,
        Operation::Scan {
            table: "records".into(),
        },
    );
    let fast = request(None, get("row-2-2"));
    wire::write_frame(&mut stream, &slow).unwrap();
    wire::write_frame(&mut stream, &fast).unwrap();
    let first: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(first.request_id, fast.request_id, "the lookup waited");
    let second: Response = wire::read_frame(&mut stream).unwrap();
    assert_eq!(second.request_id, slow.request_id);
}

#[test]
fn requests_in_one_transaction_run_in_the_order_sent() {
    let running = started();
    let mut client = running.client("admin");
    let transaction = client.begin().unwrap();
    // Sent without waiting for any reply. The last write must win, and the commit must come
    // after all of them.
    let mut requests: Vec<Request> = (0..30)
        .map(|n| put(Some(transaction), "ordered", &n.to_string()))
        .collect();
    requests.push(request(Some(transaction), Operation::Commit));
    for result in client.pipeline(requests).unwrap() {
        result.unwrap();
    }
    match client.execute(None, request_id(), get("ordered")).unwrap() {
        Output::Record { row: stored, .. } => assert_eq!(stored, Some(row("ordered", "29"))),
        output => panic!("expected a record, got {output:?}"),
    }
}

#[test]
fn a_request_sent_after_a_namespace_selection_runs_in_that_namespace() {
    let running = started();
    let mut client = running.client("admin");
    client
        .execute(
            None,
            request_id(),
            Operation::NamespaceCreate {
                name: "area".into(),
            },
        )
        .unwrap();
    let mut other = running.client("admin");
    for operation in [
        Operation::NamespaceSelect {
            name: "area".into(),
        },
        Operation::CreateTable(table("scoped", StoragePolicy::Durable)),
    ] {
        other.execute(None, request_id(), operation).unwrap();
    }
    // The table exists only in the new namespace, so a write that ran ahead of the selection
    // would not find it. (Two independent requests have no such order: creating the table in
    // the same pipeline as the write would be a race.)
    let results = client
        .pipeline(vec![
            request(
                None,
                Operation::NamespaceSelect {
                    name: "area".into(),
                },
            ),
            request(
                None,
                Operation::Insert {
                    table: "scoped".into(),
                    row: row("a", "in area"),
                },
            ),
        ])
        .unwrap();
    for result in results {
        result.unwrap();
    }
    match client
        .execute(
            None,
            request_id(),
            Operation::Scan {
                table: "scoped".into(),
            },
        )
        .unwrap()
    {
        Output::Records(rows) => assert_eq!(rows, vec![row("a", "in area")]),
        output => panic!("expected rows, got {output:?}"),
    }
}

#[test]
fn concurrent_writes_on_one_connection_each_apply_once() {
    let running = started();
    let mut client = running.client("admin");
    for round in 0..5 {
        // Every write is distinct except one pair that inserts the same key under two IDs.
        let mut requests: Vec<Request> = (0..wire::MAX_IN_FLIGHT - 2)
            .map(|n| {
                request(
                    None,
                    Operation::Insert {
                        table: "records".into(),
                        row: row(&format!("r{round}-{n}"), "once"),
                    },
                )
            })
            .collect();
        for _ in 0..2 {
            requests.push(request(
                None,
                Operation::Insert {
                    table: "records".into(),
                    row: row(&format!("r{round}-same"), "once"),
                },
            ));
        }
        let mut results = client.pipeline(requests).unwrap();
        let pair = results.split_off(wire::MAX_IN_FLIGHT - 2);
        for result in results {
            receipt(result.unwrap());
        }
        let refused: Vec<_> = pair.iter().filter_map(|r| r.as_ref().err()).collect();
        assert_eq!(refused.len(), 1, "{pair:?}");
        assert!(
            matches!(refused[0], Error::Constraint | Error::Conflict),
            "{pair:?}"
        );
    }
    match client
        .execute(
            None,
            request_id(),
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap()
    {
        Output::Records(rows) => assert_eq!(rows.len(), 5 * (wire::MAX_IN_FLIGHT - 1)),
        output => panic!("expected rows, got {output:?}"),
    }
    running.handle.database().check_integrity().unwrap();
}

#[test]
fn a_pipeline_refuses_more_than_the_connection_carries_or_a_repeated_id() {
    let running = started();
    let mut client = running.client("admin");
    let too_many = (0..=wire::MAX_IN_FLIGHT)
        .map(|_| request(None, Operation::Capabilities))
        .collect();
    assert!(client.pipeline(too_many).is_err());
    let repeated = request(None, Operation::Capabilities);
    assert!(client.pipeline(vec![repeated.clone(), repeated]).is_err());
    // Neither was sent, so the connection is still good.
    client
        .execute(None, request_id(), Operation::Capabilities)
        .unwrap();
}
