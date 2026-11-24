//! Many clients at once through a relay that loses server replies. A lost reply makes the
//! client reconnect and resend under the same request ID, so the server must apply each
//! write at most once: every insert reported done is stored once, none fails as a duplicate
//! of itself, and the final table holds only inserts that were sent.
mod support;

use db_client::{Client, ClientError};
use db_core::{
    StoragePolicy, Value,
    wire::{Operation, Output},
};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use support::{Running, receipt, row, table};

/// A relay that drops the connection instead of forwarding every `every`th server reply,
/// counted across all connections. The reply is read from the server first, so its request
/// has already taken effect. Returns the relay address and the count of lost replies.
fn lossy_relay(server: String, every: usize) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let replies = Arc::new(AtomicUsize::new(0));
    let lost = Arc::new(AtomicUsize::new(0));
    let lost_count = lost.clone();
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
            let (replies, lost) = (replies.clone(), lost.clone());
            std::thread::spawn(move || {
                let mut buffer = [0; 16 * 1024];
                // The first reads of a connection are the TLS handshake and session tickets;
                // losing them would only fail the connect, so counting starts after them.
                let mut seen = 0;
                while let Ok(read @ 1..) = upstream.read(&mut buffer) {
                    seen += 1;
                    if seen > 2 && replies.fetch_add(1, Ordering::SeqCst) % every == every - 1 {
                        lost.fetch_add(1, Ordering::SeqCst);
                        break;
                    }
                    if to_client.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
                let _ = to_client.shutdown(Shutdown::Both);
                let _ = upstream.shutdown(Shutdown::Both);
            });
        }
    });
    (address, lost_count)
}

fn stored_ids(running: &Running) -> Vec<String> {
    match running
        .client("admin")
        .execute(
            None,
            db_client::request_id(),
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap()
    {
        Output::Records(rows) => rows
            .into_iter()
            .map(|row| match &row["id"] {
                Value::Text(id) => id.clone(),
                other => panic!("unexpected {other:?}"),
            })
            .collect(),
        output => panic!("expected rows, got {output:?}"),
    }
}

#[test]
fn concurrent_clients_losing_replies_apply_every_write_at_most_once() {
    let running = Running::new();
    receipt(
        running
            .client("admin")
            .execute(
                None,
                db_client::request_id(),
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let (relay, lost) = lossy_relay(running.address.clone(), 7);
    let threads = 8;
    let per_thread = 40;
    let workers: Vec<_> = (0..threads)
        .map(|t| {
            let mut config = running.config("admin");
            config.address = relay.clone();
            std::thread::spawn(move || {
                let mut client: Option<Client> = None;
                let mut done = Vec::new();
                let mut unsettled = Vec::new();
                for i in 0..per_thread {
                    let id = format!("t{t}-{i:03}");
                    let connected = match client.as_mut() {
                        Some(connected) => connected,
                        None => match Client::connect(&config) {
                            Ok(connected) => client.insert(connected),
                            Err(_) => {
                                unsettled.push(id);
                                continue;
                            }
                        },
                    };
                    let insert = Operation::Insert {
                        table: "records".into(),
                        row: row(&id, "once"),
                    };
                    match connected.execute(None, db_client::request_id(), insert) {
                        Ok(output) => {
                            receipt(output);
                            done.push(id);
                        }
                        // A refusal here, such as a duplicate key, would mean the retried
                        // write was applied twice.
                        Err(ClientError::Database(error)) => {
                            panic!("{id}: the server refused a retried write: {error:?}")
                        }
                        // Lost beyond what the client may settle: outcome unknown.
                        Err(_) => {
                            unsettled.push(id);
                            client = None;
                        }
                    }
                }
                (done, unsettled)
            })
        })
        .collect();
    let mut done = BTreeSet::new();
    let mut unsettled = BTreeSet::new();
    for worker in workers {
        let (d, u) = worker.join().unwrap();
        done.extend(d);
        unsettled.extend(u);
    }
    let lost = lost.load(Ordering::SeqCst);
    assert!(lost >= 10, "the relay lost only {lost} replies");
    assert!(
        done.len() * 2 > threads * per_thread,
        "too few writes settled: {} of {}",
        done.len(),
        threads * per_thread
    );
    let stored = stored_ids(&running);
    let stored_set: BTreeSet<_> = stored.iter().cloned().collect();
    assert_eq!(stored.len(), stored_set.len(), "a row stored twice");
    for id in &done {
        assert!(stored_set.contains(id), "{id} reported done but not stored");
    }
    for id in &stored_set {
        assert!(
            done.contains(id) || unsettled.contains(id),
            "{id} stored but never sent"
        );
    }
}
