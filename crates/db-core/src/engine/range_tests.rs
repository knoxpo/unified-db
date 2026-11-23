use super::*;

#[test]
fn scan_budget_includes_decoded_scalar_row_containers() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let admin = db.admin_session("tenant");
    let mut setup = db.begin(&admin).unwrap();
    setup
        .create_table(Table::new(
            "scalars",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "n".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    let mut payload = 0;
    for id in 0..500 {
        let row = Row::from([("id".into(), Value::Int(id)), ("n".into(), Value::Int(id))]);
        payload += crate::model::estimate_row(&row);
        setup.insert("scalars", row).unwrap();
    }
    setup.commit("scalar-setup").unwrap();
    assert!(
        payload < 64 * 1024,
        "payload alone fits but decoded row containers do not"
    );
    let bounded = db.clone().with_limits(Limits {
        transaction_bytes: 64 * 1024,
        ..Default::default()
    });
    assert!(
        matches!(bounded.begin(&admin).unwrap().scan("scalars"), Err(Error::ResourceLimit(reason)) if reason == "scan memory")
    );
    assert_eq!(
        bounded
            .begin(&admin)
            .unwrap()
            .range(
                "scalars",
                Some(&vec![Value::Int(250)]),
                Some(&vec![Value::Int(255)]),
                5
            )
            .unwrap()
            .rows
            .len(),
        5
    );
    let fields = BTreeSet::from(["n".into()]);
    let mut stream = bounded.begin(&admin).unwrap();
    let mut count = 0;
    assert_eq!(
        stream
            .visit_rows("scalars", Some(&fields), None, None, |_, row| {
                assert_eq!(row.fields.len(), 1);
                count += 1;
                Ok(true)
            })
            .unwrap(),
        Provenance::Durable
    );
    assert_eq!(count, 500);
    assert!(stream.read_tables.contains("scalars"));
    let mut values = Vec::new();
    stream
        .visit_rows(
            "scalars",
            Some(&fields),
            Some((&vec![Value::Int(5)], false)),
            Some((&vec![Value::Int(8)], true)),
            |_, row| {
                values.push(row.fields["n"].value().clone());
                Ok(true)
            },
        )
        .unwrap();
    assert_eq!(values, vec![Value::Int(6), Value::Int(7), Value::Int(8)]);
    stream
        .visit_rows(
            "scalars",
            None,
            Some((&vec![Value::Int(8)], false)),
            Some((&vec![Value::Int(5)], false)),
            |_, _| panic!("reversed interval"),
        )
        .unwrap();
    let mut calls = 0;
    stream
        .visit_rows("scalars", None, None, None, |_, _| {
            calls += 1;
            Ok(false)
        })
        .unwrap();
    assert_eq!(calls, 1);
    let mut cancelled = bounded.begin(&admin).unwrap();
    assert_eq!(
        cancelled.visit_rows("scalars", Some(&fields), None, None, |tx, _| {
            tx.cancelled.store(true, Ordering::Relaxed);
            Ok(true)
        }),
        Err(Error::Cancelled)
    );
    let mut revoked = bounded.begin(&admin).unwrap();
    let mut changed = false;
    assert_eq!(
        revoked.visit_rows("scalars", Some(&fields), None, None, |_, _| {
            if !changed {
                let mut security = bounded.begin(&admin).unwrap();
                security
                    .grant(
                        "new-reader",
                        "tenant",
                        "scalars",
                        AccessPolicy {
                            read: true,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                security.commit("visitor-epoch-change").unwrap();
                changed = true;
            }
            Ok(true)
        }),
        Err(Error::Denied)
    );
    let tiny = db.clone().with_limits(Limits {
        transaction_bytes: 1,
        ..Default::default()
    });
    let mut point = tiny.begin(&admin).unwrap();
    assert!(
        point
            .get("scalars", &vec![Value::Int(5)])
            .unwrap()
            .is_some()
    );
    assert!(point.read_records.is_empty());
    assert!(point.read_tables.contains("scalars"));
    let mut writer = db.begin(&admin).unwrap();
    writer
        .insert(
            "scalars",
            Row::from([
                ("id".into(), Value::Int(500)),
                ("n".into(), Value::Int(500)),
            ]),
        )
        .unwrap();
    writer.commit("promoted-fence-writer").unwrap();
    assert_eq!(point.commit("promoted-fence-reader"), Err(Error::Conflict));
}

#[test]
fn primary_range_pages_are_bounded_ordered_and_policy_checked() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let admin = db.admin_session("tenant");
    let row = |id| {
        Row::from([
            ("id".into(), Value::Int(id)),
            ("text".into(), Value::Text("x".repeat(1024))),
        ])
    };
    let mut setup = db.begin(&admin).unwrap();
    setup
        .create_table(Table::new(
            "pages",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "text".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    for id in 0..128 {
        setup.insert("pages", row(id)).unwrap();
    }
    setup
        .grant(
            "filtered",
            "tenant",
            "pages",
            AccessPolicy {
                read: true,
                using: Some(Expr::eq(Expr::column("id"), Expr::Literal(Value::Int(127)))),
                ..Default::default()
            },
        )
        .unwrap();
    setup
        .grant(
            "hidden",
            "tenant",
            "pages",
            AccessPolicy {
                read: true,
                denied_fields: BTreeSet::from(["id".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    setup.commit("range-setup").unwrap();
    let other = db.admin_session("tenant-more");
    let mut foreign = db.begin(&other).unwrap();
    foreign.insert("pages", row(129)).unwrap();
    foreign.commit("other-tenant").unwrap();
    let bounded = db.clone().with_limits(Limits {
        transaction_bytes: 8192,
        rows: 1000,
        ..Default::default()
    });
    assert!(matches!(
        bounded.begin(&admin).unwrap().scan("pages"),
        Err(Error::ResourceLimit(_))
    ));
    let ids = |relation: Relation| {
        relation
            .rows
            .into_iter()
            .map(|row| row.values()["id"].clone())
            .collect::<Vec<_>>()
    };
    let mut page = bounded.begin(&admin).unwrap();
    let range = page
        .range("pages", Some(&vec![Value::Int(125)]), None, 3)
        .unwrap();
    assert_eq!(range.provenance, Provenance::Durable);
    assert_eq!(
        ids(range),
        vec![Value::Int(125), Value::Int(126), Value::Int(127)]
    );
    assert!(page.read_tables.contains("pages"));
    assert_eq!(
        ids(page
            .range(
                "pages",
                Some(&vec![Value::Int(125)]),
                Some(&vec![Value::Int(127)]),
                3
            )
            .unwrap()),
        vec![Value::Int(125), Value::Int(126)]
    );
    assert!(
        page.range(
            "pages",
            Some(&vec![Value::Int(127)]),
            Some(&vec![Value::Int(125)]),
            3
        )
        .unwrap()
        .rows
        .is_empty()
    );
    assert!(page.range("pages", None, None, 0).unwrap().rows.is_empty());
    assert!(
        page.range("pages", Some(&vec![Value::Int(128)]), None, 3)
            .unwrap()
            .rows
            .is_empty()
    );
    let mut filtered = bounded
        .begin(&bounded.session("filtered", "tenant"))
        .unwrap();
    assert_eq!(
        ids(filtered
            .range("pages", Some(&vec![Value::Int(126)]), None, 1)
            .unwrap()),
        vec![Value::Int(127)]
    );
    let mut hidden = bounded.begin(&bounded.session("hidden", "tenant")).unwrap();
    assert!(matches!(
        hidden.range("pages", None, None, 0),
        Err(Error::Denied)
    ));
}

#[test]
fn projected_values_preserve_order_authority_labels_and_bounded_memory() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let admin = db.admin_session("a");
    let mut setup = db.begin(&admin).unwrap();
    setup
        .create_table(Table::new(
            "projected",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "note".into(),
                    data_type: DataType::Text,
                    nullable: true,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    for id in 0..4 {
        setup
            .insert(
                "projected",
                Row::from([
                    ("id".into(), Value::Int(id)),
                    (
                        "note".into(),
                        if id == 0 {
                            Value::Null
                        } else {
                            Value::Text("x".repeat(8192))
                        },
                    ),
                ]),
            )
            .unwrap();
    }
    setup
        .grant(
            "reader",
            "a",
            "projected",
            AccessPolicy {
                read: true,
                denied_fields: BTreeSet::from(["note".into()]),
                using: Some(Expr::eq(Expr::column("id"), Expr::Literal(Value::Int(2)))),
                ..Default::default()
            },
        )
        .unwrap();
    setup.commit("projected-setup").unwrap();
    let mut other = db.begin(&db.admin_session("b")).unwrap();
    other
        .insert(
            "projected",
            Row::from([("id".into(), Value::Int(9)), ("note".into(), Value::Null)]),
        )
        .unwrap();
    other.commit("projected-other-tenant").unwrap();
    let bounded = db.clone().with_limits(Limits {
        transaction_bytes: 2048,
        ..Default::default()
    });
    let mut tx = bounded.begin(&admin).unwrap();
    let fields = vec!["id".into(), "id".into()];
    let mut ids = Vec::new();
    tx.visit_values("projected", &fields, None, None, |tx, values, p| {
        assert_eq!(p, Provenance::Durable);
        assert_eq!(values[0], values[1]);
        let expr = Expr::Binary {
            left: Box::new(Expr::column("id")),
            op: BinaryOp::Add,
            right: Box::new(Expr::Param(0)),
        };
        let params = [Datum::input(Value::Int(3))];
        let expected = tx.evaluate(
            &expr,
            &LabeledRow {
                fields: BTreeMap::from([("id".into(), values[0].clone())]),
                provenance: p,
            },
            &params,
        )?;
        assert_eq!(
            tx.evaluate_projected(&expr, &fields, values, p, &params)?,
            expected
        );
        ids.push(values[0].value().clone());
        Ok(true)
    })
    .unwrap();
    assert_eq!(ids, (0..4).map(Value::Int).collect::<Vec<_>>());
    assert!(tx.read_tables.contains("projected"));
    let mut count = 0;
    tx.visit_values("projected", &[], None, None, |_, values, _| {
        assert!(values.is_empty());
        count += 1;
        Ok(true)
    })
    .unwrap();
    assert_eq!(count, 4);
    let mut ids = Vec::new();
    tx.visit_values(
        "projected",
        &["id".into()],
        Some((&vec![Value::Int(1)], false)),
        Some((&vec![Value::Int(3)], true)),
        |_, v, _| {
            ids.push(v[0].value().clone());
            Ok(true)
        },
    )
    .unwrap();
    assert_eq!(ids, vec![Value::Int(2), Value::Int(3)]);
    assert!(matches!(
        tx.visit_values("projected", &["note".into()], None, None, |_, _, _| Ok(
            true
        )),
        Err(Error::ResourceLimit(_))
    ));
    let mut reader = db.begin(&db.session("reader", "a")).unwrap();
    let mut seen = Vec::new();
    reader
        .visit_values("projected", &["id".into()], None, None, |_, values, _| {
            seen.push(values[0].value().clone());
            Ok(true)
        })
        .unwrap();
    assert_eq!(seen, vec![Value::Int(2)]);
    assert_eq!(
        reader.visit_values("projected", &["note".into()], None, None, |_, _, _| panic!(
            "denied field"
        )),
        Err(Error::Denied)
    );
    let mut cancelled = db.begin(&admin).unwrap();
    assert_eq!(
        cancelled.visit_values("projected", &[], None, None, |tx, _, _| {
            tx.cancelled.store(true, Ordering::Relaxed);
            Ok(true)
        }),
        Err(Error::Cancelled)
    );
    let mut revoked = db.begin(&admin).unwrap();
    assert_eq!(
        revoked.visit_values("projected", &[], None, None, |_, _, _| {
            let mut security = db.begin(&admin).unwrap();
            security.grant(
                "another",
                "a",
                "projected",
                AccessPolicy {
                    read: true,
                    ..Default::default()
                },
            )?;
            security.commit("projected-revoke")?;
            Ok(false)
        }),
        Err(Error::Denied)
    );
}

#[test]
fn scalar_work_preserves_evaluation_work_labels_and_errors() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let fields = ["a".into(), "b".into()];
    let inputs = [
        Value::Null,
        Value::Int(0),
        Value::Int(3),
        Value::Int(i64::MAX),
        Value::Bool(true),
        Value::Text("x".into()),
        Value::Decimal {
            coefficient: 15,
            scale: 1,
        },
    ];
    for left in &inputs {
        for right in &inputs {
            let values = [
                Datum::derived(left.clone(), [Provenance::Volatile]),
                Datum::input(right.clone()),
            ];
            for op in [
                BinaryOp::Eq,
                BinaryOp::Ne,
                BinaryOp::Lt,
                BinaryOp::Le,
                BinaryOp::Gt,
                BinaryOp::Ge,
                BinaryOp::Add,
                BinaryOp::Sub,
                BinaryOp::Mul,
                BinaryOp::Div,
                BinaryOp::And,
                BinaryOp::Or,
            ] {
                let expression = Expr::Binary {
                    left: Box::new(Expr::column("a")),
                    op,
                    right: Box::new(Expr::column("b")),
                };
                let mut normal = db.begin(&session).unwrap();
                let expected = normal.evaluate_projected(
                    &expression,
                    &fields,
                    &values,
                    Provenance::Durable,
                    &[],
                );
                let mut scoped = db.begin(&session).unwrap();
                let result = scoped.scalar_work(|work| {
                    work.evaluate_projected(&expression, &fields, &values, Provenance::Durable, &[])
                });
                assert_eq!(result, expected, "{expression:?} {left:?} {right:?}");
                assert_eq!(scoped.work, normal.work);
                assert_eq!(scoped.control, normal.control);
            }
        }
    }
    let mut tx = db.begin(&session).unwrap();
    tx.work = 9_999_998;
    assert_eq!(
        tx.scalar_work(|work| {
            work.charge(1)?;
            work.charge(1)
        }),
        Ok(())
    );
    assert_eq!(tx.work, 10_000_000);
    assert_eq!(
        tx.scalar_work(|work| work.charge(1)),
        Err(Error::ResourceLimit("execution work".into()))
    );
    let mut tx = db.begin(&session).unwrap();
    let cancel = tx.cancellation();
    assert_eq!(
        tx.scalar_work(|work| {
            work.charge(1)?;
            cancel.store(true, Ordering::Relaxed);
            work.charge(1)
        }),
        Err(Error::Cancelled)
    );
    assert_eq!(tx.work, 1);
}

#[test]
fn scalar_work_checks_deadlines_before_returning_and_requires_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let bounded = db.clone().with_limits(Limits {
        statement_ms: 20,
        ..Default::default()
    });
    let mut tx = bounded.begin(&session).unwrap();
    let mut executed = false;
    assert_eq!(
        tx.statement(|tx| {
            tx.statement_started = Instant::now();
            tx.scalar_work(|work| {
                work.charge(3)?;
                executed = true;
                std::thread::sleep(Duration::from_millis(40));
                Ok(Value::Int(42))
            })
        }),
        Err(Error::ResourceLimit("statement deadline".into()))
    );
    assert!(executed);
    assert_eq!(
        tx.commit("scalar-late-statement"),
        Err(Error::TransactionFailed)
    );
    let bounded = db.with_limits(Limits {
        transaction_ms: 20,
        ..Default::default()
    });
    let mut tx = bounded.begin(&session).unwrap();
    tx.started = Instant::now();
    assert_eq!(
        tx.scalar_work(|work| {
            work.charge(1)?;
            std::thread::sleep(Duration::from_millis(40));
            Ok(())
        }),
        Err(Error::SnapshotExpired)
    );
}
