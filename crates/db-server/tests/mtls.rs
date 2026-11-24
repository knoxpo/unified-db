mod support;
use db_client::{Client, ClientError};
use db_core::{
    AccessPolicy, Column, DataType, Error, StoragePolicy, Table, Value,
    wire::{Operation, Output},
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use support::*;

#[test]
fn native_tls_startup_does_not_depend_on_crypto_provider_feature_unification() {
    // The S3 transport enables another provider alongside native TLS's Ring.
    let running = Running::new();
    let mut admin = running.client("admin");
    assert!(matches!(
        admin.execute(None, "provider-regression", Operation::Status),
        Ok(Output::Status(_))
    ));
}

#[test]
fn transactions_are_connection_owned_and_cancellable_by_authenticated_owner() {
    let running = Running::new();
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "create",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let tx = admin.begin().unwrap();
    admin
        .execute(
            Some(tx),
            "insert",
            Operation::Insert {
                table: "records".into(),
                row: row("one", "private"),
            },
        )
        .unwrap();
    let mut stranger = running.client("admin");
    assert!(matches!(
        stranger.execute(
            Some(tx),
            "stolen-handle",
            Operation::Scan {
                table: "records".into()
            }
        ),
        Err(ClientError::Database(Error::NotFound))
    ));
    if let Output::Record {
        row: Some(found), ..
    } = admin
        .execute(
            Some(tx),
            "own-read",
            Operation::Get {
                table: "records".into(),
                key: vec![Value::Text("one".into())],
            },
        )
        .unwrap()
    {
        assert_eq!(found["secret"], Value::Text("private".into()));
    } else {
        panic!("read-your-writes failed");
    }
    let point = match admin
        .execute(Some(tx), "save", Operation::Savepoint)
        .unwrap()
    {
        Output::Savepoint(point) => point,
        _ => panic!(),
    };
    admin
        .execute(
            Some(tx),
            "temporary",
            Operation::Insert {
                table: "records".into(),
                row: row("two", "temporary"),
            },
        )
        .unwrap();
    admin
        .execute(
            Some(tx),
            "restore",
            Operation::RollbackTo { savepoint: point },
        )
        .unwrap();
    admin.commit(tx, "publish").unwrap();
    let output = stranger
        .execute(
            None,
            "published",
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap();
    assert!(matches!(output, Output::Records(rows) if rows.len() == 1));
    let tx = admin.begin().unwrap();
    let mut other = running.client("tenant-b");
    assert!(matches!(
        other.cancel(tx),
        Err(ClientError::Database(Error::NotFound))
    ));
    stranger.cancel(tx).unwrap();
    assert!(matches!(
        admin.execute(
            Some(tx),
            "cancelled",
            Operation::Scan {
                table: "records".into()
            }
        ),
        Err(ClientError::Database(Error::Cancelled))
    ));
    admin.rollback(tx).unwrap();
}

#[test]
fn tenants_field_denial_revocation_and_replay_share_core_contracts() {
    let running = Running::new();
    let mut admin = running.client("admin");
    let mut reader = running.client("reader");
    let mut other = running.client("tenant-b");
    receipt(
        admin
            .execute(
                None,
                "create",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let mutation = Operation::Insert {
        table: "records".into(),
        row: row("same-key", "tenant-a-secret"),
    };
    let first = receipt(
        admin
            .execute(None, "insert-stable", mutation.clone())
            .unwrap(),
    );
    let second = receipt(admin.execute(None, "insert-stable", mutation).unwrap());
    assert_eq!(first, second);
    assert!(matches!(
        admin.execute(
            None,
            "insert-stable",
            Operation::Insert {
                table: "records".into(),
                row: row("other-key", "changed")
            }
        ),
        Err(ClientError::Database(Error::RequestMismatch))
    ));
    receipt(
        other
            .execute(
                None,
                "other-insert",
                Operation::Insert {
                    table: "records".into(),
                    row: row("same-key", "tenant-b-secret"),
                },
            )
            .unwrap(),
    );
    assert!(matches!(
        reader.execute(
            None,
            "default-deny",
            Operation::Scan {
                table: "records".into()
            }
        ),
        Err(ClientError::Database(Error::Denied))
    ));
    receipt(
        admin
            .execute(
                None,
                "grant",
                Operation::Grant {
                    principal: "reader".into(),
                    tenant: "tenant-a".into(),
                    table: "records".into(),
                    policy: AccessPolicy {
                        read: true,
                        denied_fields: BTreeSet::from(["secret".into()]),
                        ..AccessPolicy::default()
                    },
                },
            )
            .unwrap(),
    );
    let output = reader
        .execute(
            None,
            "projected",
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap();
    assert!(
        matches!(output, Output::Records(rows) if rows.len() == 1 && !rows[0].contains_key("secret"))
    );
    assert!(matches!(
        reader.sql(None, "SELECT secret FROM records", vec![]),
        Err(ClientError::Database(Error::Denied))
    ));
    let output = other
        .execute(
            None,
            "other-read",
            Operation::Get {
                table: "records".into(),
                key: vec![Value::Text("same-key".into())],
            },
        )
        .unwrap();
    assert!(
        matches!(output, Output::Record { row: Some(row), .. } if row["secret"] == Value::Text("tenant-b-secret".into()))
    );
    receipt(
        admin
            .execute(
                None,
                "revoke",
                Operation::Grant {
                    principal: "reader".into(),
                    tenant: "tenant-a".into(),
                    table: "records".into(),
                    policy: AccessPolicy::default(),
                },
            )
            .unwrap(),
    );
    assert!(matches!(
        reader.execute(
            None,
            "revoked",
            Operation::Scan {
                table: "records".into()
            }
        ),
        Err(ClientError::Database(Error::Denied))
    ));
    let mut identities = mappings();
    identities.remove(&cert_fingerprint("reader"));
    running.handle.replace_identities(identities).unwrap();
    assert!(matches!(
        reader.execute(None, "certificate-revoked", Operation::Status),
        Err(ClientError::Database(Error::Denied))
    ));
}

#[test]
fn plaintext_missing_certificates_and_unmapped_certificates_are_rejected() {
    use rustls::{
        ClientConfig as TlsConfig, ClientConnection, RootCertStore, StreamOwned,
        pki_types::ServerName,
    };
    let mut running = Running::new();
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(certificate("ca")).unwrap() {
        roots.add(cert.unwrap()).unwrap();
    }
    let config =
        TlsConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let socket = std::net::TcpStream::connect(&running.address).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    socket
        .set_write_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let connection =
        ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").unwrap())
            .unwrap();
    let mut stream = StreamOwned::new(connection, socket);
    let request = db_core::wire::Request {
        version: db_core::wire::VERSION,
        request_id: "no-client-cert".into(),
        transaction: None,
        deadline_ms: None,
        operation: Operation::Status,
    };
    let no_certificate = db_core::wire::write_frame(&mut stream, &request)
        .and_then(|()| db_core::wire::read_frame::<db_core::wire::Response>(&mut stream));
    assert!(no_certificate.is_err());
    match Client::connect(&running.config("unmapped")) {
        Err(_) => {}
        Ok(mut client) => assert!(client.execute(None, "unmapped", Operation::Status).is_err()),
    }
    let mut plaintext = std::net::TcpStream::connect(&running.address).unwrap();
    use std::io::{Read, Write};
    plaintext
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    plaintext.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
    let mut bytes = [0; 256];
    if let Ok(count) = plaintext.read(&mut bytes) {
        assert!(!bytes[..count].starts_with(b"HTTP/"));
    }
    let mut client = running.client("admin");
    assert!(
        matches!(client.execute(None, "still-ready", Operation::Status).unwrap(), Output::Status(status) if status.ready)
    );
    let database = running.handle.database();
    // Failures before admission are tallied per network, never written one by one; what
    // is left of the tally is audited when the server stops.
    let before_stop = database
        .audit(&database.admin_session("administration"))
        .unwrap();
    assert!(
        !before_stop
            .iter()
            .any(|event| event.operation == "authentication" && !event.success),
        "an unauthenticated peer drove a durable audit write"
    );
    running.stop_and_join();
    let audit = database
        .audit(&database.admin_session("administration"))
        .unwrap();
    assert!(audit.iter().any(|event| event.operation == "authentication"
        && event.success
        && event.principal == "admin"
        && event.tenant == "tenant-a"));
    let tallied: Vec<_> = audit
        .iter()
        .filter(|event| event.operation == "authentication_failures")
        .collect();
    assert_eq!(tallied.len(), 1, "one event for the one failing network");
    assert_eq!(
        (tallied[0].principal.as_str(), tallied[0].tenant.as_str()),
        ("@transport", "@system")
    );
    let detail = tallied[0].detail.as_deref().unwrap();
    assert!(
        detail.starts_with("network=127.0.0.0/16 count="),
        "{detail}"
    );
}

#[test]
fn privileged_copy_is_chunked_and_backup_paths_are_confined() {
    let running = Running::new();
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "volatile-table",
                Operation::CreateTable(table("sessions", StoragePolicy::MemoryOnly)),
            )
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "durable-table",
                Operation::CreateTable(table("exports", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "volatile-row",
                Operation::Insert {
                    table: "sessions".into(),
                    row: row("one", "explicitly-exported"),
                },
            )
            .unwrap(),
    );
    assert!(matches!(
        admin.execute(
            None,
            "copy-denied",
            Operation::CopyBegin {
                source: "sessions".into(),
                destination: "exports".into(),
                chunk_rows: 1
            }
        ),
        Err(ClientError::Database(Error::Denied))
    ));
    receipt(
        admin
            .execute(
                None,
                "export-grant",
                Operation::Grant {
                    principal: "admin".into(),
                    tenant: "tenant-a".into(),
                    table: "sessions".into(),
                    policy: AccessPolicy {
                        read: true,
                        write: true,
                        export_volatile: true,
                        ..AccessPolicy::default()
                    },
                },
            )
            .unwrap(),
    );
    let job = match admin
        .execute(
            None,
            "copy-begin",
            Operation::CopyBegin {
                source: "sessions".into(),
                destination: "exports".into(),
                chunk_rows: 1,
            },
        )
        .unwrap()
    {
        Output::CopyStarted(job) => job,
        _ => panic!(),
    };
    assert!(
        matches!(admin.execute(None, "copy-chunk", Operation::CopyNext { job }).unwrap(), Output::CopyProgress(progress) if progress.copied == 1 && progress.complete)
    );
    assert!(matches!(
        admin.execute(
            None,
            "escape",
            Operation::Backup {
                destination: "../escape".into()
            }
        ),
        Err(ClientError::Database(Error::Validation(_)))
    ));
    assert!(matches!(
        admin
            .execute(
                None,
                "backup",
                Operation::Backup {
                    destination: "snapshot-1".into()
                }
            )
            .unwrap(),
        Output::Ok
    ));
    let restored = db_core::Database::open(
        running._directory.path().join("backups/snapshot-1"),
        [71; 32],
    )
    .unwrap();
    restored.check_integrity().unwrap();
    let session = restored.administrative_session("admin", "tenant-a");
    let mut tx = restored.begin(&session).unwrap();
    assert_eq!(tx.scan("exports").unwrap().rows.len(), 1);
    assert_eq!(tx.scan("sessions").unwrap().rows.len(), 0);
}

#[test]
fn ingestion_has_pull_backpressure_atomic_chunks_and_replay_receipts() {
    let running = Running::new();
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "create",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    let input = vec![
        row("one", "first"),
        row("two", "second"),
        row("three", "third"),
    ];
    let first_receipt;
    {
        let mut ingest = admin
            .ingest_chunks("records", input.clone(), "load-1", 0, 2)
            .unwrap();
        let first = ingest.next().unwrap().unwrap();
        assert_eq!(first.rows, 2);
        assert_eq!(ingest.next_offset(), 2);
        first_receipt = first.receipt;
        ingest.cancel();
        assert!(ingest.next().is_none());
    }
    let replayed: Vec<_> = admin
        .ingest_chunks("records", input, "load-1", 0, 2)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0].receipt, first_receipt);
    assert_eq!(replayed[1].start_offset, 2);
    let tx = admin.begin().unwrap();
    let selected = admin
        .range(
            Some(tx),
            "records",
            Some(vec![Value::Text("three".into())]),
            None,
            10,
        )
        .unwrap();
    assert_eq!(selected.len(), 2);
    admin.rollback(tx).unwrap();
    assert!(
        admin
            .atomic_batch(
                "bad-batch",
                vec![
                    Operation::Insert {
                        table: "records".into(),
                        row: row("four", "new")
                    },
                    Operation::Insert {
                        table: "records".into(),
                        row: row("one", "duplicate")
                    },
                ]
            )
            .is_err()
    );
    let output = admin
        .execute(
            None,
            "after-failed-batch",
            Operation::Scan {
                table: "records".into(),
            },
        )
        .unwrap();
    assert!(matches!(output, Output::Records(rows) if rows.len() == 3));
}

#[test]
fn disconnect_reclaims_owned_transaction_and_cancellation_registry() {
    let running = Running::new();
    let tx = {
        let mut owner = running.client("admin");
        owner.begin().unwrap()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while running.handle.active_connections() != 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(running.handle.active_connections(), 0);
    let mut other = running.client("admin");
    assert!(matches!(
        other.cancel(tx),
        Err(ClientError::Database(Error::NotFound))
    ));
}

#[test]
fn shared_frame_budget_rejects_before_allocation_and_fails_statement_safely() {
    let running = Running::with_frame_budget(4096);
    let mut admin = running.client("admin");
    receipt(
        admin
            .execute(
                None,
                "create",
                Operation::CreateTable(table("records", StoragePolicy::Durable)),
            )
            .unwrap(),
    );
    for id in ["one", "two"] {
        receipt(
            admin
                .execute(
                    None,
                    id,
                    Operation::Insert {
                        table: "records".into(),
                        row: row(id, &"x".repeat(1500)),
                    },
                )
                .unwrap(),
        );
    }
    let tx = admin.begin().unwrap();
    assert!(matches!(
        admin.execute(
            Some(tx),
            "too-large-result",
            Operation::Scan {
                table: "records".into()
            }
        ),
        Err(ClientError::Database(Error::ResourceLimit(_)))
    ));
    assert!(matches!(
        admin.commit(tx, "failed-statement"),
        Err(ClientError::Database(Error::TransactionFailed))
    ));
    let mut huge = running.client("admin");
    assert!(matches!(
        huge.execute(
            None,
            "too-large-request",
            Operation::Sql {
                query: " ".repeat(8192),
                params: vec![]
            }
        ),
        Err(ClientError::Transport { .. })
    ));
    assert!(matches!(
        huge.execute(None, "must-reconnect", Operation::Status),
        Err(ClientError::Protocol(_))
    ));
    let mut healthy = running.client("admin");
    assert!(
        matches!(healthy.execute(None, "healthy", Operation::Status).unwrap(), Output::Status(status) if status.ready)
    );
}

#[test]
fn native_json_patch_obeys_denied_paths_and_preserves_hidden_siblings() {
    let running = Running::new();
    let mut admin = running.client("admin");
    let mut user = running.client("reader");
    let descriptor = Table::new(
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
    );
    receipt(
        admin
            .execute(None, "json-table", Operation::CreateTable(descriptor))
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "json-row",
                Operation::Insert {
                    table: "documents".into(),
                    row: BTreeMap::from([
                        ("id".into(), Value::Text("one".into())),
                        (
                            "payload".into(),
                            Value::Json(serde_json::json!({"public":1,"private":"secret"})),
                        ),
                    ]),
                },
            )
            .unwrap(),
    );
    receipt(
        admin
            .execute(
                None,
                "json-grant",
                Operation::Grant {
                    principal: "reader".into(),
                    tenant: "tenant-a".into(),
                    table: "documents".into(),
                    policy: AccessPolicy {
                        read: true,
                        write: true,
                        denied_paths: BTreeMap::from([(
                            "payload".into(),
                            vec!["$.private".into()],
                        )]),
                        ..AccessPolicy::default()
                    },
                },
            )
            .unwrap(),
    );
    receipt(
        user.execute(
            None,
            "json-public-patch",
            Operation::PatchJson {
                table: "documents".into(),
                key: vec![Value::Text("one".into())],
                field: "payload".into(),
                path: "$.public".into(),
                replacement: Some(Value::Json(serde_json::json!(2))),
            },
        )
        .unwrap(),
    );
    assert!(matches!(
        user.execute(
            None,
            "json-hidden-patch",
            Operation::PatchJson {
                table: "documents".into(),
                key: vec![Value::Text("one".into())],
                field: "payload".into(),
                path: "$.private".into(),
                replacement: Some(Value::Json(serde_json::json!("secret")))
            }
        ),
        Err(ClientError::Database(Error::Denied))
    ));
    let output = admin
        .execute(
            None,
            "json-check",
            Operation::Get {
                table: "documents".into(),
                key: vec![Value::Text("one".into())],
            },
        )
        .unwrap();
    assert!(
        matches!(output, Output::Record { row: Some(row), .. } if row["payload"] == Value::Json(serde_json::json!({"public":2,"private":"secret"})))
    );
}

#[test]
fn authentication_fails_closed_when_required_audit_cannot_be_written() {
    let running = Running::configured(64 * 1024 * 1024, db_core::Limits::default());
    let database = running.handle.database();
    database
        .inject_audit_fault(Some(db_core::storage::FaultPoint::MidFrame))
        .unwrap();
    match Client::connect(&running.config("admin")) {
        Err(_) => {}
        Ok(mut client) => assert!(
            client
                .execute(None, "must-not-admit", Operation::Status)
                .is_err()
        ),
    }
    assert!(
        !database
            .audit(&database.admin_session("administration"))
            .unwrap()
            .iter()
            .any(|event| event.operation == "authentication" && event.success),
        "no admission may be reported without its audit event"
    );
}
