//! A full server says so. Work it cannot take is answered `Busy` before any of it runs, a
//! request past its deadline is refused whole, and requests that finish work already begun
//! keep a reserve.
mod support;

use db_client::{Client, ClientError, request_id};
use db_core::{
    Error, StoragePolicy, Value,
    wire::{self, Operation, Output, Request, Response},
};
use std::time::{Duration, Instant};
use support::{Running, raw_stream, receipt, row, table};

fn request(deadline_ms: Option<u64>, operation: Operation) -> Request {
    Request {
        version: wire::VERSION,
        request_id: request_id(),
        transaction: None,
        deadline_ms,
        operation,
    }
}

fn with_table(running: &Running) {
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
}

fn busy<T: std::fmt::Debug>(result: Result<T, ClientError>) {
    assert!(
        matches!(result, Err(ClientError::Database(Error::Busy { .. }))),
        "{result:?}"
    );
}

#[test]
fn a_connection_over_the_limit_is_told_busy_and_nothing_hangs() {
    let running = Running::new();
    let mut held: Vec<Client> = (0..16).map(|_| running.client("admin")).collect();
    for client in &mut held {
        client
            .execute(None, request_id(), Operation::Capabilities)
            .unwrap();
    }
    let started = Instant::now();
    let mut extra = Client::connect(&running.config("admin")).unwrap();
    // The client waits and tries again by itself, and in the end reports what the server said.
    busy(extra.execute(None, request_id(), Operation::Capabilities));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(running.handle.metrics()["rejected_connections"] >= 1);
    // Room again once a connection leaves.
    held.pop();
    let admitted = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        Client::connect(&running.config("admin")).is_ok_and(|mut client| {
            client
                .execute(None, request_id(), Operation::Capabilities)
                .is_ok()
        })
    });
    assert!(admitted);
}

#[test]
fn a_request_past_its_deadline_is_refused_and_none_of_it_runs() {
    let running = Running::new();
    with_table(&running);
    let mut stream = raw_stream(&running.config("admin"));
    let mut exchange = |request: &Request| -> Response {
        wire::write_frame(&mut stream, request).unwrap();
        wire::read_frame(&mut stream).unwrap()
    };
    let put = |id: &str| Operation::Put {
        table: "records".into(),
        row: row(id, "written"),
    };
    // No time at all: the deadline has passed by the time a worker looks at it.
    let late = request(Some(0), put("late"));
    let reply = exchange(&late);
    assert!(
        matches!(reply.result, Err(Error::Busy { .. })),
        "{:?}",
        reply.result
    );
    let outcome = exchange(&request(
        None,
        Operation::Outcome {
            id: late.request_id.clone(),
        },
    ));
    assert!(
        matches!(outcome.result, Ok(Output::Outcome(None))),
        "{:?}",
        outcome.result
    );
    let stored = exchange(&request(
        None,
        Operation::Get {
            table: "records".into(),
            key: vec![Value::Text("late".into())],
        },
    ));
    assert!(
        matches!(stored.result, Ok(Output::Record { row: None, .. })),
        "{:?}",
        stored.result
    );
    // With time to spare it runs as usual.
    let reply = exchange(&request(Some(60_000), put("in time")));
    assert!(
        matches!(reply.result, Ok(Output::Receipt(_))),
        "{:?}",
        reply.result
    );
}

#[test]
fn work_over_capacity_is_refused_while_begun_work_keeps_a_reserve() {
    let running = Running::with_request_capacity(2);
    with_table(&running);
    let mut client = running.client("admin");
    // Enough rows that one scan takes far longer than reading the next request.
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
    let scans: Vec<Request> = (0..6)
        .map(|_| {
            request(
                None,
                Operation::Scan {
                    table: "records".into(),
                },
            )
        })
        .collect();
    let begin = request(None, Operation::Begin);
    for request in scans.iter().chain([&begin]) {
        wire::write_frame(&mut stream, request).unwrap();
    }
    let (mut scanned, mut refused, mut began) = (0, 0, false);
    // Every request is answered: none is dropped and none waits behind the full server.
    for _ in 0..7 {
        let reply: Response = wire::read_frame(&mut stream).unwrap();
        match reply.result {
            Ok(Output::Transaction(_)) if reply.request_id == begin.request_id => began = true,
            Ok(Output::Records(_)) => scanned += 1,
            Err(Error::Busy { retry_after_ms }) => {
                assert!((10..=5000).contains(&retry_after_ms));
                refused += 1;
            }
            other => panic!("unexpected reply {other:?}"),
        }
    }
    assert!(scanned >= 2, "{scanned} scans ran");
    assert!(refused >= 1, "nothing was refused");
    assert_eq!(scanned + refused, 6);
    // Opening a transaction is not ordinary new work: it was admitted from the reserve.
    assert!(began);
    assert_eq!(running.handle.metrics()["shed_requests"], refused);
    // The same connection is fine once the load has passed.
    let reply: Response = {
        wire::write_frame(&mut stream, &scans[0]).unwrap();
        wire::read_frame(&mut stream).unwrap()
    };
    assert!(reply.result.is_ok());
}
