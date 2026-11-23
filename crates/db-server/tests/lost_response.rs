//! Lost-response injection: the request reaches the server and commits, but the
//! client never reads the reply. The request receipt must reconcile the outcome
//! and a replay under the same request ID must not apply the write twice.
mod support;

use db_client::ClientConfig;
use db_core::{
    StoragePolicy, Value,
    wire::{self, Operation, Output, Request},
};
use rustls::{
    ClientConnection, RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use std::{io::Write, net::TcpStream, sync::Arc, time::Duration};
use support::{Running, receipt, row, table};

/// Sends one request and returns the open connection without reading the reply.
fn send_without_reading(config: &ClientConfig, request: &Request) -> (ClientConnection, TcpStream) {
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(&config.ca_cert).unwrap() {
        roots.add(certificate.unwrap()).unwrap();
    }
    let chain = CertificateDer::pem_file_iter(&config.client_cert)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let key = PrivateKeyDer::from_pem_file(&config.client_key).unwrap();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots)
    .with_client_auth_cert(chain, key)
    .unwrap();
    let mut socket = TcpStream::connect(&config.address).unwrap();
    let name = ServerName::try_from(config.server_name.clone()).unwrap();
    let mut connection = ClientConnection::new(Arc::new(tls), name).unwrap();
    let mut stream = rustls::Stream::new(&mut connection, &mut socket);
    wire::write_frame(&mut stream, request).unwrap();
    stream.flush().unwrap();
    (connection, socket)
}

fn outcome(client: &mut db_client::Client, id: &str) -> Option<db_core::CommitReceipt> {
    match client
        .execute(
            None,
            db_client::request_id(),
            Operation::Outcome { id: id.into() },
        )
        .unwrap()
    {
        Output::Outcome(value) => value,
        output => panic!("expected outcome, got {output:?}"),
    }
}

#[test]
fn lost_responses_reconcile_through_receipts_and_replay_applies_once() {
    let mut running = Running::new();
    let mut observer = running.client("admin");
    receipt(
        observer
            .execute(
                None,
                "lost-response-schema",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let mut receipts = Vec::new();
    for seed in 1..=25 {
        let request_id = format!("lost-response-{seed}");
        let id = format!("row-{seed}");
        let operations = vec![Operation::Insert {
            table: "records".into(),
            row: row(&id, "written once"),
        }];
        let abandoned = send_without_reading(
            &running.config("admin"),
            &Request {
                version: wire::VERSION,
                request_id: request_id.clone(),
                transaction: None,
                deadline_ms: None,
                operation: Operation::AtomicBatch {
                    operations: operations.clone(),
                },
            },
        );
        // The caller has no reply; only the receipt can say what happened.
        let mut recorded = None;
        for _ in 0..300 {
            recorded = outcome(&mut observer, &request_id);
            if recorded.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(abandoned);
        let recorded = recorded.unwrap_or_else(|| panic!("seed{seed}: no outcome recorded"));
        assert!(recorded.durable);
        assert_eq!(recorded.request_id, request_id);
        let replayed = running
            .client("admin")
            .atomic_batch(request_id.clone(), operations)
            .unwrap();
        assert_eq!(
            replayed,
            Some(recorded.clone()),
            "seed{seed}: replay diverged"
        );
        match observer
            .execute(
                None,
                db_client::request_id(),
                Operation::Get {
                    table: "records".into(),
                    key: vec![Value::Text(id.clone())],
                },
            )
            .unwrap()
        {
            Output::Record {
                row: Some(actual), ..
            } => assert_eq!(actual, row(&id, "written once")),
            output => panic!("seed{seed}: expected one canonical record, got {output:?}"),
        }
        receipts.push(recorded);
    }
    drop(observer);
    running = running.restart();
    let mut observer = running.client("admin");
    for recorded in &receipts {
        assert_eq!(
            outcome(&mut observer, &recorded.request_id).as_ref(),
            Some(recorded),
            "receipt lost across restart"
        );
    }
    match observer
        .execute(
            None,
            "lost-response-final-scan",
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap()
    {
        Output::Records(rows) => assert_eq!(rows.len(), 25),
        output => panic!("expected canonical rows, got {output:?}"),
    }
    running.handle.database().check_integrity().unwrap();
}
