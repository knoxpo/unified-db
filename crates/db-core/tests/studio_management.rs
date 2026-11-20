use db_core::*;
use std::collections::{BTreeMap, BTreeSet};

fn column(name: &str, data_type: DataType) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable: false,
    }
}
fn table(name: &str, storage: StoragePolicy) -> Table {
    Table::new(
        name,
        vec![
            column("id", DataType::Int),
            column("status", DataType::Text),
        ],
        vec!["id".into()],
        storage,
    )
}
fn row(id: i64, status: &str) -> Row {
    BTreeMap::from([
        ("id".into(), Value::Int(id)),
        ("status".into(), Value::Text(status.into())),
    ])
}
fn policy() -> AccessPolicy {
    AccessPolicy {
        read: true,
        ..Default::default()
    }
}
fn equal(field: &str, value: Value) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column(field.into())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Literal(value)),
    }
}
fn role(tenant: &str, name: &str, parents: &[&str], resource: &str, policy: AccessPolicy) -> Role {
    Role {
        tenant: tenant.into(),
        name: name.into(),
        parents: parents.iter().map(|name| (*name).into()).collect(),
        grants: BTreeMap::from([(resource.into(), policy)]),
    }
}
fn membership(tx: &mut Transaction, tenant: &str, principal: &str, roles: &[&str]) {
    tx.change_role(RoleChange::Membership(Membership {
        tenant: tenant.into(),
        principal: principal.into(),
        roles: roles.iter().map(|name| (*name).into()).collect(),
    }))
    .unwrap();
}
fn migration(tx: &Transaction, changes: Vec<SchemaChange>, cascade: bool) -> SchemaMigration {
    let catalog = tx.admin_catalog().unwrap();
    SchemaMigration {
        catalog_epoch: catalog.catalog_epoch,
        security_epoch: catalog.security_epoch,
        changes,
        cascade,
    }
}

#[test]
fn role_graph_rejects_cycles_depth_overflow_and_cross_tenant_references() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "base",
        &[],
        "records",
        policy(),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "other",
        "foreign",
        &[],
        "records",
        policy(),
    )))
    .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        tx.change_role(RoleChange::Save(role(
            "team",
            "base",
            &["base"],
            "records",
            policy()
        ))),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        tx.change_role(RoleChange::Save(role(
            "team",
            "child",
            &["foreign"],
            "records",
            policy()
        ))),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        tx.change_role(RoleChange::Membership(Membership {
            tenant: "team".into(),
            principal: "reader".into(),
            roles: BTreeSet::from(["foreign".into()])
        })),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    for depth in 1..=16 {
        let name = format!("depth_{depth}");
        let parent = format!("depth_{}", depth - 1);
        let parents = if depth == 1 {
            vec![]
        } else {
            vec![parent.as_str()]
        };
        tx.change_role(RoleChange::Save(role(
            "team",
            &name,
            &parents,
            "records",
            policy(),
        )))
        .unwrap();
    }
    tx.commit("depth-sixteen").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        tx.change_role(RoleChange::Save(role(
            "team",
            "depth_17",
            &["depth_16"],
            "records",
            policy()
        ))),
        Err(Error::ResourceLimit(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "child",
        &["base"],
        "records",
        policy(),
    )))
    .unwrap();
    assert!(matches!(
        tx.change_role(RoleChange::Save(role(
            "team",
            "base",
            &["child"],
            "records",
            policy()
        ))),
        Err(Error::Validation(_))
    ));
}

#[test]
fn management_catalog_and_policy_explanations_remain_administrator_only() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&db.session("reader", "team")).unwrap();
    assert!(!tx.capabilities().unwrap().admin);
    assert_eq!(tx.admin_catalog().unwrap_err(), Error::Denied);
    assert_eq!(
        tx.effective_access("reader", "team", "records")
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        tx.check_policy(PolicyCheck {
            principal: "reader".into(),
            tenant: "team".into(),
            resource: "records".into(),
            write: false,
            old: None,
            new: None
        })
        .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        tx.change_role(RoleChange::Save(role(
            "team",
            "self_admin",
            &[],
            "records",
            policy()
        )))
        .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn role_deletion_requires_removing_parent_dependencies_and_memberships() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "base",
        &[],
        "records",
        policy(),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "child",
        &["base"],
        "records",
        policy(),
    )))
    .unwrap();
    membership(&mut tx, "team", "reader", &["base"]);
    tx.commit("roles").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(
        tx.change_role(RoleChange::Remove {
            tenant: "team".into(),
            name: "base".into()
        })
        .unwrap_err(),
        Error::Constraint
    );
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Remove {
        tenant: "team".into(),
        name: "child".into(),
    })
    .unwrap();
    tx.commit("remove-child").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(
        tx.change_role(RoleChange::Remove {
            tenant: "team".into(),
            name: "base".into()
        })
        .unwrap_err(),
        Error::Constraint
    );
    let mut tx = db.begin(&admin).unwrap();
    membership(&mut tx, "team", "reader", &[]);
    tx.change_role(RoleChange::Remove {
        tenant: "team".into(),
        name: "base".into(),
    })
    .unwrap();
    tx.commit("remove-membership-and-role").unwrap();
    assert!(
        db.begin(&admin)
            .unwrap()
            .admin_catalog()
            .unwrap()
            .roles
            .is_empty()
    );
    assert!(
        db.begin(&db.session("reader", "team"))
            .unwrap()
            .catalog()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn inherited_denials_union_direct_policy_overrides_and_tenants_stay_isolated() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    let mut docs = table("records", StoragePolicy::MemoryOnly);
    docs.columns.extend([
        column("secret", DataType::Text),
        column("attrs", DataType::Json { schema: None }),
    ]);
    tx.create_table(docs).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "first",
        &[],
        "records",
        AccessPolicy {
            denied_fields: BTreeSet::from(["secret".into()]),
            denied_paths: BTreeMap::from([("attrs".into(), vec!["$.a".into()])]),
            ..policy()
        },
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "second",
        &[],
        "records",
        AccessPolicy {
            denied_paths: BTreeMap::from([("attrs".into(), vec!["$.b".into()])]),
            ..policy()
        },
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "combined",
        &["first", "second"],
        "records",
        policy(),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "other",
        "combined",
        &[],
        "records",
        AccessPolicy::default(),
    )))
    .unwrap();
    membership(&mut tx, "team", "reader", &["combined"]);
    membership(&mut tx, "other", "reader", &["combined"]);
    tx.commit("roles").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let mut record = row(1, "visible");
    record.extend([
        ("secret".into(), Value::Text("hidden".into())),
        (
            "attrs".into(),
            Value::Json(serde_json::json!({"a":1,"b":2,"public":3})),
        ),
    ]);
    tx.insert("records", record).unwrap();
    tx.commit("memory-row").unwrap();
    let mut tx = db.begin(&db.session("reader", "team")).unwrap();
    let record = tx.get("records", &vec![Value::Int(1)]).unwrap().unwrap();
    assert!(!record.fields.contains_key("secret"));
    assert_eq!(
        record.fields["attrs"].value(),
        &Value::Json(serde_json::json!({"public":3}))
    );
    let mut other = db.begin(&db.session("reader", "other")).unwrap();
    assert_eq!(
        other.get("records", &vec![Value::Int(1)]).unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&admin).unwrap();
    let access = tx.effective_access("reader", "team", "records").unwrap();
    assert_eq!(access.source, "roles");
    assert_eq!(access.roles, vec!["combined", "first", "second"]);
    assert_eq!(access.denied_paths["attrs"], vec!["$.a", "$.b"]);
    tx.grant("reader", "team", "records", policy()).unwrap();
    tx.commit("direct-allow").unwrap();
    let mut reader = db.begin(&db.session("reader", "team")).unwrap();
    assert!(
        reader
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields
            .contains_key("secret")
    );
    let mut tx = db.begin(&admin).unwrap();
    tx.grant("reader", "team", "records", AccessPolicy::default())
        .unwrap();
    tx.commit("direct-deny").unwrap();
    assert_eq!(
        reader.get("records", &vec![Value::Int(1)]).unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&db.session("reader", "team")).unwrap();
    assert_eq!(
        tx.get("records", &vec![Value::Int(1)]).unwrap_err(),
        Error::Denied
    );
    let tx = db.begin(&admin).unwrap();
    let access = tx.effective_access("reader", "team", "records").unwrap();
    assert_eq!(access.source, "direct");
    assert!(access.roles.is_empty());
    assert_eq!(access.candidates.len(), 1);
    assert!(!access.candidates[0].read);
}

#[test]
fn write_using_and_check_must_succeed_within_the_same_inherited_grant() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [31; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    tx.insert("records", row(1, "before")).unwrap();
    let write = |using: &str, check: &str| AccessPolicy {
        read: true,
        write: true,
        constraint_probe: true,
        using: Some(equal("status", Value::Text(using.into()))),
        check: Some(equal("status", Value::Text(check.into()))),
        ..Default::default()
    };
    tx.change_role(RoleChange::Save(role(
        "team",
        "old_matches",
        &[],
        "records",
        write("before", "blocked"),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "new_matches",
        &[],
        "records",
        write("blocked", "after"),
    )))
    .unwrap();
    membership(&mut tx, "team", "writer", &["old_matches", "new_matches"]);
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert!(
        !tx.check_policy(PolicyCheck {
            principal: "writer".into(),
            tenant: "team".into(),
            resource: "records".into(),
            write: true,
            old: Some(row(1, "before")),
            new: Some(row(1, "after"))
        })
        .unwrap()
        .allowed
    );
    let mut tx = db.begin(&db.session("writer", "team")).unwrap();
    assert_eq!(
        tx.put("records", row(1, "after")).unwrap_err(),
        Error::Denied
    );
    let mut old_snapshot = db.begin(&db.session("writer", "team")).unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "old_matches",
        &[],
        "records",
        write("before", "after"),
    )))
    .unwrap();
    tx.commit("complete-grant").unwrap();
    assert_eq!(
        old_snapshot
            .get("records", &vec![Value::Int(1)])
            .unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&db.session("writer", "team")).unwrap();
    tx.put("records", row(1, "after")).unwrap();
    tx.commit("authorized-write").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    membership(&mut tx, "team", "writer", &[]);
    tx.commit("revoke-membership").unwrap();
    let mut tx = db.begin(&db.session("writer", "team")).unwrap();
    assert_eq!(
        tx.get("records", &vec![Value::Int(1)]).unwrap_err(),
        Error::Denied
    );
}

#[test]
fn constraint_probe_authority_cannot_be_borrowed_from_a_failed_grant() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [32; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("parents", StoragePolicy::Durable))
        .unwrap();
    let mut child = table("children", StoragePolicy::Durable);
    child.foreign_keys.push(ForeignKey {
        on_delete: Default::default(),
        columns: vec!["id".into()],
        parent_table: "parents".into(),
        parent_columns: vec!["id".into()],
    });
    tx.create_table(child).unwrap();
    tx.insert("parents", row(1, "parent")).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "writer",
        &[],
        "children",
        AccessPolicy {
            read: true,
            write: true,
            ..Default::default()
        },
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "probe",
        &[],
        "children",
        AccessPolicy {
            read: true,
            write: true,
            constraint_probe: true,
            check: Some(Expr::Literal(Value::Bool(false))),
            ..Default::default()
        },
    )))
    .unwrap();
    membership(&mut tx, "team", "writer", &["writer", "probe"]);
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&db.session("writer", "team")).unwrap();
    assert_eq!(
        tx.insert("children", row(1, "child")).unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "probe",
        &[],
        "children",
        AccessPolicy {
            read: true,
            write: true,
            constraint_probe: true,
            ..Default::default()
        },
    )))
    .unwrap();
    tx.commit("grant-probe").unwrap();
    let mut tx = db.begin(&db.session("writer", "team")).unwrap();
    tx.insert("children", row(1, "child")).unwrap();
    tx.commit("permitted-child").unwrap();
}

#[test]
fn export_requires_read_and_export_in_one_grant_and_revokes_live_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [33; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("source", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.create_table(table("destination", StoragePolicy::Durable))
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "read",
        &[],
        "source",
        policy(),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "export",
        &[],
        "source",
        AccessPolicy {
            export_volatile: true,
            ..Default::default()
        },
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "destination",
        &[],
        "destination",
        AccessPolicy {
            read: true,
            write: true,
            ..Default::default()
        },
    )))
    .unwrap();
    membership(
        &mut tx,
        "team",
        "reader",
        &["read", "export", "destination"],
    );
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("source", row(1, "volatile")).unwrap();
    tx.commit("memory-row").unwrap();
    let reader = db.session("reader", "team");
    assert!(matches!(
        db.start_copy(&reader, "source", "destination", 1),
        Err(Error::Denied)
    ));
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "read",
        &[],
        "source",
        AccessPolicy {
            export_volatile: true,
            ..policy()
        },
    )))
    .unwrap();
    tx.commit("complete-export").unwrap();
    let mut job = db.start_copy(&reader, "source", "destination", 1).unwrap();
    let mut tx = db.begin(&admin).unwrap();
    membership(&mut tx, "team", "reader", &[]);
    tx.commit("revoke-export").unwrap();
    assert_eq!(job.next_chunk("copy").unwrap_err(), Error::Denied);
    assert!(
        db.begin(&admin)
            .unwrap()
            .scan("destination")
            .unwrap()
            .rows
            .is_empty()
    );
}

#[test]
fn populated_rename_rewrites_structural_dependencies_without_touching_literals() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [34; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    let mut nodes = table("nodes", StoragePolicy::Durable);
    nodes
        .columns
        .push(column("attrs", DataType::Json { schema: None }));
    nodes.unique.push(vec!["status".into()]);
    nodes.checks.push(Expr::Binary {
        left: Box::new(Expr::Column("status".into())),
        op: BinaryOp::Ne,
        right: Box::new(Expr::Literal(Value::Text("status".into()))),
    });
    nodes.indexes.push(OrderedIndex {
        name: "by_status".into(),
        columns: vec!["status".into()],
        unique: false,
        state: IndexState::Ready,
    });
    nodes
        .search
        .push(SearchIndex::new("text", [("status".into(), 1.0)]));
    nodes.json_indexes.push(JsonPathIndex {
        name: "json_status".into(),
        field: "attrs".into(),
        path: "$.status".into(),
        data_type: DataType::Text,
        state: IndexState::Ready,
    });
    tx.create_table(nodes).unwrap();
    let mut child = table("children", StoragePolicy::Durable);
    child.foreign_keys.push(ForeignKey {
        on_delete: Default::default(),
        columns: vec!["id".into()],
        parent_table: "nodes".into(),
        parent_columns: vec!["id".into()],
    });
    tx.create_table(child).unwrap();
    let mut edges = table("links", StoragePolicy::Durable);
    edges.columns.extend([
        column("from_id", DataType::Int),
        column("to_id", DataType::Int),
    ]);
    edges.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "nodes".into(),
        to_table: "nodes".into(),
        from_columns: vec!["from_id".into()],
        to_columns: vec!["to_id".into()],
    });
    tx.create_table(edges).unwrap();
    tx.register_routine(Routine {
        name: "read_nodes".into(),
        params: vec![],
        param_types: vec![],
        return_type: Some(DataType::Text),
        read_only: true,
        body: vec![
            Instruction::ForEach {
                table: "nodes".into(),
                binding: "n".into(),
                body: vec![Instruction::Let {
                    name: "saved".into(),
                    value: Expr::Column("n.status".into()),
                }],
            },
            Instruction::Return(Expr::Literal(Value::Text("nodes.status".into()))),
        ],
    })
    .unwrap();
    tx.set_routine_source(
        "read_nodes",
        "source contains nodes.status as an ordinary literal".into(),
    )
    .unwrap();
    tx.register_routine(Routine {
        name: "before_update".into(),
        params: vec![],
        param_types: vec![],
        return_type: Some(DataType::Text),
        read_only: true,
        body: vec![Instruction::Return(Expr::Literal(Value::Text(
            "nodes.status".into(),
        )))],
    })
    .unwrap();
    tx.register_trigger(Trigger {
        name: "on_nodes".into(),
        table: "nodes".into(),
        event: TriggerEvent::Update,
        timing: TriggerTiming::Before,
        order: 0,
        routine: "before_update".into(),
    })
    .unwrap();
    tx.grant(
        "reader",
        "team",
        "nodes",
        AccessPolicy {
            using: Some(equal("status", Value::Text("node one".into()))),
            denied_fields: BTreeSet::from(["status".into()]),
            denied_paths: BTreeMap::from([("attrs".into(), vec!["$.status".into()])]),
            ..policy()
        },
    )
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "reader_role",
        &[],
        "nodes",
        AccessPolicy {
            using: Some(equal("status", Value::Text("nodes.status".into()))),
            ..policy()
        },
    )))
    .unwrap();
    membership(&mut tx, "team", "role_reader", &["reader_role"]);
    for (id, status) in [(1, "node one"), (2, "node two")] {
        let mut record = row(id, status);
        record.insert(
            "attrs".into(),
            Value::Json(serde_json::json!({"status":"nodes.status"})),
        );
        tx.insert("nodes", record).unwrap();
    }
    tx.insert("children", row(1, "child")).unwrap();
    let mut link = row(1, "edge");
    link.extend([
        ("from_id".into(), Value::Int(1)),
        ("to_id".into(), Value::Int(2)),
    ]);
    tx.insert("links", link).unwrap();
    tx.commit("dependent-schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![
            SchemaChange::RenameTable {
                table: "nodes".into(),
                new_name: "vertices".into(),
            },
            SchemaChange::RenameColumn {
                table: "nodes".into(),
                column: "id".into(),
                new_name: "node_id".into(),
            },
            SchemaChange::RenameColumn {
                table: "vertices".into(),
                column: "status".into(),
                new_name: "label".into(),
            },
            SchemaChange::RenameColumn {
                table: "vertices".into(),
                column: "attrs".into(),
                new_name: "document".into(),
            },
        ],
        false,
    );
    let preview = tx.preview_migration(&plan).unwrap();
    for dependency in [
        "table:vertices",
        "table:children",
        "table:links",
        "routine:read_nodes",
        "trigger:on_nodes",
    ] {
        assert!(
            preview.affected.iter().any(|name| name == dependency),
            "missing preview dependency {dependency}: {:?}",
            preview.affected
        );
    }
    assert!(
        tx.admin_catalog()
            .unwrap()
            .tables
            .iter()
            .any(|table| table.name == "nodes")
    );
    assert_eq!(
        tx.get("nodes", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Text("node one".into())
    );
    tx.apply_migration(&plan).unwrap();
    tx.commit("rename").unwrap();
    let catalog = db.begin(&admin).unwrap().admin_catalog().unwrap();
    let nodes = catalog
        .tables
        .iter()
        .find(|table| table.name == "vertices")
        .unwrap();
    assert_eq!(nodes.primary_key, vec!["node_id"]);
    assert_eq!(nodes.unique, vec![vec!["label"]]);
    assert_eq!(nodes.indexes[0].columns, vec!["label"]);
    assert!(nodes.search[0].fields.contains_key("label"));
    assert_eq!(nodes.json_indexes[0].field, "document");
    assert_eq!(nodes.json_indexes[0].path, "$.status");
    assert_eq!(
        nodes.checks[0],
        Expr::Binary {
            left: Box::new(Expr::Column("label".into())),
            op: BinaryOp::Ne,
            right: Box::new(Expr::Literal(Value::Text("status".into())))
        }
    );
    let child = catalog
        .tables
        .iter()
        .find(|table| table.name == "children")
        .unwrap();
    assert_eq!(child.foreign_keys[0].parent_table, "vertices");
    assert_eq!(child.foreign_keys[0].parent_columns, vec!["node_id"]);
    let edge = catalog
        .tables
        .iter()
        .find(|table| table.name == "links")
        .unwrap()
        .edge
        .as_ref()
        .unwrap();
    assert_eq!(edge.from_table, "vertices");
    assert_eq!(edge.to_table, "vertices");
    assert_eq!(catalog.triggers[0].table, "vertices");
    let grant = catalog
        .grants
        .iter()
        .find(|grant| grant.principal == "reader")
        .unwrap();
    assert_eq!(grant.resource, "vertices");
    assert_eq!(grant.policy.denied_fields, BTreeSet::from(["label".into()]));
    assert_eq!(
        grant.policy.denied_paths,
        BTreeMap::from([("document".into(), vec!["$.status".into()])])
    );
    assert_eq!(
        grant.policy.using,
        Some(equal("label", Value::Text("node one".into())))
    );
    assert!(catalog.roles[0].grants.contains_key("vertices"));
    assert_eq!(
        catalog.roles[0].grants["vertices"].using,
        Some(equal("label", Value::Text("nodes.status".into())))
    );
    let routine = catalog
        .routines
        .iter()
        .find(|routine| routine.name == "read_nodes")
        .unwrap();
    assert_eq!(
        routine.body,
        vec![
            Instruction::ForEach {
                table: "vertices".into(),
                binding: "n".into(),
                body: vec![Instruction::Let {
                    name: "saved".into(),
                    value: Expr::Column("n.label".into())
                }]
            },
            Instruction::Return(Expr::Literal(Value::Text("nodes.status".into())))
        ]
    );
    assert_eq!(
        catalog.routine_sources["read_nodes"],
        "source contains nodes.status as an ordinary literal"
    );
    assert!(catalog.routine_source_stale.contains("read_nodes"));
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(
        tx.lookup_index(
            "vertices",
            "by_status",
            &vec![Value::Text("node one".into())]
        )
        .unwrap()
        .rows
        .len(),
        1
    );
    assert_eq!(
        tx.search("vertices", "text", "one", 10).unwrap().hits.len(),
        1
    );
    drop(tx);
    drop(db);
    let db = Database::open(dir.path(), [34; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("team")).unwrap();
    assert_eq!(tx.scan("vertices").unwrap().rows.len(), 2);
    assert_eq!(
        tx.get("vertices", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["label"]
            .value(),
        &Value::Text("node one".into())
    );
}

#[test]
fn migration_rejects_stale_previews_and_concurrent_catalog_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [35; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    tx.insert("records", row(1, "original")).unwrap();
    tx.commit("schema").unwrap();
    let mut stale = db.begin(&admin).unwrap();
    let plan = migration(
        &stale,
        vec![SchemaChange::RenameColumn {
            table: "records".into(),
            column: "status".into(),
            new_name: "label".into(),
        }],
        false,
    );
    stale.preview_migration(&plan).unwrap();
    let mut concurrent = db.begin(&admin).unwrap();
    concurrent
        .create_table(table("other", StoragePolicy::Durable))
        .unwrap();
    concurrent.commit("concurrent").unwrap();
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .apply_migration(&plan)
            .unwrap_err(),
        Error::Conflict
    );
    stale.apply_migration(&plan).unwrap();
    assert_eq!(stale.commit("stale").unwrap_err(), Error::Conflict);
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Text("original".into())
    );
}

#[test]
fn incompatible_conversions_nullability_and_budget_fail_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [36; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    tx.insert("records", row(1, "original")).unwrap();
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::AlterColumn {
            table: "records".into(),
            column: "status".into(),
            data_type: Some(DataType::Int),
            nullable: None,
            conversion: None,
        }],
        false,
    );
    assert!(matches!(
        tx.apply_migration(&plan),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::AddColumn {
            table: "records".into(),
            column: column("required", DataType::Text),
            default: None,
        }],
        false,
    );
    assert!(matches!(
        tx.apply_migration(&plan),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::AlterColumn {
            table: "records".into(),
            column: "status".into(),
            data_type: Some(DataType::Int),
            nullable: None,
            conversion: Some(Expr::Column("value".into())),
        }],
        false,
    );
    assert!(matches!(
        tx.apply_migration(&plan),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::AlterColumn {
            table: "records".into(),
            column: "status".into(),
            data_type: Some(DataType::Int),
            nullable: None,
            conversion: Some(Expr::Literal(Value::Int(7))),
        }],
        false,
    );
    tx.apply_migration(&plan).unwrap();
    tx.commit("explicit-conversion").unwrap();
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Int(7)
    );
    let db = db.with_limits(Limits {
        transaction_bytes: 1,
        ..Default::default()
    });
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::RenameColumn {
            table: "records".into(),
            column: "status".into(),
            new_name: "label".into(),
        }],
        false,
    );
    assert!(matches!(
        tx.apply_migration(&plan),
        Err(Error::ResourceLimit(_))
    ));
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Int(7)
    );
}

#[test]
fn cascade_revokes_restrictive_policies_instead_of_removing_their_predicates() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [37; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("records", StoragePolicy::Durable))
        .unwrap();
    tx.insert("records", row(1, "private")).unwrap();
    let restricted = AccessPolicy {
        using: Some(equal("status", Value::Text("public".into()))),
        ..policy()
    };
    tx.grant("reader", "team", "records", restricted.clone())
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "reader_role",
        &[],
        "records",
        restricted,
    )))
    .unwrap();
    membership(&mut tx, "team", "role_reader", &["reader_role"]);
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let mut plan = migration(
        &tx,
        vec![SchemaChange::DropColumn {
            table: "records".into(),
            column: "status".into(),
        }],
        false,
    );
    assert!(matches!(
        tx.preview_migration(&plan),
        Err(Error::Validation(_))
    ));
    let mut tx = db.begin(&admin).unwrap();
    plan.cascade = true;
    let preview = tx.preview_migration(&plan).unwrap();
    assert!(
        preview
            .affected
            .contains(&"grant:reader:team:records".into())
    );
    assert!(preview.affected.contains(&"role:team:reader_role".into()));
    tx.apply_migration(&plan).unwrap();
    tx.commit("cascade").unwrap();
    for principal in ["reader", "role_reader"] {
        assert_eq!(
            db.begin(&db.session(principal, "team"))
                .unwrap()
                .get("records", &vec![Value::Int(1)])
                .unwrap_err(),
            Error::Denied
        );
    }
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .scan("records")
            .unwrap()
            .rows
            .len(),
        1
    );
}

#[test]
#[cfg(feature = "simulation")]
fn migration_recovery_reconciles_known_failure_and_unknown_commit() {
    for (fault, committed) in [
        (storage::FaultPoint::BeforeAppend, false),
        (storage::FaultPoint::AfterSync, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path(), [38; 32]).unwrap();
        let admin = db.admin_session("team");
        let mut tx = db.begin(&admin).unwrap();
        tx.create_table(table("records", StoragePolicy::Durable))
            .unwrap();
        tx.insert("records", row(1, "original")).unwrap();
        tx.commit("setup").unwrap();
        let mut tx = db.begin(&admin).unwrap();
        let plan = migration(
            &tx,
            vec![SchemaChange::RenameColumn {
                table: "records".into(),
                column: "status".into(),
                new_name: "label".into(),
            }],
            false,
        );
        tx.apply_migration(&plan).unwrap();
        db.inject_storage_fault(Some(fault)).unwrap();
        let error = tx.commit("migrate").unwrap_err();
        assert_eq!(
            error,
            if committed {
                Error::CommitUnknown
            } else {
                Error::StorageUnavailable
            }
        );
        drop(db);
        let db = Database::open(dir.path(), [38; 32]).unwrap();
        let admin = db.admin_session("team");
        assert_eq!(
            db.lookup_receipt(&admin, "migrate").unwrap().is_some(),
            committed
        );
        let mut tx = db.begin(&admin).unwrap();
        let record = tx.get("records", &vec![Value::Int(1)]).unwrap().unwrap();
        assert_eq!(
            record.fields[if committed { "label" } else { "status" }].value(),
            &Value::Text("original".into())
        );
        assert_eq!(record.fields.len(), 2);
    }
}

#[test]
fn memory_only_rows_survive_live_migration_but_never_recovery_checkpoint_or_backup() {
    let dir = tempfile::tempdir().unwrap();
    let backup_root = tempfile::tempdir().unwrap();
    let backup = backup_root.path().join("backup");
    let db = Database::open(dir.path(), [39; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("volatile", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.create_table(table("durable", StoragePolicy::Durable))
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "reader",
        &[],
        "volatile",
        policy(),
    )))
    .unwrap();
    membership(&mut tx, "team", "reader", &["reader"]);
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("volatile", row(1, "must-never-persist")).unwrap();
    tx.commit("memory-row").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("durable", row(1, "must-persist")).unwrap();
    tx.commit("durable-row").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::RenameColumn {
            table: "volatile".into(),
            column: "status".into(),
            new_name: "label".into(),
        }],
        false,
    );
    tx.apply_migration(&plan).unwrap();
    tx.commit("memory-schema-migration").unwrap();
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .get("volatile", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["label"]
            .value(),
        &Value::Text("must-never-persist".into())
    );
    db.checkpoint(&admin).unwrap();
    db.backup(&admin, &backup).unwrap();
    drop(db);
    for path in [dir.path(), backup.as_path()] {
        let db = Database::open(path, [39; 32]).unwrap();
        let admin = db.admin_session("team");
        let mut tx = db.begin(&admin).unwrap();
        assert!(tx.scan("volatile").unwrap().rows.is_empty());
        assert_eq!(tx.scan("durable").unwrap().rows.len(), 1);
        let catalog = tx.admin_catalog().unwrap();
        assert_eq!(catalog.roles.len(), 1);
        assert_eq!(catalog.memberships.len(), 1);
        assert!(
            catalog
                .tables
                .iter()
                .find(|table| table.name == "volatile")
                .unwrap()
                .columns
                .iter()
                .any(|column| column.name == "label")
        );
    }
}

#[test]
fn migration_checks_rows_in_every_tenant_and_conflicts_with_concurrent_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [40; 32]).unwrap();
    let admin = db.admin_session("team");
    let other = db.admin_session("other");
    let mut tx = db.begin(&admin).unwrap();
    let mut records = table("records", StoragePolicy::Durable);
    records.columns[1].nullable = true;
    tx.create_table(records).unwrap();
    tx.insert("records", row(1, "visible")).unwrap();
    tx.commit("schema-and-team-row").unwrap();
    let mut tx = db.begin(&other).unwrap();
    tx.insert(
        "records",
        BTreeMap::from([("id".into(), Value::Int(1)), ("status".into(), Value::Null)]),
    )
    .unwrap();
    tx.commit("other-row").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::AlterColumn {
            table: "records".into(),
            column: "status".into(),
            data_type: None,
            nullable: Some(false),
            conversion: None,
        }],
        false,
    );
    assert_eq!(tx.preview_migration(&plan).unwrap_err(), Error::Constraint);
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(tx.apply_migration(&plan).unwrap_err(), Error::Constraint);
    assert!(db.begin(&admin).unwrap().admin_catalog().unwrap().tables[0].columns[1].nullable);
    assert_eq!(
        db.begin(&other)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Null
    );
    let mut migrating = db.begin(&admin).unwrap();
    let plan = migration(
        &migrating,
        vec![SchemaChange::RenameColumn {
            table: "records".into(),
            column: "status".into(),
            new_name: "label".into(),
        }],
        false,
    );
    migrating.apply_migration(&plan).unwrap();
    let mut concurrent = db.begin(&other).unwrap();
    concurrent.put("records", row(1, "newer")).unwrap();
    concurrent.commit("concurrent-other-write").unwrap();
    assert_eq!(
        migrating.commit("stale-record-migration").unwrap_err(),
        Error::Conflict
    );
    assert_eq!(
        db.begin(&other)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["status"]
            .value(),
        &Value::Text("newer".into())
    );
}

#[test]
fn memory_only_migration_contents_are_absent_from_wal_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [41; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("volatile", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("volatile", row(1, "never-in-wal")).unwrap();
    tx.commit("memory-row").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let plan = migration(
        &tx,
        vec![SchemaChange::RenameTable {
            table: "volatile".into(),
            new_name: "renamed".into(),
        }],
        false,
    );
    tx.apply_migration(&plan).unwrap();
    tx.commit("memory-rename").unwrap();
    assert_eq!(
        db.begin(&admin)
            .unwrap()
            .scan("renamed")
            .unwrap()
            .rows
            .len(),
        1
    );
    drop(db);
    let db = Database::open(dir.path(), [41; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("team")).unwrap();
    assert!(tx.scan("renamed").unwrap().rows.is_empty());
}

#[test]
fn inherited_export_filters_cannot_borrow_unfiltered_read_grants() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [42; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("source", StoragePolicy::MemoryOnly))
        .unwrap();
    tx.create_table(table("destination", StoragePolicy::Durable))
        .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "unfiltered_read",
        &[],
        "source",
        policy(),
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "filtered_export",
        &[],
        "source",
        AccessPolicy {
            export_volatile: true,
            using: Some(equal("id", Value::Int(1))),
            ..policy()
        },
    )))
    .unwrap();
    tx.change_role(RoleChange::Save(role(
        "team",
        "destination",
        &[],
        "destination",
        AccessPolicy {
            read: true,
            write: true,
            ..Default::default()
        },
    )))
    .unwrap();
    membership(
        &mut tx,
        "team",
        "reader",
        &["unfiltered_read", "filtered_export", "destination"],
    );
    tx.commit("setup").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("source", row(1, "exportable")).unwrap();
    tx.insert("source", row(2, "readable-only")).unwrap();
    tx.commit("memory-rows").unwrap();
    let mut job = db
        .start_copy(&db.session("reader", "team"), "source", "destination", 10)
        .unwrap();
    let progress = job.next_chunk("restricted-export").unwrap();
    assert_eq!(
        progress.copied, 1,
        "export must satisfy one complete read/export grant, including its USING predicate"
    );
    let mut tx = db.begin(&admin).unwrap();
    assert!(
        tx.get("destination", &vec![Value::Int(1)])
            .unwrap()
            .is_some()
    );
    assert!(
        tx.get("destination", &vec![Value::Int(2)])
            .unwrap()
            .is_none()
    );
}

#[test]
fn graph_discovery_reveals_only_readable_endpoint_identities() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("nodes", StoragePolicy::Durable))
        .unwrap();
    let mut edges = Table::new(
        "edges",
        vec![
            column("id", DataType::Int),
            column("src", DataType::Int),
            column("dst", DataType::Int),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    edges.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "nodes".into(),
        to_table: "nodes".into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
    });
    tx.create_table(edges).unwrap();
    for resource in ["nodes", "edges"] {
        tx.grant("reader", "team", resource, policy()).unwrap();
    }
    tx.commit("graph-discovery").unwrap();
    let reader = db.session("reader", "team");
    assert_eq!(db.begin(&reader).unwrap().graph_catalog().unwrap().len(), 1);
    let mut tx = db.begin(&admin).unwrap();
    let mut denied = policy();
    denied.denied_fields.insert("src".into());
    tx.grant("reader", "team", "edges", denied).unwrap();
    tx.commit("hide-edge-identities").unwrap();
    let tx = db.begin(&reader).unwrap();
    assert!(tx.graph_catalog().unwrap().is_empty());
    assert!(tx.admin_catalog().is_err());
    assert_eq!(tx.catalog().unwrap().len(), 2);
}
