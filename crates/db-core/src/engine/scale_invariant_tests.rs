//! Writes and scans must not cost work proportional to unrelated data, and the shortcuts that
//! make that true must keep every constraint, fence, total and authorization check.
use super::*;

fn column(name: &str, data_type: DataType, nullable: bool) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable,
    }
}
fn text(value: &str) -> Value {
    Value::Text(value.into())
}
fn user(id: i64, email: Option<&str>) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("email".into(), email.map_or(Value::Null, text)),
    ])
}
fn login(id: i64, email: &str) -> Row {
    Row::from([("id".into(), Value::Int(id)), ("email".into(), text(email))])
}
fn follow(id: i64, src: i64, dst: i64) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("src".into(), Value::Int(src)),
        ("dst".into(), Value::Int(dst)),
    ])
}

/// `users` has an alternate key, `logins` references that alternate key, `follows` is a graph
/// edge between users.
fn schema(db: &Database) {
    let mut tx = db.begin(&db.admin_session("a")).unwrap();
    let mut users = Table::new(
        "users",
        vec![
            column("id", DataType::Int, false),
            column("email", DataType::Text, true),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    users.unique.push(vec!["email".into()]);
    tx.create_table(users).unwrap();
    let mut logins = Table::new(
        "logins",
        vec![
            column("id", DataType::Int, false),
            column("email", DataType::Text, false),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    logins.foreign_keys.push(ForeignKey {
        columns: vec!["email".into()],
        parent_table: "users".into(),
        parent_columns: vec!["email".into()],
        on_delete: Default::default(),
    });
    tx.create_table(logins).unwrap();
    let mut follows = Table::new(
        "follows",
        vec![
            column("id", DataType::Int, false),
            column("src", DataType::Int, false),
            column("dst", DataType::Int, false),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    follows.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "users".into(),
        to_table: "users".into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
    });
    tx.create_table(follows).unwrap();
    tx.commit("schema").unwrap();
}

fn assert_derived_state_is_canonical(db: &Database) {
    db.check_integrity().unwrap();
    let inner = db.inner.lock().unwrap();
    assert_eq!(inner.state.access, build_access(&inner.state).unwrap());
    assert_eq!(inner.state.totals, build_totals(&inner.state).unwrap());
}

#[test]
fn constrained_writes_probe_one_row_and_still_reject_every_violation() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    schema(&db);
    let a = db.admin_session("a");
    let b = db.admin_session("b");

    {
        // 600 rows into three constrained tables inside a budget that whole-table revalidation
        // (one charge per existing row, per written row) would exceed several times over.
        let mut load = db.begin(&a).unwrap();
        load.work = 10_000_000 - 20_000;
        for id in 0..200 {
            let email = format!("u{id}@example.com");
            load.insert("users", user(id, Some(&email))).unwrap();
            load.insert("logins", login(id, &email)).unwrap();
            load.insert("follows", follow(id, id, id / 2)).unwrap();
        }
        load.commit("load").unwrap();

        let rejected = |session: &Session, table: &str, row: Row| {
            let mut tx = db.begin(session).unwrap();
            let result = tx.insert(table, row);
            assert_eq!(result, Err(Error::Constraint), "{table}");
        };
        rejected(&a, "users", user(900, Some("u7@example.com")));
        rejected(&a, "logins", login(900, "nobody@example.com"));
        rejected(&a, "follows", follow(900, 0, 9_999));
        rejected(&a, "follows", follow(900, 9_999, 0));

        // Alternate keys are per tenant, NULL never collides, and a row may keep its own key.
        let mut tx = db.begin(&b).unwrap();
        tx.insert("users", user(1, Some("u7@example.com"))).unwrap();
        tx.commit("other-tenant").unwrap();
        rejected(&b, "logins", login(1, "u8@example.com"));
        let mut tx = db.begin(&a).unwrap();
        tx.insert("users", user(901, None)).unwrap();
        tx.insert("users", user(902, None)).unwrap();
        tx.put("users", user(7, Some("u7@example.com"))).unwrap();
        assert_eq!(
            tx.put("users", user(8, Some("u7@example.com"))),
            Err(Error::Constraint)
        );
        let mut tx = db.begin(&a).unwrap();
        tx.insert("users", user(903, Some("new@example.com")))
            .unwrap();
        assert_eq!(
            tx.insert("users", user(904, Some("new@example.com"))),
            Err(Error::Constraint),
            "a duplicate staged in the same transaction"
        );

        // A key moved by an update is free again.
        let mut tx = db.begin(&a).unwrap();
        tx.insert("users", user(905, Some("spare@example.com")))
            .unwrap();
        tx.commit("spare").unwrap();
        let mut tx = db.begin(&a).unwrap();
        tx.put("users", user(905, Some("spare2@example.com")))
            .unwrap();
        tx.insert("users", user(906, Some("spare@example.com")))
            .unwrap();
        tx.commit("reuse").unwrap();

        // Two transactions that each see the key free must not both commit it.
        let mut first = db.begin(&a).unwrap();
        let mut second = db.begin(&a).unwrap();
        first
            .insert("users", user(910, Some("race@example.com")))
            .unwrap();
        second
            .insert("users", user(911, Some("race@example.com")))
            .unwrap();
        first.commit("race-1").unwrap();
        assert_eq!(second.commit("race-2"), Err(Error::Conflict));
    }
    assert_derived_state_is_canonical(&db);
    drop(db);
    let reopened = Database::open(directory.path(), [7; 32]).unwrap();
    assert_derived_state_is_canonical(&reopened);
    let mut tx = reopened.begin(&reopened.admin_session("a")).unwrap();
    assert_eq!(
        tx.insert("users", user(950, Some("race@example.com"))),
        Err(Error::Constraint),
        "alternate-key entries are rebuilt on open"
    );
}

#[test]
fn a_referenced_alternate_key_cannot_be_updated_away_from_its_children() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    schema(&db);
    let a = db.admin_session("a");
    let mut tx = db.begin(&a).unwrap();
    tx.insert("users", user(1, Some("held@example.com")))
        .unwrap();
    tx.insert("users", user(2, Some("free@example.com")))
        .unwrap();
    tx.insert("logins", login(1, "held@example.com")).unwrap();
    tx.commit("rows").unwrap();
    for moved in [Some("moved@example.com"), None] {
        let mut tx = db.begin(&a).unwrap();
        assert_eq!(tx.put("users", user(1, moved)), Err(Error::Constraint));
    }
    // Unreferenced keys, unchanged keys, and another tenant's rows are not restricted.
    let mut tx = db.begin(&a).unwrap();
    tx.put("users", user(1, Some("held@example.com"))).unwrap();
    tx.put("users", user(2, Some("renamed@example.com")))
        .unwrap();
    tx.commit("allowed").unwrap();
    let b = db.admin_session("b");
    let mut tx = db.begin(&b).unwrap();
    tx.insert("users", user(1, Some("held@example.com")))
        .unwrap();
    tx.put("users", user(1, Some("other@example.com"))).unwrap();
    tx.commit("other-tenant").unwrap();
    // Once the child is gone the key may move.
    let mut tx = db.begin(&a).unwrap();
    assert!(tx.delete("logins", &vec![Value::Int(1)]).unwrap());
    tx.put("users", user(1, Some("moved@example.com"))).unwrap();
    tx.commit("released").unwrap();
    assert_derived_state_is_canonical(&db);
}

#[test]
fn an_alternate_key_added_in_the_same_transaction_is_enforced_before_commit() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("a");
    let mut tx = db.begin(&session).unwrap();
    let mut users = Table::new(
        "users",
        vec![
            column("id", DataType::Int, false),
            column("email", DataType::Text, true),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    users.unique.push(vec!["email".into()]);
    tx.create_table(users).unwrap();
    tx.insert("users", user(1, Some("x@example.com"))).unwrap();
    assert_eq!(
        tx.insert("users", user(2, Some("x@example.com"))),
        Err(Error::Constraint)
    );
}

#[test]
fn scans_see_exactly_one_table_and_tenant_and_totals_follow_every_write_path() {
    let db = Database::memory().unwrap();
    let a = db.admin_session("a");
    let b = db.admin_session("b");
    let mut tx = db.begin(&a).unwrap();
    for name in ["left", "right"] {
        tx.create_table(Table::new(
            name,
            vec![
                column("id", DataType::Int, false),
                column("email", DataType::Text, true),
            ],
            vec!["id".into()],
            StoragePolicy::MemoryOnly,
        ))
        .unwrap();
    }
    tx.commit("schema").unwrap();
    for (session, table, ids) in [
        (&a, "left", 0..40),
        (&a, "right", 100..130),
        (&b, "left", 200..220),
    ] {
        let mut tx = db.begin(session).unwrap();
        for id in ids {
            tx.insert(table, user(id, Some("payload"))).unwrap();
        }
        tx.commit(format!("load-{table}-{}", session.tenant))
            .unwrap();
    }
    let ids = |session: &Session, table: &str| {
        let mut tx = db.begin(session).unwrap();
        let relation = tx.scan(table).unwrap();
        relation
            .rows
            .iter()
            .map(|row| row.values()["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&a, "left"), (0..40).map(Value::Int).collect::<Vec<_>>());
    assert_eq!(
        ids(&a, "right"),
        (100..130).map(Value::Int).collect::<Vec<_>>()
    );
    assert_eq!(
        ids(&b, "left"),
        (200..220).map(Value::Int).collect::<Vec<_>>()
    );
    assert!(ids(&b, "right").is_empty());

    // Staged, rolled back, deleted, expiring and expired rows all keep the totals canonical.
    let mut tx = db.begin(&a).unwrap();
    let point = tx.savepoint();
    tx.put("left", user(0, Some("a much longer payload than before")))
        .unwrap();
    tx.insert("left", user(41, None)).unwrap();
    assert_eq!(tx.working.totals, build_totals(&tx.working).unwrap());
    tx.rollback_to(point).unwrap();
    assert_eq!(tx.working.totals, build_totals(&tx.working).unwrap());
    assert!(tx.delete("left", &vec![Value::Int(1)]).unwrap());
    tx.put("left", user(2, None)).unwrap();
    tx.expire("left", &vec![Value::Int(3)], Some(60_000))
        .unwrap();
    tx.expire("left", &vec![Value::Int(4)], Some(1)).unwrap();
    assert_eq!(tx.working.totals, build_totals(&tx.working).unwrap());
    tx.commit("mixed").unwrap();
    assert_derived_state_is_canonical(&db);
    assert_eq!(db.inner.lock().unwrap().state.totals.expiring.len(), 2);

    std::thread::sleep(Duration::from_millis(5));
    let mut tx = db.begin(&a).unwrap();
    assert!(tx.get("left", &vec![Value::Int(4)]).unwrap().is_none());
    assert!(tx.get("left", &vec![Value::Int(3)]).unwrap().is_some());
    drop(tx);
    assert_derived_state_is_canonical(&db);
    let inner = db.inner.lock().unwrap();
    assert_eq!(inner.state.totals.expiring.len(), 1);
    assert_eq!(
        inner.next_expiry,
        inner.state.totals.expiring.get_min().map(|entry| entry.0)
    );
}

#[test]
fn a_statement_reading_rows_is_denied_once_its_grant_is_revoked() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("a");
    let grant = |read: bool, id: &str| {
        let mut tx = db.begin(&admin).unwrap();
        tx.grant(
            "client",
            "a",
            "left",
            AccessPolicy {
                read,
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit(id).unwrap();
    };
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "left",
        vec![
            column("id", DataType::Int, false),
            column("email", DataType::Text, true),
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    for id in 0..8 {
        tx.insert("left", user(id, None)).unwrap();
    }
    tx.commit("rows").unwrap();
    grant(true, "grant");

    let client = db.session("client", "a");
    let mut tx = db.begin(&client).unwrap();
    let result = tx.statement(|tx| {
        assert_eq!(tx.scan("left")?.rows.len(), 8);
        grant(false, "revoke");
        tx.scan("left").map(|relation| relation.rows.len())
    });
    assert_eq!(result, Err(Error::Denied));
    assert!(matches!(
        db.begin(&client).unwrap().scan("left"),
        Err(Error::Denied)
    ));
}

#[test]
fn deadlines_are_still_enforced_between_batched_clock_reads() {
    let db = Database::memory().unwrap().with_limits(Limits {
        statement_ms: 1,
        ..Default::default()
    });
    let mut tx = db.begin(&db.admin_session("a")).unwrap();
    let result = tx.statement(|tx| {
        std::thread::sleep(Duration::from_millis(5));
        for _ in 0..2048 {
            tx.charge(1)?;
        }
        Ok(())
    });
    assert_eq!(
        result,
        Err(Error::ResourceLimit("statement deadline".into()))
    );
}

#[test]
fn pooled_entropy_never_repeats_an_identifier_and_spans_refills() {
    let ids: BTreeSet<_> = (0..1000).map(|_| random_id().unwrap()).collect();
    assert_eq!(ids.len(), 1000);
    assert!(!ids.contains(&[0; 16]));
}

#[test]
fn record_identities_keep_their_exact_text_form() {
    let mut table = Table::new(
        "t",
        vec![column("id", DataType::Int, false)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    for (id, tenant, key) in [
        (0, "", vec![]),
        (0x1f, "tenant-a", vec![Value::Int(-7), text("k")]),
        (u64::MAX, "t", vec![Value::Bool(true), Value::Int(i64::MAX)]),
    ] {
        table.id = id;
        let mut whole = vec![text(tenant)];
        whole.extend(key.iter().cloned());
        assert_eq!(
            &*record_key(&table, tenant, &key).unwrap(),
            format!("{id:016x}:{}", hex(&encode_key(&whole).unwrap())).as_str()
        );
    }
    assert_eq!(
        record_key(&table, "t", &vec![Value::Null]),
        Err(Error::Constraint)
    );
}
