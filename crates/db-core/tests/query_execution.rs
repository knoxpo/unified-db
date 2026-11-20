use std::collections::{BTreeSet, VecDeque};

use db_core::*;

fn column(name: &str, data_type: DataType) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable: false,
    }
}

fn key(id: i64) -> Key {
    vec![Value::Int(id)]
}

#[test]
fn point_relations_preserve_authority_snapshots_own_writes_and_absent_conflicts() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [42; 32]).unwrap();
    let admin = db.admin_session("t");
    let row = |id, body: &str| {
        Row::from([
            ("id".into(), Value::Int(id)),
            ("body".into(), Value::Text(body.into())),
        ])
    };
    let mut setup = db.begin(&admin).unwrap();
    setup
        .create_table(Table::new(
            "points",
            vec![column("id", DataType::Int), column("body", DataType::Text)],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    setup.insert("points", row(1, "old")).unwrap();
    setup.insert("points", row(2, "hidden")).unwrap();
    setup
        .grant(
            "reader",
            "t",
            "points",
            AccessPolicy {
                read: true,
                using: Some(Expr::eq(Expr::column("id"), Expr::Literal(Value::Int(1)))),
                ..Default::default()
            },
        )
        .unwrap();
    setup.commit("setup").unwrap();
    let reader = db.session("reader", "t");
    let mut tx = db.begin(&reader).unwrap();
    assert_eq!(tx.lookup_primary("points", &key(1)).unwrap().rows.len(), 1);
    assert!(
        tx.lookup_primary("points", &key(2))
            .unwrap()
            .rows
            .is_empty()
    );
    assert!(
        db.begin(&db.admin_session("other"))
            .unwrap()
            .lookup_primary("points", &key(1))
            .unwrap()
            .rows
            .is_empty()
    );
    let mut old = db.begin(&admin).unwrap();
    assert!(
        old.lookup_primary("points", &key(9))
            .unwrap()
            .rows
            .is_empty()
    );
    let mut writer = db.begin(&admin).unwrap();
    writer.put("points", row(1, "new")).unwrap();
    writer.insert("points", row(9, "nine")).unwrap();
    assert_eq!(
        writer.lookup_primary("points", &key(1)).unwrap().rows[0].values(),
        row(1, "new")
    );
    writer.commit("new").unwrap();
    assert_eq!(
        old.lookup_primary("points", &key(1)).unwrap().rows[0].values(),
        row(1, "old")
    );
    assert!(
        old.lookup_primary("points", &key(9))
            .unwrap()
            .rows
            .is_empty()
    );
    old.insert("points", row(3, "three")).unwrap();
    assert_eq!(old.commit("stale").unwrap_err(), Error::Conflict);
    let mut revoke = db.begin(&admin).unwrap();
    revoke
        .grant(
            "reader",
            "t",
            "points",
            AccessPolicy {
                read: true,
                denied_fields: BTreeSet::from(["id".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    revoke.commit("revoke").unwrap();
    assert_eq!(
        tx.lookup_primary("points", &key(1)).unwrap_err(),
        Error::Denied
    );
    assert_eq!(
        db.begin(&reader)
            .unwrap()
            .lookup_primary("points", &key(99))
            .unwrap_err(),
        Error::Denied
    );
    drop(tx);
    drop(db);
    let db = Database::open(directory.path(), [42; 32]).unwrap();
    assert_eq!(
        db.begin(&db.admin_session("t"))
            .unwrap()
            .lookup_primary("points", &key(1))
            .unwrap()
            .rows[0]
            .values(),
        row(1, "new")
    );
}

#[test]
fn bm25_statistics_match_independent_authorized_corpus_calculation() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("t");
    let docs = [
        ("cotton cotton", "linen cotton"),
        ("linen", "cotton"),
        ("cotton and linen", "plain"),
        ("plain", "linen linen"),
        ("cottonwood", "plain"),
        ("hidden cotton cotton cotton", "hidden linen"),
    ];
    let mut tx = db.begin(&admin).unwrap();
    let mut table = Table::new(
        "docs",
        vec![
            column("id", DataType::Int),
            column("title", DataType::Text),
            column("body", DataType::Text),
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    );
    let mut index = SearchIndex::new("text", [("title".into(), 2.0), ("body".into(), 1.0)]);
    index.stop_words.insert("and".into());
    table.search.push(index.clone());
    tx.create_table(table).unwrap();
    tx.commit("docs-schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    for (id, (title, body)) in docs.iter().enumerate() {
        tx.insert(
            "docs",
            Row::from([
                ("id".into(), Value::Int(id as i64)),
                ("title".into(), Value::Text((*title).into())),
                ("body".into(), Value::Text((*body).into())),
            ]),
        )
        .unwrap();
    }
    tx.commit("docs").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    tx.grant(
        "reader",
        "t",
        "docs",
        AccessPolicy {
            read: true,
            using: Some(Expr::Binary {
                left: Box::new(Expr::column("id")),
                op: BinaryOp::Lt,
                right: Box::new(Expr::Literal(Value::Int(5))),
            }),
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("docs-grants").unwrap();
    let mut reader = db.begin(&db.session("reader", "t")).unwrap();
    for (query, prefix) in [("cotton OR linen", false), ("title:cot*", true)] {
        let terms = if prefix {
            vec!["cot"]
        } else {
            vec!["cotton", "linen"]
        };
        let matches = |word: &str, term: &str| {
            if prefix {
                word.starts_with(term)
            } else {
                word == term
            }
        };
        let mut expected = Vec::new();
        for (id, (title, body)) in docs[..5].iter().enumerate() {
            let mut score = 0.0;
            let mut matched = false;
            for (field, weight) in [(0, 2.0), (1, 1.0)] {
                if prefix && field == 1 {
                    continue;
                }
                let text = if field == 0 { title } else { body };
                let words: Vec<_> = text.split_ascii_whitespace().collect();
                let avg = docs[..5]
                    .iter()
                    .map(|(title, body)| if field == 0 { title } else { body })
                    .map(|text| text.split_ascii_whitespace().count() as f64)
                    .sum::<f64>()
                    / 5.0;
                for term in &terms {
                    let tf = words.iter().filter(|word| matches(word, term)).count() as f64;
                    if tf == 0.0 {
                        continue;
                    }
                    matched = true;
                    let df = docs[..5]
                        .iter()
                        .map(|(title, body)| if field == 0 { title } else { body })
                        .filter(|text| {
                            text.split_ascii_whitespace()
                                .any(|word| matches(word, term))
                        })
                        .count() as f64;
                    let idf = (1.0 + (5.0 - df + 0.5) / (df + 0.5)).ln();
                    score += weight * idf * tf * (index.k1 + 1.0)
                        / (tf
                            + index.k1
                                * (1.0 - index.b + index.b * words.len() as f64 / avg.max(1.0)));
                }
            }
            if matched {
                expected.push((id as i64, score))
            }
        }
        expected.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let actual = reader.search("docs", "text", query, 20).unwrap();
        assert_eq!(actual.provenance, Provenance::Volatile);
        assert_eq!(actual.hits.len(), expected.len());
        for (hit, (id, score)) in actual.hits.iter().zip(&expected) {
            assert_eq!(hit.key, key(*id));
            assert!(
                (hit.score - score).abs() < 1e-12,
                "{query}: {} != {score}",
                hit.score
            );
        }
        let top = reader.search("docs", "text", query, 2).unwrap();
        assert_eq!(
            top.hits.iter().map(|hit| &hit.key).collect::<Vec<_>>(),
            actual
                .hits
                .iter()
                .take(2)
                .map(|hit| &hit.key)
                .collect::<Vec<_>>()
        );
    }
    let old = reader.search("docs", "text", "cotton", 20).unwrap();
    let mut writer = db.begin(&admin).unwrap();
    writer.delete("docs", &key(0)).unwrap();
    writer.commit("delete").unwrap();
    let retained = reader.search("docs", "text", "cotton", 20).unwrap();
    assert_eq!(
        old.hits
            .iter()
            .map(|hit| (&hit.key, hit.score))
            .collect::<Vec<_>>(),
        retained
            .hits
            .iter()
            .map(|hit| (&hit.key, hit.score))
            .collect::<Vec<_>>()
    );
}

fn brute_graph(tx: &mut Transaction, start: i64, hops: usize, inbound: bool) -> Relation {
    let edges = tx.scan("edges").unwrap();
    let mut result = Vec::new();
    if tx.get("nodes", &key(start)).unwrap().is_none() {
        return Relation {
            rows: result,
            provenance: edges.provenance,
        };
    }
    let mut queue = VecDeque::from([(start, 0)]);
    let mut visited = BTreeSet::from([start]);
    while let Some((node, depth)) = queue.pop_front() {
        if depth >= hops {
            continue;
        }
        for edge in &edges.rows {
            let (from, to) = if inbound {
                ("dst", "src")
            } else {
                ("src", "dst")
            };
            if edge.fields[from].value() != &Value::Int(node) {
                continue;
            }
            let Value::Int(target) = edge.fields[to].value() else {
                panic!("integer endpoint")
            };
            if let Some(mut row) = tx.get("nodes", &key(*target)).unwrap()
                && visited.insert(*target)
            {
                row.fields.insert(
                    "__edge_id".into(),
                    Datum::derived(
                        Value::Array(vec![edge.fields["id"].value().clone()]),
                        [edges.provenance],
                    ),
                );
                result.push(row);
                queue.push_back((*target, depth + 1));
            }
        }
    }
    Relation {
        rows: result,
        provenance: edges.provenance,
    }
}

#[test]
fn graph_adjacency_matches_authorized_bfs_for_cycles_directions_and_snapshots() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "nodes",
        vec![column("id", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    let mut edges = Table::new(
        "edges",
        vec![
            column("id", DataType::Int),
            column("src", DataType::Int),
            column("dst", DataType::Int),
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    );
    edges.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "nodes".into(),
        to_table: "nodes".into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
    });
    tx.create_table(edges).unwrap();
    tx.commit("graph-schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    for id in 0..12 {
        tx.insert("nodes", Row::from([("id".into(), Value::Int(id))]))
            .unwrap();
    }
    for (id, (src, dst)) in [
        (0, 1),
        (1, 2),
        (2, 0),
        (1, 3),
        (3, 4),
        (1, 2),
        (9, 10),
        (10, 11),
    ]
    .into_iter()
    .enumerate()
    {
        tx.insert(
            "edges",
            Row::from([
                ("id".into(), Value::Int(id as i64)),
                ("src".into(), Value::Int(src)),
                ("dst".into(), Value::Int(dst)),
            ]),
        )
        .unwrap();
    }
    tx.commit("graph").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    for name in ["nodes", "edges"] {
        tx.grant(
            "reader",
            "t",
            name,
            AccessPolicy {
                read: true,
                using: (name == "nodes").then(|| Expr::Binary {
                    left: Box::new(Expr::column("id")),
                    op: BinaryOp::Ne,
                    right: Box::new(Expr::Literal(Value::Int(4))),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    }
    tx.commit("graph-grants").unwrap();
    let reader = db.session("reader", "t");
    let mut old = db.begin(&reader).unwrap();
    for start in [0, 2, 4, 9, 99] {
        for inbound in [false, true] {
            for hops in [0, 1, 2, 8] {
                let mut reference = db.begin(&reader).unwrap();
                let expected = brute_graph(&mut reference, start, hops, inbound);
                let actual = old.traverse("edges", &key(start), hops, inbound).unwrap();
                assert_eq!(
                    actual.rows, expected.rows,
                    "start {start}, inbound {inbound}, hops {hops}"
                );
                assert_eq!(actual.provenance, expected.provenance);
            }
        }
    }
    let before = old.traverse("edges", &key(0), 8, false).unwrap();
    let mut writer = db.begin(&admin).unwrap();
    writer.delete("edges", &key(0)).unwrap();
    writer.commit("cut").unwrap();
    let retained = old.traverse("edges", &key(0), 8, false).unwrap();
    assert_eq!(retained.rows, before.rows);
    assert_eq!(retained.provenance, before.provenance);
    assert!(
        db.begin(&reader)
            .unwrap()
            .traverse("edges", &key(0), 8, false)
            .unwrap()
            .rows
            .is_empty()
    );
    let bounded = db.with_limits(Limits {
        graph_expansions: 1,
        ..Limits::default()
    });
    assert_eq!(
        bounded
            .begin(&reader)
            .unwrap()
            .traverse("edges", &key(9), 1, false)
            .unwrap()
            .rows
            .len(),
        1
    );
}
