use db_core::*;
use db_sql::execute;
use std::collections::{BTreeMap, BTreeSet};

fn eq(field: &str, value: Value) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column(field.into())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Literal(value)),
    }
}
fn input(field: &str, value: Value) -> LabeledRow {
    LabeledRow::input(BTreeMap::from([(field.into(), value)]))
}
fn fixture() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [51; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("team")).unwrap();
    execute(&mut tx,"CREATE TABLE nodes (id BIGINT PRIMARY KEY, visible BOOLEAN NOT NULL, title TEXT NOT NULL, secret TEXT NOT NULL, attrs JSON NOT NULL)",&[]).unwrap();
    execute(&mut tx,"CREATE EDGE TYPE links (id BIGINT PRIMARY KEY, source BIGINT NOT NULL, target BIGINT NOT NULL) FROM nodes(source) TO nodes(target)",&[]).unwrap();
    tx.create_search_index("nodes", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    for (id, visible, title) in [
        (1, true, "cotton one"),
        (2, true, "cotton two"),
        (3, false, "cotton hidden"),
    ] {
        execute(
            &mut tx,
            "INSERT INTO nodes VALUES ($1,$2,$3,$4,$5)",
            &[
                Value::Int(id),
                Value::Bool(visible),
                Value::Text(title.into()),
                Value::Text("classified".into()),
                Value::Json(serde_json::json!({"public":"open","secret":"classified"})),
            ],
        )
        .unwrap();
    }
    execute(&mut tx, "INSERT INTO links VALUES (1,1,2), (2,1,3)", &[]).unwrap();
    tx.register_routine(Routine {
        name: "first_title".into(),
        params: vec![],
        param_types: vec![],
        return_type: Some(DataType::Text),
        read_only: true,
        body: vec![Instruction::ForEach {
            table: "nodes".into(),
            binding: "n".into(),
            body: vec![Instruction::Return(Expr::Column("n.title".into()))],
        }],
    })
    .unwrap();
    tx.register_routine(Routine {
        name: "guard_node".into(),
        params: vec![],
        param_types: vec![],
        return_type: None,
        read_only: true,
        body: vec![Instruction::If {
            condition: eq("NEW.title", Value::Text("forbidden".into())),
            then_body: vec![Instruction::Raise],
            else_body: vec![],
        }],
    })
    .unwrap();
    tx.register_trigger(Trigger {
        name: "guard_title".into(),
        table: "nodes".into(),
        event: TriggerEvent::Update,
        timing: TriggerTiming::Before,
        order: 0,
        routine: "guard_node".into(),
    })
    .unwrap();
    let nodes = AccessPolicy {
        read: true,
        write: true,
        constraint_probe: true,
        using: Some(eq("visible", Value::Bool(true))),
        check: Some(eq("visible", Value::Bool(true))),
        denied_fields: BTreeSet::from(["secret".into()]),
        denied_paths: BTreeMap::from([("attrs".into(), vec!["$.secret".into()])]),
        ..Default::default()
    };
    let read = AccessPolicy {
        read: true,
        ..Default::default()
    };
    tx.change_role(RoleChange::Save(Role {
        tenant: "team".into(),
        name: "data".into(),
        parents: BTreeSet::new(),
        grants: BTreeMap::from([("nodes".into(), nodes), ("links".into(), read.clone())]),
    }))
    .unwrap();
    tx.change_role(RoleChange::Save(Role {
        tenant: "team".into(),
        name: "application".into(),
        parents: BTreeSet::from(["data".into()]),
        grants: BTreeMap::from([
            ("@routine:first_title".into(), read.clone()),
            ("@routine:guard_node".into(), read),
        ]),
    }))
    .unwrap();
    tx.change_role(RoleChange::Membership(Membership {
        tenant: "team".into(),
        principal: "member".into(),
        roles: BTreeSet::from(["application".into()]),
    }))
    .unwrap();
    tx.commit("fixture").unwrap();
    (directory, db)
}

#[test]
fn inherited_read_policy_is_shared_by_sql_kv_json_graph_search_and_routines() {
    let (_directory, db) = fixture();
    let member = db.session("member", "team");
    let mut sql = db.begin(&member).unwrap();
    assert_eq!(
        execute(&mut sql, "SELECT id FROM nodes ORDER BY id", &[])
            .unwrap()
            .rows,
        vec![vec![Value::Int(1)], vec![Value::Int(2)]]
    );
    let mut native = db.begin(&member).unwrap();
    let rows = native.range("nodes", None, None, 10).unwrap().rows;
    assert_eq!(
        rows.iter()
            .map(|row| row.fields["id"].value().clone())
            .collect::<Vec<_>>(),
        vec![Value::Int(1), Value::Int(2)]
    );
    assert!(native.get("nodes", &vec![Value::Int(3)]).unwrap().is_none());
    for row in rows {
        assert!(!row.fields.contains_key("secret"));
        let Value::Json(document) = row.fields["attrs"].value() else {
            panic!("JSON field required")
        };
        assert_eq!(
            json_path(document, "$.public").unwrap(),
            Some(&serde_json::json!("open"))
        );
        assert!(json_path(document, "$.secret").unwrap().is_none());
    }
    for query in [
        "SELECT secret FROM nodes",
        "SELECT JSON_VALUE(attrs, '$.secret') FROM nodes",
    ] {
        assert_eq!(
            execute(&mut db.begin(&member).unwrap(), query, &[]).unwrap_err(),
            Error::Denied
        );
    }
    let view = native
        .graph_explore("links", &vec![Value::Int(1)], 1, false)
        .unwrap();
    assert_eq!(
        view.nodes
            .iter()
            .map(|node| node.key.clone())
            .collect::<Vec<_>>(),
        vec![vec![Value::Int(1)], vec![Value::Int(2)]]
    );
    assert_eq!(view.edges.len(), 1);
    assert!(
        view.nodes
            .iter()
            .all(|node| !node.row.contains_key("secret"))
    );
    assert_eq!(
        execute(
            &mut sql,
            "SELECT id FROM nodes WHERE GRAPH_EXISTS('links', 1, id, 1) ORDER BY id",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Value::Int(2)]]
    );
    let hits = native.search("nodes", "text", "cotton", 10).unwrap().hits;
    assert_eq!(
        hits.iter()
            .map(|hit| match hit.key.as_slice() {
                [Value::Int(id)] => *id,
                _ => panic!("integer primary key required"),
            })
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([1, 2])
    );
    assert!(
        hits.iter()
            .all(|hit| !hit.row.fields.contains_key("secret"))
    );
    assert_eq!(
        execute(
            &mut sql,
            "SELECT id FROM nodes WHERE SEARCH_MATCH('nodes', 'text', id, 'cotton') ORDER BY id",
            &[]
        )
        .unwrap()
        .rows,
        vec![vec![Value::Int(1)], vec![Value::Int(2)]]
    );
    assert_eq!(
        native.call("first_title", &[]).unwrap().value(),
        &Value::Text("cotton one".into())
    );
    assert_eq!(
        execute(&mut sql, "CALL first_title()", &[]).unwrap().rows,
        vec![vec![Value::Text("cotton one".into())]]
    );
    let other = db.session("member", "other");
    assert_eq!(
        execute(&mut db.begin(&other).unwrap(), "SELECT id FROM nodes", &[]).unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&other)
            .unwrap()
            .get("nodes", &vec![Value::Int(1)])
            .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn inherited_write_checks_hidden_paths_and_triggers_apply_to_mixed_atomic_statements() {
    let (_directory, db) = fixture();
    let member = db.session("member", "team");
    for sql in [
        "UPDATE nodes SET visible = false WHERE id = 1",
        "UPDATE nodes SET secret = 'leaked' WHERE id = 1",
    ] {
        assert_eq!(
            execute(&mut db.begin(&member).unwrap(), sql, &[]).unwrap_err(),
            Error::Denied
        );
    }
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .patch_labeled(
                "nodes",
                &vec![Value::Int(1)],
                input("visible", Value::Bool(false))
            )
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .patch_json(
                "nodes",
                &vec![Value::Int(1)],
                "attrs",
                "$.secret",
                Some(Datum::input(Value::Json(serde_json::json!("leaked"))))
            )
            .unwrap_err(),
        Error::Denied
    );
    for native in [true, false] {
        let mut tx = db.begin(&member).unwrap();
        let rejected = if native {
            tx.patch_labeled(
                "nodes",
                &vec![Value::Int(1)],
                input("title", Value::Text("forbidden".into())),
            )
        } else {
            execute(
                &mut tx,
                "UPDATE nodes SET title = 'forbidden' WHERE id = 1",
                &[],
            )
            .map(|_| ())
        };
        assert_eq!(
            rejected.unwrap_err(),
            Error::Validation("routine rejected statement".into())
        );
    }
    let mut tx = db.begin(&member).unwrap();
    let savepoint = tx.savepoint();
    let rejected: Result<()> = tx.statement(|tx| {
        execute(
            tx,
            "UPDATE nodes SET title = 'intermediate' WHERE id = 1",
            &[],
        )?;
        tx.patch_labeled(
            "nodes",
            &vec![Value::Int(1)],
            input("visible", Value::Bool(false)),
        )
    });
    assert_eq!(rejected.unwrap_err(), Error::Denied);
    tx.rollback_to(savepoint).unwrap();
    assert_eq!(
        tx.get("nodes", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .fields["title"]
            .value(),
        &Value::Text("cotton one".into())
    );
    tx.statement(|tx| {
        execute(tx, "UPDATE nodes SET title = 'updated' WHERE id = 1", &[])?;
        tx.patch_json(
            "nodes",
            &vec![Value::Int(1)],
            "attrs",
            "$.public",
            Some(Datum::input(Value::Json(serde_json::json!("changed")))),
        )
    })
    .unwrap();
    tx.commit("mixed-native-sql-batch").unwrap();
    let mut tx = db.begin(&db.admin_session("team")).unwrap();
    let record = tx.get("nodes", &vec![Value::Int(1)]).unwrap().unwrap();
    assert_eq!(
        record.fields["title"].value(),
        &Value::Text("updated".into())
    );
    assert_eq!(
        record.fields["secret"].value(),
        &Value::Text("classified".into())
    );
    assert_eq!(
        record.fields["attrs"].value(),
        &Value::Json(serde_json::json!({"public":"changed","secret":"classified"}))
    );
}

#[test]
fn direct_routine_denial_and_membership_revocation_cross_all_adapter_boundaries() {
    let (_directory, db) = fixture();
    let admin = db.admin_session("team");
    let member = db.session("member", "team");
    let mut tx = db.begin(&admin).unwrap();
    tx.grant(
        "member",
        "team",
        "@routine:guard_node",
        AccessPolicy::default(),
    )
    .unwrap();
    tx.commit("direct-trigger-deny").unwrap();
    assert_eq!(
        execute(
            &mut db.begin(&member).unwrap(),
            "UPDATE nodes SET title = 'updated' WHERE id = 1",
            &[]
        )
        .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .patch_labeled(
                "nodes",
                &vec![Value::Int(1)],
                input("title", Value::Text("updated".into()))
            )
            .unwrap_err(),
        Error::Denied
    );
    let mut sql_snapshot = db.begin(&member).unwrap();
    let mut native_snapshot = db.begin(&member).unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.change_role(RoleChange::Membership(Membership {
        tenant: "team".into(),
        principal: "member".into(),
        roles: BTreeSet::new(),
    }))
    .unwrap();
    tx.commit("revoke-role-membership").unwrap();
    assert_eq!(
        execute(&mut sql_snapshot, "SELECT id FROM nodes", &[]).unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        native_snapshot
            .get("nodes", &vec![Value::Int(1)])
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .range("nodes", None, None, 10)
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .graph_explore("links", &vec![Value::Int(1)], 1, false)
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .search("nodes", "text", "cotton", 10)
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .call("first_title", &[])
            .unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        execute(&mut db.begin(&member).unwrap(), "CALL first_title()", &[]).unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&member)
            .unwrap()
            .patch_json(
                "nodes",
                &vec![Value::Int(1)],
                "attrs",
                "$.public",
                Some(Datum::input(Value::Json(serde_json::json!("changed"))))
            )
            .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn native_routine_edits_preserve_authored_source_and_require_revalidation() {
    let db = Database::memory().unwrap();
    let session = db.admin_session("team");
    let mut tx = db.begin(&session).unwrap();
    let source =
        "CREATE FUNCTION answer() RETURNS INTEGER LANGUAGE CORE_SQL AS 'BEGIN RETURN 1; END'";
    db_sql::execute(&mut tx, source, &[]).unwrap();
    tx.commit("source-initial").unwrap();
    let mut tx = db.begin(&session).unwrap();
    let mut definition = tx
        .admin_catalog()
        .unwrap()
        .routines
        .into_iter()
        .find(|r| r.name == "answer")
        .unwrap();
    definition.body = vec![Instruction::Return(Expr::Literal(Value::Int(2)))];
    tx.register_routine(definition).unwrap();
    let catalog = tx.admin_catalog().unwrap();
    assert_eq!(catalog.routine_sources["answer"], source);
    assert!(catalog.routine_source_stale.contains("answer"));
    assert_eq!(tx.call("answer", &[]).unwrap().value(), &Value::Int(2));
    tx.commit("native-edit-preserves-source").unwrap();
    let replacement =
        "CREATE FUNCTION answer() RETURNS INTEGER LANGUAGE CORE_SQL AS 'BEGIN RETURN 3; END'";
    let mut tx = db.begin(&session).unwrap();
    db_sql::execute(&mut tx, replacement, &[]).unwrap();
    let catalog = tx.admin_catalog().unwrap();
    assert_eq!(catalog.routine_sources["answer"], replacement);
    assert!(!catalog.routine_source_stale.contains("answer"));
    assert_eq!(tx.call("answer", &[]).unwrap().value(), &Value::Int(3));
}
