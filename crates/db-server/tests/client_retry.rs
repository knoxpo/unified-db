//! Client retry after a lost response. A relay between client and server forwards the request,
//! waits for the server's reply (so the request has already taken effect), discards the reply
//! and drops the connection. The client must settle the outcome without applying a write twice,
//! without leaving its database context, and without guessing when it cannot know.
mod support;

use db_client::{Client, ClientError, request_id};
use db_core::{
    StoragePolicy, Value,
    wire::{Operation, Output},
};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use support::{Running, receipt, row, table};

/// Returns the relay address and the switch that loses the next server reply.
fn relay(server: String) -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let lose = Arc::new(AtomicBool::new(false));
    let flag = lose.clone();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let (Ok(mut client), Ok(mut upstream)) = (client, TcpStream::connect(&server)) else {
                continue;
            };
            let (Ok(mut to_server), Ok(mut to_client)) = (upstream.try_clone(), client.try_clone())
            else {
                continue;
            };
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut client, &mut to_server);
                let _ = to_server.shutdown(Shutdown::Both);
            });
            let lose = flag.clone();
            std::thread::spawn(move || {
                let mut buffer = [0; 16 * 1024];
                while let Ok(read @ 1..) = upstream.read(&mut buffer) {
                    if lose.swap(false, Ordering::SeqCst)
                        || to_client.write_all(&buffer[..read]).is_err()
                    {
                        break;
                    }
                }
                let _ = to_client.shutdown(Shutdown::Both);
                let _ = upstream.shutdown(Shutdown::Both);
            });
        }
    });
    (address, lose)
}

struct Fixture {
    running: Running,
    lose: Arc<AtomicBool>,
    address: String,
}

impl Fixture {
    fn new() -> Self {
        let running = Running::new();
        let (address, lose) = relay(running.address.clone());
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
        Self {
            running,
            lose,
            address,
        }
    }

    /// A client through the relay, past the handshake and the server's session tickets.
    fn client(&self) -> Client {
        let mut config = self.running.config("admin");
        config.address = self.address.clone();
        let mut client = Client::connect(&config).unwrap();
        client
            .execute(None, request_id(), Operation::Capabilities)
            .unwrap();
        client
    }

    fn stored(&self, table: &str, id: &str) -> Option<db_core::Row> {
        match self
            .running
            .client("admin")
            .execute(
                None,
                request_id(),
                Operation::Get {
                    table: table.into(),
                    key: vec![Value::Text(id.into())],
                },
            )
            .unwrap()
        {
            Output::Record { row, .. } => row,
            output => panic!("expected a record, got {output:?}"),
        }
    }

    fn outcome(&self, id: &str) -> Option<db_core::CommitReceipt> {
        match self
            .running
            .client("admin")
            .execute(None, request_id(), Operation::Outcome { id: id.into() })
            .unwrap()
        {
            Output::Outcome(receipt) => receipt,
            output => panic!("expected an outcome, got {output:?}"),
        }
    }
}

fn insert(id: &str) -> Operation {
    Operation::Insert {
        table: "records".into(),
        row: row(id, "written once"),
    }
}

#[test]
fn a_write_whose_reply_is_lost_is_resent_and_applied_once() {
    let fixture = Fixture::new();
    let mut client = fixture.client();
    for seed in 0..10 {
        let id = format!("row-{seed}");
        let request = format!("retry-{seed}");
        fixture.lose.store(true, Ordering::SeqCst);
        // A second application of this insert would fail its primary key, not return a receipt.
        let returned = receipt(client.execute(None, request.clone(), insert(&id)).unwrap());
        assert!(
            !fixture.lose.load(Ordering::SeqCst),
            "the reply was not lost"
        );
        assert_eq!(Some(returned), fixture.outcome(&request));
        assert_eq!(
            fixture.stored("records", &id),
            Some(row(&id, "written once"))
        );
    }
    fixture.running.handle.database().check_integrity().unwrap();
}

#[test]
fn a_commit_whose_reply_is_lost_is_reconciled_by_its_receipt() {
    let fixture = Fixture::new();
    let mut client = fixture.client();
    let transaction = client.begin().unwrap();
    client
        .execute(Some(transaction), request_id(), insert("committed"))
        .unwrap();
    fixture.lose.store(true, Ordering::SeqCst);
    let returned = client.commit(transaction, "lost-commit").unwrap();
    assert!(
        !fixture.lose.load(Ordering::SeqCst),
        "the reply was not lost"
    );
    assert_eq!(Some(returned), fixture.outcome("lost-commit"));
    assert!(fixture.stored("records", "committed").is_some());
    // The client is usable again and holds no stale transaction.
    receipt(
        client
            .execute(None, "after-commit", insert("next"))
            .unwrap(),
    );
}

#[test]
fn a_resent_write_stays_in_the_selected_namespace() {
    let fixture = Fixture::new();
    let mut client = fixture.client();
    for operation in [
        Operation::NamespaceCreate {
            name: "tenant_area".into(),
        },
        Operation::NamespaceSelect {
            name: "tenant_area".into(),
        },
        Operation::CreateTable(table("scoped", StoragePolicy::Durable)),
    ] {
        client.execute(None, request_id(), operation).unwrap();
    }
    let write = Operation::Insert {
        table: "scoped".into(),
        row: row("a", "written once"),
    };
    fixture.lose.store(true, Ordering::SeqCst);
    // The request digest covers the namespace: a resend from the default namespace would be
    // a request mismatch, or a write to the wrong place.
    receipt(client.execute(None, "scoped-write", write).unwrap());
    assert!(
        !fixture.lose.load(Ordering::SeqCst),
        "the reply was not lost"
    );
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
        Output::Records(rows) => assert_eq!(rows, vec![row("a", "written once")]),
        output => panic!("expected rows, got {output:?}"),
    }
}

#[test]
fn nothing_is_resent_while_a_transaction_is_open() {
    let fixture = Fixture::new();
    let mut client = fixture.client();
    let transaction = client.begin().unwrap();
    fixture.lose.store(true, Ordering::SeqCst);
    let error = client
        .execute(None, "unknown-outcome", insert("once"))
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Transport { request_id: Some(id), .. } if id == "unknown-outcome"),
        "{error}"
    );
    // The outcome stays the caller's to reconcile; the open transaction was not silently lost.
    assert!(client.rollback(transaction).is_err());
    assert!(fixture.outcome("unknown-outcome").is_some());
    assert!(fixture.stored("records", "once").is_some());
}

#[test]
fn maintenance_is_never_resent() {
    let fixture = Fixture::new();
    let mut client = fixture.client();
    fixture.lose.store(true, Ordering::SeqCst);
    let error = client
        .execute(None, request_id(), Operation::Checkpoint)
        .unwrap_err();
    assert!(matches!(error, ClientError::Transport { .. }), "{error}");
    assert!(
        !fixture.lose.load(Ordering::SeqCst),
        "the reply was not lost"
    );
}
