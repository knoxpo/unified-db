mod support;
use db_client::{ClientError, request_id};
use db_core::{
    AccessPolicy, Error, StoragePolicy, Value,
    wire::{Operation, Output},
};
use support::*;
fn sql(client: &mut db_client::Client, query: &str) -> Output {
    client
        .execute(
            None,
            request_id(),
            Operation::Sql {
                query: query.into(),
                params: vec![],
            },
        )
        .unwrap()
}
fn select(client: &mut db_client::Client, name: &str) {
    client
        .execute(
            None,
            request_id(),
            Operation::DatabaseSelect { name: name.into() },
        )
        .unwrap();
}
#[test]
fn database_namespace_hierarchy_is_durable_and_transactions_and_grants_stay_scoped() {
    let mut server = Running::new();
    let mut admin = server.client("admin");
    let mut peer = server.client("admin");
    let mut reader = server.client("reader");
    let id = request_id();
    let receipt = admin
        .execute(
            None,
            &id,
            Operation::DatabaseCreate {
                name: "analytics".into(),
            },
        )
        .unwrap();
    assert_eq!(
        serde_json::to_string(
            &admin
                .execute(
                    None,
                    &id,
                    Operation::DatabaseCreate {
                        name: "analytics".into()
                    }
                )
                .unwrap()
        )
        .unwrap(),
        serde_json::to_string(&receipt).unwrap()
    );
    assert!(matches!(
        admin.execute(
            None,
            &id,
            Operation::DatabaseCreate {
                name: "different".into()
            }
        ),
        Err(ClientError::Database(Error::RequestMismatch))
    ));
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO items VALUES (1)");
    select(&mut admin, "analytics");
    sql(&mut admin, "CREATE SCHEMA reporting");
    admin
        .execute(
            None,
            request_id(),
            Operation::NamespaceSelect {
                name: "reporting".into(),
            },
        )
        .unwrap();
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO items VALUES (2)");
    let tx = admin.begin().unwrap();
    assert!(
        admin
            .execute(
                None,
                request_id(),
                Operation::DatabaseSelect {
                    name: "default".into()
                }
            )
            .is_err()
    );
    assert!(
        admin
            .execute(
                None,
                request_id(),
                Operation::NamespaceSelect {
                    name: "public".into()
                }
            )
            .is_err()
    );
    assert!(matches!(
        peer.execute(Some(tx), request_id(), Operation::Catalog),
        Err(ClientError::Database(Error::NotFound))
    ));
    admin.rollback(tx).unwrap();
    assert!(
        reader
            .execute(
                None,
                request_id(),
                Operation::DatabaseSelect {
                    name: "analytics".into()
                }
            )
            .is_err()
    );
    admin
        .execute(
            None,
            request_id(),
            Operation::Grant {
                principal: "reader".into(),
                tenant: "tenant-a".into(),
                table: "reporting.items".into(),
                policy: AccessPolicy {
                    read: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    select(&mut reader, "analytics");
    reader
        .execute(
            None,
            request_id(),
            Operation::NamespaceSelect {
                name: "reporting".into(),
            },
        )
        .unwrap();
    let Output::Catalog(catalog) = reader
        .execute(None, request_id(), Operation::Catalog)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].namespace, "reporting");
    let Output::Rows { rows, .. } = sql(&mut reader, "SELECT id FROM items") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(2)]]);
    let Output::Rows { rows, .. } = sql(&mut peer, "SELECT id FROM items") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
    assert!(
        matches!(reader.execute(None,request_id(),Operation::DatabaseList).unwrap(),Output::Databases(db) if db.len()==2)
    );
    admin
        .execute(
            None,
            request_id(),
            Operation::Grant {
                principal: "reader".into(),
                tenant: "tenant-a".into(),
                table: "reporting.items".into(),
                policy: AccessPolicy::default(),
            },
        )
        .unwrap();
    assert!(
        reader
            .execute(
                None,
                request_id(),
                Operation::Sql {
                    query: "SELECT id FROM items".into(),
                    params: vec![]
                }
            )
            .is_err()
    );
    drop((admin, peer, reader));
    server = server.restart();
    let mut admin = server.client("admin");
    select(&mut admin, "analytics");
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT id FROM reporting.items") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(2)]]);
}
#[test]
fn qualified_schema_changes_preserve_data_and_memory_expiry_is_native_and_not_persisted() {
    let mut server = Running::new();
    let mut admin = server.client("admin");
    sql(&mut admin, "CREATE SCHEMA cache");
    admin
        .execute(
            None,
            request_id(),
            Operation::NamespaceSelect {
                name: "cache".into(),
            },
        )
        .unwrap();
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO items VALUES (7)");
    let Output::AdminCatalog(catalog) = admin
        .execute(None, request_id(), Operation::AdminCatalog)
        .unwrap()
    else {
        panic!()
    };
    let migration = db_core::SchemaMigration {
        catalog_epoch: catalog.catalog_epoch,
        security_epoch: catalog.security_epoch,
        cascade: false,
        changes: vec![db_core::SchemaChange::RenameTable {
            table: "cache.items".into(),
            new_name: "renamed".into(),
        }],
    };
    admin
        .execute(
            None,
            request_id(),
            Operation::PreviewMigration(migration.clone()),
        )
        .unwrap();
    admin
        .execute(None, request_id(), Operation::ApplyMigration(migration))
        .unwrap();
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT id FROM renamed") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(7)]]);
    admin
        .execute(
            None,
            request_id(),
            Operation::CreateTable(table("cache.keys", StoragePolicy::MemoryOnly)),
        )
        .unwrap();
    admin
        .execute(
            None,
            request_id(),
            Operation::Insert {
                table: "cache.keys".into(),
                row: row("a", "secret"),
            },
        )
        .unwrap();
    assert!(matches!(
        admin
            .execute(
                None,
                request_id(),
                Operation::Ttl {
                    table: "cache.keys".into(),
                    key: vec![Value::Text("a".into())]
                }
            )
            .unwrap(),
        Output::Value(Value::Int(-1))
    ));
    admin
        .execute(
            None,
            request_id(),
            Operation::Expire {
                table: "cache.keys".into(),
                key: vec![Value::Text("a".into())],
                ttl_ms: Some(0),
            },
        )
        .unwrap();
    assert!(matches!(
        admin
            .execute(
                None,
                request_id(),
                Operation::Ttl {
                    table: "cache.keys".into(),
                    key: vec![Value::Text("a".into())]
                }
            )
            .unwrap(),
        Output::Value(Value::Int(-2))
    ));
    drop(admin);
    server = server.restart();
    let mut admin = server.client("admin");
    assert!(
        matches!(admin.execute(None,request_id(),Operation::Scan{table:"cache.keys".into()}).unwrap(),Output::Records(rows) if rows.is_empty())
    );
}

#[test]
fn autocommit_request_ids_cannot_replay_sql_in_a_different_namespace() {
    let server = Running::new();
    let mut admin = server.client("admin");
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(&mut admin, "CREATE SCHEMA other");
    sql(
        &mut admin,
        "CREATE TABLE other.items (id INTEGER PRIMARY KEY)",
    );
    let id = request_id();
    let op = Operation::Sql {
        query: "INSERT INTO items VALUES (1)".into(),
        params: vec![],
    };
    admin.execute(None, &id, op.clone()).unwrap();
    admin
        .execute(
            None,
            request_id(),
            Operation::NamespaceSelect {
                name: "other".into(),
            },
        )
        .unwrap();
    assert!(matches!(
        admin.execute(None, &id, op),
        Err(ClientError::Database(Error::RequestMismatch))
    ));
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT id FROM items") else {
        panic!()
    };
    assert!(rows.is_empty());
}

#[test]
fn database_creation_receipts_have_an_explicit_domain_separate_from_selected_store() {
    let server = Running::new();
    let mut admin = server.client("admin");
    let id = request_id();
    admin
        .execute(
            None,
            &id,
            Operation::DatabaseCreate {
                name: "created".into(),
            },
        )
        .unwrap();
    assert!(matches!(
        admin
            .execute(None, request_id(), Operation::Outcome { id: id.clone() })
            .unwrap(),
        Output::Outcome(None)
    ));
    assert!(
        matches!(admin.execute(None,request_id(),Operation::DatabaseOutcome{id:id.clone()}).unwrap(),Output::Outcome(Some(receipt)) if receipt.request_id==id)
    );
    let mut reader = server.client("reader");
    assert!(matches!(
        reader.execute(None, request_id(), Operation::DatabaseOutcome { id }),
        Err(ClientError::Database(Error::Denied))
    ));
}

fn hierarchy(
    client: &mut db_client::Client,
    database: bool,
    name: &str,
    action: db_core::HierarchyAction,
) -> db_core::HierarchyPreview {
    let operation = if database {
        Operation::PreviewDatabaseChange {
            name: name.into(),
            action,
        }
    } else {
        Operation::PreviewNamespaceChange {
            name: name.into(),
            action,
        }
    };
    let Output::HierarchyPreview(preview) = client.execute(None, request_id(), operation).unwrap()
    else {
        panic!("expected preview")
    };
    preview
}
#[test]
fn database_lifecycle_preview_fences_names_data_and_transactions_and_retires_deleted_sessions() {
    use db_core::HierarchyAction;
    let server = Running::new();
    let mut admin = server.client("admin");
    admin
        .execute(
            None,
            request_id(),
            Operation::DatabaseCreate {
                name: "alpha".into(),
            },
        )
        .unwrap();
    select(&mut admin, "alpha");
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(&mut admin, "INSERT INTO items VALUES (1)");
    let rename = HierarchyAction::Rename {
        new_name: "beta".into(),
    };
    let stale = hierarchy(&mut admin, true, "alpha", rename.clone());
    sql(&mut admin, "INSERT INTO items VALUES (2)");
    assert!(matches!(
        admin.execute(
            None,
            request_id(),
            Operation::ApplyDatabaseChange {
                name: "alpha".into(),
                action: rename.clone(),
                expected_token: stale.token
            }
        ),
        Err(ClientError::Database(Error::Conflict))
    ));
    let mut peer = server.client("admin");
    select(&mut peer, "alpha");
    let tx = peer.begin().unwrap();
    assert!(
        !hierarchy(&mut admin, true, "alpha", rename.clone())
            .blocked
            .is_empty()
    );
    peer.rollback(tx).unwrap();
    let preview = hierarchy(&mut admin, true, "alpha", rename.clone());
    assert!(
        preview
            .affected
            .iter()
            .any(|object| object == "table:items")
    );
    assert_eq!(preview.records, 2);
    let id = request_id();
    admin
        .execute(
            None,
            &id,
            Operation::ApplyDatabaseChange {
                name: "alpha".into(),
                action: rename,
                expected_token: preview.token,
            },
        )
        .unwrap();
    assert!(
        peer.execute(None, request_id(), Operation::Catalog)
            .is_err()
    );
    select(&mut admin, "beta");
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT id FROM items ORDER BY id") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(1)], vec![Value::Int(2)]]);
    let restricted = hierarchy(
        &mut admin,
        true,
        "beta",
        HierarchyAction::Delete { cascade: false },
    );
    assert!(!restricted.blocked.is_empty());
    let deletion = HierarchyAction::Delete { cascade: true };
    let preview = hierarchy(&mut admin, true, "beta", deletion.clone());
    admin
        .execute(
            None,
            request_id(),
            Operation::ApplyDatabaseChange {
                name: "beta".into(),
                action: deletion,
                expected_token: preview.token,
            },
        )
        .unwrap();
    assert!(
        admin
            .execute(None, request_id(), Operation::Catalog)
            .is_err()
    );
    select(&mut admin, "default");
    assert!(
        admin
            .execute(
                None,
                request_id(),
                Operation::DatabaseSelect {
                    name: "beta".into()
                }
            )
            .is_err()
    );
    assert!(matches!(
        admin
            .execute(None, request_id(), Operation::DatabaseOutcome { id })
            .unwrap(),
        Output::Outcome(Some(_))
    ));
    assert!(
        !hierarchy(
            &mut admin,
            true,
            "default",
            HierarchyAction::Delete { cascade: true }
        )
        .blocked
        .is_empty()
    );
    let mut reader = server.client("reader");
    assert!(matches!(
        reader.execute(
            None,
            request_id(),
            Operation::PreviewDatabaseChange {
                name: "default".into(),
                action: HierarchyAction::Delete { cascade: false }
            }
        ),
        Err(ClientError::Database(Error::Denied))
    ));
}
#[test]
fn namespace_lifecycle_preview_is_exact_and_structural_across_tenants_and_recovery() {
    use db_core::HierarchyAction;
    let mut server = Running::new();
    let mut admin = server.client("admin");
    sql(&mut admin, "CREATE SCHEMA reports");
    sql(
        &mut admin,
        "CREATE TABLE reports.items (id INTEGER PRIMARY KEY)",
    );
    sql(&mut admin, "INSERT INTO reports.items VALUES (1)");
    sql(
        &mut admin,
        "CREATE TABLE external (id INTEGER PRIMARY KEY REFERENCES reports.items(id))",
    );
    sql(&mut admin, "INSERT INTO external VALUES (1)");
    admin
        .execute(
            None,
            request_id(),
            Operation::Grant {
                principal: "reader".into(),
                tenant: "tenant-a".into(),
                table: "reports.items".into(),
                policy: AccessPolicy {
                    read: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let rename = HierarchyAction::Rename {
        new_name: "renamed".into(),
    };
    let preview = hierarchy(&mut admin, false, "reports", rename.clone());
    assert!(
        preview
            .affected
            .iter()
            .any(|object| object.contains("external"))
    );
    admin
        .execute(
            None,
            request_id(),
            Operation::ApplyNamespaceChange {
                name: "reports".into(),
                action: rename,
                expected_token: preview.token,
            },
        )
        .unwrap();
    let mut reader = server.client("reader");
    let Output::Rows { rows, .. } = sql(&mut reader, "SELECT id FROM renamed.items") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
    let preview = hierarchy(
        &mut admin,
        false,
        "renamed",
        HierarchyAction::Delete { cascade: false },
    );
    assert!(!preview.blocked.is_empty());
    let deletion = HierarchyAction::Delete { cascade: true };
    let stale = hierarchy(&mut admin, false, "renamed", deletion.clone());
    sql(&mut admin, "INSERT INTO renamed.items VALUES (2)");
    assert!(matches!(
        admin.execute(
            None,
            request_id(),
            Operation::ApplyNamespaceChange {
                name: "renamed".into(),
                action: deletion.clone(),
                expected_token: stale.token
            }
        ),
        Err(ClientError::Database(Error::Conflict))
    ));
    let preview = hierarchy(&mut admin, false, "renamed", deletion.clone());
    admin
        .execute(
            None,
            request_id(),
            Operation::ApplyNamespaceChange {
                name: "renamed".into(),
                action: deletion,
                expected_token: preview.token,
            },
        )
        .unwrap();
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT id FROM external") else {
        panic!()
    };
    assert_eq!(rows, vec![vec![Value::Int(1)]]);
    assert!(
        reader
            .execute(
                None,
                request_id(),
                Operation::Sql {
                    query: "SELECT id FROM renamed.items".into(),
                    params: vec![]
                }
            )
            .is_err()
    );
    drop((admin, reader));
    server = server.restart();
    let mut admin = server.client("admin");
    let Output::Namespaces(names) = admin
        .execute(None, request_id(), Operation::NamespaceList)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(names, vec!["public"]);
}

#[test]
fn system_catalog_is_live_admin_only_and_sealed_across_sql_native_and_batches() {
    let server = Running::new();
    let mut admin = server.client("admin");
    let mut peer = server.client("admin");
    let mut reader = server.client("reader");
    sql(
        &mut admin,
        "CREATE TABLE secret (id INTEGER PRIMARY KEY, payload TEXT)",
    );
    sql(
        &mut admin,
        "INSERT INTO secret VALUES (1, 'record contents must never enter system catalog')",
    );
    assert!(
        admin
            .execute(
                None,
                request_id(),
                Operation::DatabaseCreate {
                    name: "unified".into()
                }
            )
            .is_err()
    );
    let Output::Databases(visible) = admin
        .execute(None, request_id(), Operation::DatabaseList)
        .unwrap()
    else {
        panic!()
    };
    assert!(
        visible
            .iter()
            .any(|d| d.name == "unified" && d.read_only && !d.is_default)
    );
    let Output::Databases(visible) = reader
        .execute(None, request_id(), Operation::DatabaseList)
        .unwrap()
    else {
        panic!()
    };
    assert!(!visible.iter().any(|d| d.name == "unified"));
    assert!(
        reader
            .execute(
                None,
                request_id(),
                Operation::DatabaseSelect {
                    name: "unified".into()
                }
            )
            .is_err()
    );
    select(&mut admin, "unified");
    let Output::Rows { rows, .. } = sql(
        &mut admin,
        "SELECT name FROM collections WHERE database = 'default'",
    ) else {
        panic!()
    };
    assert!(
        rows.iter()
            .any(|r| r == &vec![Value::Text("secret".into())])
    );
    let raw = serde_json::to_string(
        &admin
            .execute(
                None,
                request_id(),
                Operation::Scan {
                    table: "collections".into(),
                },
            )
            .unwrap(),
    )
    .unwrap();
    assert!(!raw.contains("record contents must never enter"));
    let Output::Rows { rows: before, .. } =
        sql(&mut admin, "SELECT id, name FROM principals ORDER BY id")
    else {
        panic!()
    };
    assert!(!before.is_empty());
    for operation in [
        Operation::Sql {
            query: "DELETE FROM principals".into(),
            params: vec![],
        },
        Operation::Sql {
            query: "CREATE TABLE hacked (id INTEGER PRIMARY KEY)".into(),
            params: vec![],
        },
        Operation::Delete {
            table: "principals".into(),
            key: vec![Value::Text("1".into())],
        },
        Operation::NamespaceCreate {
            name: "hacked".into(),
        },
        Operation::RoleChange(db_core::RoleChange::Save(db_core::Role {
            tenant: "tenant-a".into(),
            name: "hacked".into(),
            ..Default::default()
        })),
        Operation::AtomicBatch {
            operations: vec![Operation::Sql {
                query: "DELETE FROM principals".into(),
                params: vec![],
            }],
        },
        Operation::Checkpoint,
        Operation::Backup {
            destination: "system".into(),
        },
        Operation::CopyBegin {
            source: "principals".into(),
            destination: "roles".into(),
            chunk_rows: 1,
        },
    ] {
        assert!(admin.execute(None, request_id(), operation).is_err());
    }
    let Output::Rows { rows: after, .. } =
        sql(&mut admin, "SELECT id, name FROM principals ORDER BY id")
    else {
        panic!()
    };
    assert_eq!(before, after);
    let snapshot = admin.begin().unwrap();
    sql(&mut peer, "CREATE TABLE added (id INTEGER PRIMARY KEY)");
    let query = "SELECT name FROM collections WHERE name = 'added'";
    let Output::Rows { rows, .. } = admin
        .execute(
            Some(snapshot),
            request_id(),
            Operation::Sql {
                query: query.into(),
                params: vec![],
            },
        )
        .unwrap()
    else {
        panic!()
    };
    assert!(rows.is_empty());
    admin.rollback(snapshot).unwrap();
    let Output::Rows { rows, .. } = sql(&mut admin, query) else {
        panic!()
    };
    assert_eq!(rows.len(), 1);
    select(&mut admin, "default");
    let Output::Rows { rows, .. } = sql(&mut admin, "SELECT payload FROM secret") else {
        panic!()
    };
    assert_eq!(
        rows,
        vec![vec![Value::Text(
            "record contents must never enter system catalog".into()
        )]]
    );
    assert!(!server.data_path().join("unified").exists());
}

#[test]
fn trigger_edits_are_atomic_and_routine_kind_uses_valid_compiler_source() {
    let server = Running::new();
    let mut admin = server.client("admin");
    sql(&mut admin, "CREATE TABLE items (id INTEGER PRIMARY KEY)");
    sql(
        &mut admin,
        "CREATE FUNCTION hook() RETURNS TRIGGER LANGUAGE CORE_SQL AS 'BEGIN RETURN NULL; END'",
    );
    sql(
        &mut admin,
        "CREATE PROCEDURE procedure_hook() LANGUAGE CORE_SQL AS 'BEGIN RETURN NULL; END'",
    );
    let Output::AdminCatalog(catalog) = admin
        .execute(None, request_id(), Operation::AdminCatalog)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(catalog.routine_kinds["hook"], "Function");
    assert_eq!(catalog.routine_kinds["procedure_hook"], "Procedure");
    let original = db_core::Trigger {
        name: "on_insert".into(),
        table: "items".into(),
        event: db_core::TriggerEvent::Insert,
        timing: db_core::TriggerTiming::Before,
        order: 0,
        routine: "hook".into(),
    };
    admin
        .execute(
            None,
            request_id(),
            Operation::RegisterTrigger(original.clone()),
        )
        .unwrap();
    let mut invalid = original.clone();
    invalid.routine = "missing".into();
    assert!(
        admin
            .execute(
                None,
                request_id(),
                Operation::AtomicBatch {
                    operations: vec![
                        Operation::DropTrigger {
                            name: original.name.clone()
                        },
                        Operation::RegisterTrigger(invalid)
                    ]
                }
            )
            .is_err()
    );
    let Output::AdminCatalog(catalog) = admin
        .execute(None, request_id(), Operation::AdminCatalog)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(catalog.triggers, vec![original.clone()]);
    let mut changed = original.clone();
    changed.order = 1;
    admin
        .execute(
            None,
            request_id(),
            Operation::AtomicBatch {
                operations: vec![
                    Operation::DropTrigger {
                        name: original.name,
                    },
                    Operation::RegisterTrigger(changed.clone()),
                ],
            },
        )
        .unwrap();
    let Output::AdminCatalog(catalog) = admin
        .execute(None, request_id(), Operation::AdminCatalog)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(catalog.triggers, vec![changed]);
}
