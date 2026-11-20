use db_core::*;

fn column(name: &str, nullable: bool) -> Column {
    Column {
        name: name.into(),
        data_type: DataType::Int,
        nullable,
    }
}
fn table(name: &str, columns: &[(&str, bool)]) -> Table {
    Table::new(
        name,
        columns.iter().map(|(n, null)| column(n, *null)).collect(),
        vec!["id".into()],
        StoragePolicy::Durable,
    )
}
fn row(values: &[(&str, Option<i64>)]) -> Row {
    values
        .iter()
        .map(|(k, v)| ((*k).into(), v.map_or(Value::Null, Value::Int)))
        .collect()
}
fn reference(column: &str, parent: &str, on_delete: ReferentialAction) -> ForeignKey {
    ForeignKey {
        columns: vec![column.into()],
        parent_table: parent.into(),
        parent_columns: vec!["id".into()],
        on_delete,
    }
}
fn edge(from: &str, to: &str, on_delete: ReferentialAction) -> EdgeType {
    EdgeType {
        from_table: from.into(),
        to_table: to.into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
        on_delete,
    }
}
fn count(tx: &mut Transaction, name: &str) -> usize {
    tx.scan(name).unwrap().rows.len()
}
fn migrate(tx: &mut Transaction, change: SchemaChange) -> Result<MigrationPreview> {
    let catalog = tx.admin_catalog()?;
    tx.apply_migration(&SchemaMigration {
        catalog_epoch: catalog.catalog_epoch,
        security_epoch: catalog.security_epoch,
        changes: vec![change],
        cascade: false,
    })
}
/// people <- notes (cascade) <- tags (cascade); people <- pets (set null);
/// people <- badges (restrict); follows: people -> people edge (cascade).
fn fixture() -> (tempfile::TempDir, Database, Session) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [31; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("people", &[("id", false)])).unwrap();
    let mut notes = table("notes", &[("id", false), ("owner", false)]);
    notes
        .foreign_keys
        .push(reference("owner", "people", ReferentialAction::Cascade));
    tx.create_table(notes).unwrap();
    let mut tags = table("tags", &[("id", false), ("note", false)]);
    tags.foreign_keys
        .push(reference("note", "notes", ReferentialAction::Cascade));
    tx.create_table(tags).unwrap();
    let mut pets = table("pets", &[("id", false), ("owner", true)]);
    pets.foreign_keys
        .push(reference("owner", "people", ReferentialAction::SetNull));
    tx.create_table(pets).unwrap();
    let mut badges = table("badges", &[("id", false), ("owner", false)]);
    badges
        .foreign_keys
        .push(reference("owner", "people", ReferentialAction::Restrict));
    tx.create_table(badges).unwrap();
    let mut follows = table("follows", &[("id", false), ("src", false), ("dst", false)]);
    follows.edge = Some(edge("people", "people", ReferentialAction::Cascade));
    tx.create_table(follows).unwrap();
    for id in [1, 2] {
        tx.insert("people", row(&[("id", Some(id))])).unwrap();
    }
    for (id, owner) in [(1, 1), (2, 1), (3, 2)] {
        tx.insert("notes", row(&[("id", Some(id)), ("owner", Some(owner))]))
            .unwrap();
        tx.insert("tags", row(&[("id", Some(id)), ("note", Some(id))]))
            .unwrap();
        tx.insert("pets", row(&[("id", Some(id)), ("owner", Some(owner))]))
            .unwrap();
    }
    for (id, src, dst) in [(1, 1, 2), (2, 2, 1), (3, 2, 2)] {
        tx.insert(
            "follows",
            row(&[("id", Some(id)), ("src", Some(src)), ("dst", Some(dst))]),
        )
        .unwrap();
    }
    tx.commit("setup").unwrap();
    (dir, db, admin)
}

#[test]
fn delete_cascades_through_dependents_and_edges_and_nulls_optional_references() {
    let (_dir, db, admin) = fixture();
    let mut tx = db.begin(&admin).unwrap();
    assert!(tx.delete("people", &vec![Value::Int(1)]).unwrap());
    assert_eq!(count(&mut tx, "notes"), 1);
    assert_eq!(count(&mut tx, "tags"), 1);
    assert_eq!(count(&mut tx, "follows"), 1);
    let pets = tx.scan("pets").unwrap().rows;
    assert_eq!(pets.len(), 3);
    assert_eq!(
        pets.iter()
            .filter(|r| r.values()["owner"] == Value::Null)
            .count(),
        2
    );
    // Adjacency follows the canonical rows: person 2 no longer reaches person 1.
    let reached = tx
        .traverse("follows", &vec![Value::Int(2)], 1, false)
        .unwrap();
    assert!(reached.rows.is_empty());
    tx.commit("cascade").unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn restrict_reference_still_blocks_the_delete_and_leaves_every_row() {
    let (_dir, db, admin) = fixture();
    let mut tx = db.begin(&admin).unwrap();
    tx.insert("badges", row(&[("id", Some(1)), ("owner", Some(1))]))
        .unwrap();
    assert!(matches!(
        tx.delete("people", &vec![Value::Int(1)]),
        Err(Error::Constraint)
    ));
    tx.rollback().unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(count(&mut tx, "people"), 2);
    assert_eq!(count(&mut tx, "notes"), 3);
    assert_eq!(count(&mut tx, "follows"), 3);
    assert!(
        tx.scan("pets")
            .unwrap()
            .rows
            .iter()
            .all(|r| r.values()["owner"] != Value::Null)
    );
}

#[test]
fn cascade_never_removes_or_skips_rows_the_session_may_not_delete() {
    let (_dir, db, admin) = fixture();
    let mut tx = db.begin(&admin).unwrap();
    let all = AccessPolicy {
        read: true,
        write: true,
        constraint_probe: true,
        ..Default::default()
    };
    for name in ["people", "tags", "pets", "badges", "follows"] {
        tx.grant("writer", "t", name, all.clone()).unwrap();
    }
    tx.grant(
        "writer",
        "t",
        "notes",
        AccessPolicy {
            using: Some(Expr::eq(Expr::column("id"), Expr::Literal(Value::Int(1)))),
            ..all
        },
    )
    .unwrap();
    tx.commit("grants").unwrap();
    let mut tx = db.begin(&db.session("writer", "t")).unwrap();
    // Note 2 belongs to person 1 but is outside the writer's row policy.
    assert!(tx.delete("people", &vec![Value::Int(1)]).is_err());
    tx.rollback().unwrap();
    let mut tx = db.begin(&admin).unwrap();
    assert_eq!(count(&mut tx, "people"), 2);
    assert_eq!(count(&mut tx, "notes"), 3);
    assert_eq!(count(&mut tx, "tags"), 3);
}

#[test]
fn cyclic_cascades_terminate() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [32; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table("nodes", &[("id", false), ("next", true)]))
        .unwrap();
    let mut rules = tx.admin_catalog().unwrap().tables[0].clone();
    rules
        .foreign_keys
        .push(reference("next", "nodes", ReferentialAction::Cascade));
    migrate(
        &mut tx,
        SchemaChange::Constraints {
            table: "nodes".into(),
            primary_key: rules.primary_key,
            unique: rules.unique,
            foreign_keys: rules.foreign_keys,
            checks: rules.checks,
        },
    )
    .unwrap();
    for id in [1, 2, 3] {
        tx.insert("nodes", row(&[("id", Some(id)), ("next", None)]))
            .unwrap();
    }
    for (id, next) in [(1, 2), (2, 3), (3, 1)] {
        tx.put("nodes", row(&[("id", Some(id)), ("next", Some(next))]))
            .unwrap();
    }
    assert!(tx.delete("nodes", &vec![Value::Int(1)]).unwrap());
    assert_eq!(count(&mut tx, "nodes"), 0);
}

#[test]
fn set_null_needs_nullable_columns_and_edges_cannot_be_nulled() {
    let (_dir, db, admin) = fixture();
    let mut tx = db.begin(&admin).unwrap();
    let mut strict = table("strict", &[("id", false), ("owner", false)]);
    strict
        .foreign_keys
        .push(reference("owner", "people", ReferentialAction::SetNull));
    assert!(matches!(tx.create_table(strict), Err(Error::Validation(_))));
    tx.rollback().unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let mut links = table("links", &[("id", false), ("src", false), ("dst", false)]);
    links.edge = Some(edge("people", "people", ReferentialAction::SetNull));
    assert!(matches!(tx.create_table(links), Err(Error::Validation(_))));
}

#[test]
fn edge_endpoints_can_be_set_replaced_and_removed_on_an_existing_collection() {
    let (_dir, db, admin) = fixture();
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(table(
        "links",
        &[("id", false), ("src", false), ("dst", false)],
    ))
    .unwrap();
    tx.insert(
        "links",
        row(&[("id", Some(1)), ("src", Some(1)), ("dst", Some(9))]),
    )
    .unwrap();
    tx.commit("plain").unwrap();
    let change = |edge| SchemaChange::Edge {
        table: "links".into(),
        edge,
    };

    // Row 1 points at person 9, which does not exist: the definition is refused whole.
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        migrate(
            &mut tx,
            change(Some(edge("people", "people", ReferentialAction::Restrict)))
        ),
        Err(Error::Constraint)
    ));
    tx.rollback().unwrap();

    let mut tx = db.begin(&admin).unwrap();
    assert!(
        tx.traverse("links", &vec![Value::Int(1)], 1, false)
            .is_err()
    );
    tx.put(
        "links",
        row(&[("id", Some(1)), ("src", Some(1)), ("dst", Some(2))]),
    )
    .unwrap();
    migrate(
        &mut tx,
        change(Some(edge("people", "people", ReferentialAction::Restrict))),
    )
    .unwrap();
    assert_eq!(
        tx.traverse("links", &vec![Value::Int(1)], 1, false)
            .unwrap()
            .rows
            .len(),
        1
    );
    tx.commit("edge").unwrap();
    // Endpoints are enforced from now on.
    let mut tx = db.begin(&admin).unwrap();
    assert!(matches!(
        tx.insert(
            "links",
            row(&[("id", Some(2)), ("src", Some(1)), ("dst", Some(9))])
        ),
        Err(Error::Constraint)
    ));
    tx.rollback().unwrap();
    db.check_integrity().unwrap();

    // Replace: the edge now ends at note 2, and deleting that note removes the edge row.
    let mut tx = db.begin(&admin).unwrap();
    migrate(
        &mut tx,
        change(Some(edge("people", "notes", ReferentialAction::Cascade))),
    )
    .unwrap();
    assert!(tx.delete("notes", &vec![Value::Int(2)]).unwrap());
    assert_eq!(count(&mut tx, "links"), 0);
    tx.rollback().unwrap();

    let mut tx = db.begin(&admin).unwrap();
    migrate(&mut tx, change(None)).unwrap();
    assert_eq!(count(&mut tx, "links"), 1);
    assert!(
        tx.traverse("links", &vec![Value::Int(1)], 1, false)
            .is_err()
    );
    tx.commit("plain again").unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn a_long_cascade_chain_is_bounded_by_work_not_by_call_depth() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [33; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    let mut nodes = table("nodes", &[("id", false), ("next", true)]);
    nodes.unique.push(vec!["id".into()]);
    tx.create_table(nodes).unwrap();
    let rules = tx.admin_catalog().unwrap().tables[0].clone();
    migrate(
        &mut tx,
        SchemaChange::Constraints {
            table: "nodes".into(),
            primary_key: rules.primary_key,
            unique: rules.unique,
            foreign_keys: vec![reference("next", "nodes", ReferentialAction::Cascade)],
            checks: rules.checks,
        },
    )
    .unwrap();
    // Each node references the one before it; far deeper than the routine frame limit.
    let length = 300;
    assert!(length > Limits::default().routine_frames as i64);
    tx.insert("nodes", row(&[("id", Some(0)), ("next", None)]))
        .unwrap();
    for id in 1..length {
        tx.insert("nodes", row(&[("id", Some(id)), ("next", Some(id - 1))]))
            .unwrap();
    }
    assert!(tx.delete("nodes", &vec![Value::Int(0)]).unwrap());
    assert_eq!(count(&mut tx, "nodes"), 0);
}
