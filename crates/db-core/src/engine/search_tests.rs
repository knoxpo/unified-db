//! The postings search path must answer exactly like the exhaustive reference scan.
use super::*;

const WORDS: [&str; 12] = [
    "cotton", "cottage", "linen", "denim", "wool", "woven", "the", "blue", "indigo", "yarn",
    "fabric", "twill",
];

#[test]
#[ignore = "manual synthetic phase probe: requires UDB_PROFILE_CORPUS and UDB_PROFILE_SEARCH"]
#[cfg(target_pointer_width = "64")]
fn profile_synthetic_phrase_phases() {
    use std::io::BufRead;
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [93; 32])
        .unwrap()
        .with_limits(Limits {
            memory_bytes: Some(4 << 30),
            instance_bytes: Some(2 << 30),
            transaction_ms: 600_000,
            statement_ms: 600_000,
            ..Limits::default()
        });
    let session = db.admin_session("benchmark");
    let mut tx = db.begin(&session).unwrap();
    let col = |name: &str, data_type| Column {
        name: name.into(),
        data_type,
        nullable: false,
    };
    tx.create_table(Table::new(
        "docs",
        vec![
            col("id", DataType::Int),
            col("title", DataType::Text),
            col("body", DataType::Text),
            col("category", DataType::Text),
            col("price", DataType::Int),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.create_search_index(
        "docs",
        SearchIndex::new("text", [("title".into(), 2.0), ("body".into(), 1.0)]),
    )
    .unwrap();
    tx.commit("profile-schema").unwrap();
    let mut lines = std::io::BufReader::new(
        std::fs::File::open(std::env::var("UDB_PROFILE_CORPUS").unwrap()).unwrap(),
    )
    .lines();
    let header: serde_json::Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let mut tx = db.begin(&session).unwrap();
    for (n, line) in lines.enumerate() {
        let doc: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        let row = doc
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    match v {
                        serde_json::Value::String(s) => Value::Text(s.clone()),
                        serde_json::Value::Number(n) => Value::Int(n.as_i64().unwrap()),
                        _ => panic!("synthetic scalar fixture"),
                    },
                )
            })
            .collect();
        tx.insert("docs", row).unwrap();
        if n % 1000 == 999 {
            tx.commit(format!("profile-load-{n}")).unwrap();
            tx = db.begin(&session).unwrap();
        }
    }
    drop(tx);
    db.checkpoint(&session).unwrap();
    let limits = db.limits.clone();
    drop(db);
    let db = Database::open_with_limits(directory.path(), [93; 32], limits).unwrap();
    let session = db.admin_session("benchmark");
    assert!(!db.inner.lock().unwrap().state.totals.impacts_disabled);
    eprintln!(
        "profile_accelerator_bytes {}",
        db.inner.lock().unwrap().state.totals.impact_bytes
    );
    for (n, q) in header["queries"].as_array().unwrap().iter().enumerate() {
        eprintln!("profile_query {n} {}", q.as_str().unwrap());
        let mut r = request(q.as_str().unwrap());
        r.limit = Some(20);
        db.begin(&session).unwrap().search_request(&r).unwrap();
    }
}

#[test]
fn shed_acceleration_never_spills_memory_only_text_entries_into_runs() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    tx.create_table(Table::new(
        "scratch",
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            },
            Column {
                name: "body".into(),
                data_type: DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.create_search_index("scratch", SearchIndex::new("text", [("body".into(), 1.0)]))
        .unwrap();
    tx.commit("volatile-search-schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    tx.insert(
        "scratch",
        Row::from([
            ("id".into(), Value::Int(1)),
            ("body".into(), Value::Text("volatilecanary".into())),
        ]),
    )
    .unwrap();
    tx.commit("volatile-search").unwrap();
    let db = db.with_limits(Limits {
        memory_bytes: Some(24 << 20),
        instance_bytes: Some(1 << 20),
        ..Limits::default()
    });
    db.checkpoint(&session).unwrap();
    assert_eq!(
        db.begin(&session)
            .unwrap()
            .search("scratch", "text", "volatilecanary", 20)
            .unwrap()
            .matched,
        1
    );
    {
        let inner = db.inner.lock().unwrap();
        let entry = format!(
            "{}text:body:volatilecanary",
            access_prefix(&inner.state.tables["scratch"], "t", "text")
        );
        for run in inner.state.records.runs() {
            // Inspect each decrypted run separately: a later tombstone must not hide a
            // volatile term that was written to an older file.
            assert!(
                run.range_bounds(
                    std::ops::Bound::Included(format!("{ENTRY_PREFIX}{entry}\0")),
                    std::ops::Bound::Excluded(format!("{ENTRY_PREFIX}{entry}\u{1}")),
                )
                .next()
                .is_none()
            );
        }
    }
    db.check_integrity().unwrap();
    drop(db);
    let db = Database::open(directory.path(), [31; 32]).unwrap();
    assert_eq!(
        db.begin(&db.admin_session("t"))
            .unwrap()
            .search("scratch", "text", "volatilecanary", 20)
            .unwrap()
            .matched,
        0
    );
    assert_paths_agree(&mut db.begin(&db.admin_session("t")).unwrap(), true);
    db.check_integrity().unwrap();
}

#[test]
fn constrained_search_does_not_pin_checkpointed_rows_in_its_accelerator() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path()).with_limits(Limits {
        memory_bytes: Some(24 << 20),
        instance_bytes: Some(1 << 20),
        ..Limits::default()
    });
    let session = db.admin_session("t");
    let held = {
        let inner = db.inner.lock().unwrap();
        let table = &inner.state.tables["docs"];
        let key = record_key(table, "t", &vec![Value::Int(1)]).unwrap();
        Arc::downgrade(&inner.state.records.get(&key).unwrap().unwrap())
    };
    db.checkpoint(&session).unwrap();
    assert!(
        held.upgrade().is_none(),
        "search must not pin decoded durable rows beyond its budget"
    );
    let mut tx = db.begin(&session).unwrap();
    assert_paths_agree(&mut tx, true);
    for field in [None, Some("body")] {
        let fast = tx
            .search_suggest_inner("docs", "text", field, "w", 20, false)
            .unwrap();
        let reference = tx
            .search_suggest_inner("docs", "text", field, "w", 20, true)
            .unwrap();
        assert_eq!(fast, reference);
    }
    drop(tx);
    db.check_integrity().unwrap();
    drop(db);
    let db = Database::open_with_limits(
        directory.path(),
        [31; 32],
        Limits {
            memory_bytes: Some(24 << 20),
            instance_bytes: Some(1 << 20),
            ..Limits::default()
        },
    )
    .unwrap();
    assert!(db.inner.lock().unwrap().state.totals.impacts_disabled);
    assert_paths_agree(&mut db.begin(&db.admin_session("t")).unwrap(), true);
    db.check_integrity().unwrap();
}

#[test]
fn shedding_search_acceleration_preserves_pages_facets_filters_and_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let session = db.admin_session("t");
    let mut requests = Vec::new();
    for query in ["cotton", "\"cotton linen\"", "body:wo*", "cotton OR wool"] {
        for filtered in [false, true] {
            for offset in [0, 3] {
                let mut r = request(query);
                r.limit = Some(2);
                r.offset = offset;
                r.facets = vec![SearchFacet::Terms {
                    field: "kind".into(),
                    size: 3,
                }];
                if filtered {
                    // No ordered index answers this filter: it must be checked before
                    // counting and cutting the page on the disk-postings path.
                    r.filters = vec![SearchFilter::Equals {
                        field: "kind".into(),
                        value: Value::Text("k1".into()),
                    }];
                }
                requests.push(r);
            }
        }
    }
    let mut old = db.begin(&session).unwrap();
    let expected: Vec<_> = requests
        .iter()
        .map(|r| old.search_request(r).unwrap())
        .collect();
    let db = db.with_limits(Limits {
        memory_bytes: Some(24 << 20),
        instance_bytes: Some(1 << 20),
        ..Limits::default()
    });
    assert!(db.inner.lock().unwrap().state.totals.impacts_disabled);
    let mut tx = db.begin(&session).unwrap();
    for (r, expected) in requests.iter().zip(&expected) {
        let actual = tx.search_request(r).unwrap();
        assert_eq!(actual.total, expected.total);
        assert_eq!(actual.facets, expected.facets);
        assert_eq!(actual.provenance, expected.provenance);
        let page = |r: &SearchResponse| {
            r.hits
                .iter()
                .map(|h| (h.hit.key.clone(), h.hit.score.to_bits(), h.hit.row.values()))
                .collect::<Vec<_>>()
        };
        assert_eq!(page(&actual), page(expected), "{} at {}", r.query, r.offset);
    }
    drop(tx);
    let mut writer = db.begin(&session).unwrap();
    writer.delete("docs", &vec![Value::Int(1)]).unwrap();
    writer.put("docs", document(151)).unwrap();
    writer.commit("bounded-search-change").unwrap();
    assert_paths_agree(&mut db.begin(&session).unwrap(), true);
    // The pre-shed snapshot keeps its own complete accelerator and canonical records.
    assert_paths_agree(&mut old, true);
    drop(old);
    db.checkpoint(&session).unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn snapshots_without_disk_text_postings_keep_exact_search_when_acceleration_is_shed() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    {
        let mut inner = db.inner.lock().unwrap();
        // Model an existing snapshot, whose canonical rows contain positions but whose
        // persisted derived entries predate text postings and their completeness marker.
        let mut value = serde_json::to_value(&*inner.state).unwrap();
        value.as_object_mut().unwrap().remove("text_postings");
        let mut legacy: State = serde_json::from_value(value).unwrap();
        assert!(!legacy.text_postings);
        legacy.access = build_access(&legacy).unwrap();
        legacy.text_stats = build_text_stats(&legacy).unwrap();
        legacy.totals = build_totals(&legacy).unwrap();
        inner.state = Arc::new(legacy);
    }
    let session = db.admin_session("t");
    db.checkpoint(&session).unwrap();
    drop(db);
    let db = Database::open(directory.path(), [31; 32])
        .unwrap()
        .with_limits(Limits {
            memory_bytes: Some(24 << 20),
            instance_bytes: Some(1 << 20),
            ..Limits::default()
        });
    assert!(!db.inner.lock().unwrap().state.text_postings);
    assert_paths_agree(&mut db.begin(&db.admin_session("t")).unwrap(), true);
    db.check_integrity().unwrap();
}

/// Deterministic text: a few words chosen by a small generator, so documents share terms,
/// repeat terms, differ in length and sometimes hold phrases.
fn text(seed: u64, words: u64) -> String {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    (0..words)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            WORDS[(state >> 33) as usize % WORDS.len()]
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn document(id: i64) -> Row {
    let seed = id as u64;
    Row::from([
        ("id".into(), Value::Int(id)),
        ("title".into(), Value::Text(text(seed, 1 + seed % 4))),
        (
            "body".into(),
            if id % 7 == 0 {
                Value::Null
            } else {
                Value::Text(text(seed + 1000, seed % 9))
            },
        ),
        ("kind".into(), Value::Text(format!("k{}", id % 3))),
    ])
}

fn fixture(path: &std::path::Path) -> Database {
    let db = Database::open(path, [31; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let column = |name: &str, data_type, nullable| Column {
        name: name.into(),
        data_type,
        nullable,
    };
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int, false),
            column("title", DataType::Text, false),
            column("body", DataType::Text, true),
            column("kind", DataType::Text, false),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    let mut index = SearchIndex::new("text", [("title".into(), 2.0), ("body".into(), 1.0)]);
    index.stop_words.insert("the".into());
    tx.create_search_index("docs", index).unwrap();
    for id in 0..150 {
        tx.insert("docs", document(id)).unwrap();
    }
    tx.commit("fixture").unwrap();
    db
}

const QUERIES: [&str; 24] = [
    "cotton",
    "missing",
    "cotton linen",
    "cotton AND linen",
    "cotton OR missing",
    "cotton OR linen OR wool",
    "title:cotton",
    "body:cotton",
    "title:cotton body:linen",
    "cot*",
    "body:w*",
    "zz*",
    "\"cotton linen\"",
    "\"the blue\"",
    "\"blue the indigo\"",
    "title:\"woven wool\"",
    "\"cotton linen\"~2",
    "body:\"blue indigo\"~1",
    "cotton NOT linen",
    "cotton AND NOT body:wool",
    "NOT cotton",
    "cotton OR NOT linen",
    "the cotton",
    "cotton cotton",
];

/// Runs every query through both paths and requires identical keys, scores and labels.
/// Returns how many queries used postings.
fn assert_paths_agree(tx: &mut Transaction, expect_postings: bool) -> usize {
    let mut used = 0;
    for query in QUERIES {
        for limit in [0, 1, 5, usize::MAX] {
            let (fast, postings) = tx
                .search_inner("docs", "text", query, limit, false, &[], false, true)
                .unwrap();
            let (reference, forced) = tx
                .search_inner("docs", "text", query, limit, true, &[], false, true)
                .unwrap();
            assert!(!forced);
            let shape = |results: &SearchResults| {
                results
                    .hits
                    .iter()
                    .map(|hit| (hit.key.clone(), hit.score.to_bits(), hit.row.values()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(shape(&fast), shape(&reference), "{query} limit {limit}");
            assert_eq!(fast.provenance, reference.provenance, "{query}");
            assert!(postings <= expect_postings, "{query} must not use postings");
            used += usize::from(postings);
        }
    }
    assert_eq!(
        tx.working.text_stats,
        build_text_stats(&tx.working).unwrap()
    );
    assert_eq!(tx.working.access, build_access(&tx.working).unwrap());
    used
}

#[test]
fn postings_search_equals_the_reference_scan() {
    let directory = tempfile::tempdir().unwrap();
    {
        let db = fixture(directory.path());
        let admin = db.admin_session("t");
        let mut tx = db.begin(&admin).unwrap();
        // Negations that no conjunction narrows need the whole corpus: two of the queries.
        let used = assert_paths_agree(&mut tx, true);
        assert_eq!(used, (QUERIES.len() - 2) * 4);
        assert!(
            tx.search("docs", "text", "cotton", 5).unwrap().hits.len() == 5,
            "fixture must be large enough for top-K to cut"
        );

        // Own uncommitted writes: inserts, updates that change terms and lengths, deletes.
        for id in 150..170 {
            tx.insert("docs", document(id)).unwrap();
        }
        for id in (0..150).step_by(5) {
            let mut row = document(id + 500);
            row.insert("id".into(), Value::Int(id));
            tx.put("docs", row).unwrap();
        }
        for id in (3..150).step_by(11) {
            assert!(tx.delete("docs", &vec![Value::Int(id)]).unwrap());
        }
        assert_paths_agree(&mut tx, true);
        // A pinned older snapshot keeps answering from its own postings and statistics.
        let mut pinned = db.begin(&admin).unwrap();
        tx.commit("writes").unwrap();
        assert_paths_agree(&mut pinned, true);
        pinned.rollback().unwrap();

        let mut tx = db.begin(&admin).unwrap();
        tx.rebuild_index("docs").unwrap();
        assert_paths_agree(&mut tx, true);
        tx.commit("rebuild").unwrap();
        db.checkpoint(&admin).unwrap();
        let mut tx = db.begin(&admin).unwrap();
        tx.insert("docs", document(900)).unwrap();
        tx.commit("after-checkpoint").unwrap();
    }
    // Statistics are rebuilt, not stored: reopening from checkpoint plus log agrees too.
    let db = Database::open(directory.path(), [31; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    assert_paths_agree(&mut tx, true);
    // Another tenant sees none of these documents on either path.
    let mut other = db.begin(&db.admin_session("other")).unwrap();
    assert!(
        other
            .search("docs", "text", "cotton", 10)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_paths_agree(&mut other, true);
    other.rollback().unwrap();

    // Dropping the index removes its statistics; recreating it rebuilds them.
    tx.drop_index("docs", "text").unwrap();
    assert_eq!(
        tx.working.text_stats,
        build_text_stats(&tx.working).unwrap()
    );
    assert!(tx.working.text_stats.keys().all(|key| !key.contains(":l:")));
    tx.create_search_index("docs", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    assert_eq!(
        tx.working.text_stats,
        build_text_stats(&tx.working).unwrap()
    );
    db.check_integrity().unwrap();
}

#[test]
fn restricted_callers_keep_authorized_subset_statistics() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let read = AccessPolicy {
        read: true,
        ..AccessPolicy::default()
    };
    admin.grant("open", "t", "docs", read.clone()).unwrap();
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                using: Some(Expr::eq(
                    Expr::column("kind"),
                    Expr::Literal(Value::Text("k1".into())),
                )),
                ..read.clone()
            },
        )
        .unwrap();
    admin
        .grant(
            "blind",
            "t",
            "docs",
            AccessPolicy {
                denied_fields: ["body".into()].into_iter().collect(),
                ..read.clone()
            },
        )
        .unwrap();
    admin
        .grant(
            "masked",
            "t",
            "docs",
            AccessPolicy {
                denied_fields: ["kind".into()].into_iter().collect(),
                ..read
            },
        )
        .unwrap();
    admin.commit("grants").unwrap();

    // An unfiltered reader sees the whole corpus and may use postings.
    let mut open = db.begin(&db.session("open", "t")).unwrap();
    assert!(assert_paths_agree(&mut open, true) > 0);
    let everyone = open.search("docs", "text", "cotton", usize::MAX).unwrap();
    // Masking a column that is not indexed does not change the corpus; the row is masked.
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert!(assert_paths_agree(&mut masked, true) > 0);
    let hit = &masked.search("docs", "text", "cotton", 1).unwrap().hits[0];
    assert!(!hit.row.fields.contains_key("kind"));

    // A row condition changes the corpus: counts and scores come from the visible subset
    // only, so tenant-wide statistics can never be inferred from them.
    let mut filtered = db.begin(&db.session("filtered", "t")).unwrap();
    assert_eq!(assert_paths_agree(&mut filtered, false), 0);
    let subset = filtered
        .search("docs", "text", "cotton", usize::MAX)
        .unwrap();
    assert!(!subset.hits.is_empty() && subset.hits.len() < everyone.hits.len());
    for hit in &subset.hits {
        assert_eq!(hit.row.values()["kind"], Value::Text("k1".into()));
        let whole = everyone.hits.iter().find(|h| h.key == hit.key).unwrap();
        assert_ne!(whole.score.to_bits(), hit.score.to_bits());
    }
    // A denied indexed field still denies the whole search.
    let mut blind = db.begin(&db.session("blind", "t")).unwrap();
    assert_eq!(
        blind.search("docs", "text", "cotton", 5).unwrap_err(),
        Error::Denied
    );
}

#[test]
fn sql_search_scores_are_computed_once_per_statement_and_follow_writes() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let call = |tx: &mut Transaction, id: Value| {
        tx.evaluate(
            &Expr::Call {
                name: "SEARCH_SCORE".into(),
                args: vec![
                    Expr::Literal(Value::Text("docs".into())),
                    Expr::Literal(Value::Text("text".into())),
                    Expr::Literal(id),
                    Expr::Literal(Value::Text("cotton".into())),
                ],
            },
            &LabeledRow::default(),
            &[],
        )
        .unwrap()
        .value()
        .clone()
    };
    let expected = tx.search("docs", "text", "cotton", usize::MAX).unwrap();
    assert!(expected.hits.len() > 10);
    tx.statement(|tx| {
        let before = tx.work;
        for hit in &expected.hits {
            assert_eq!(call(tx, hit.key[0].clone()), Value::Float(hit.score));
        }
        let first = tx.work - before;
        // With the scores kept, one more evaluation costs a fixed amount of work, and
        // evaluating every row again costs exactly that much per row: no search reruns.
        let before = tx.work;
        call(tx, expected.hits[0].key[0].clone());
        let one = tx.work - before;
        let before = tx.work;
        for hit in &expected.hits {
            call(tx, hit.key[0].clone());
        }
        assert_eq!(tx.work - before, one * expected.hits.len() as u64);
        assert!(
            first > one * expected.hits.len() as u64,
            "first pass ran the search"
        );
        assert_eq!(call(tx, Value::Int(100_000)), Value::Null);

        // A write inside the statement is visible to the next evaluation.
        let mut row = document(100_000);
        row.insert("title".into(), Value::Text("cotton cotton cotton".into()));
        tx.insert("docs", row)?;
        assert!(matches!(call(tx, Value::Int(100_000)), Value::Float(score) if score > 0.0));
        let changed = tx.search("docs", "text", "cotton", usize::MAX)?;
        for hit in &changed.hits {
            assert_eq!(call(tx, hit.key[0].clone()), Value::Float(hit.score));
        }
        Ok(())
    })
    .unwrap();
    assert!(
        tx.search_memo.is_none(),
        "memo must not outlive its statement"
    );
}

fn request(query: &str) -> SearchRequest {
    SearchRequest {
        table: "docs".into(),
        index: "text".into(),
        query: query.into(),
        filters: vec![],
        facets: vec![],
        sort: None,
        offset: 0,
        limit: Some(1_000),
        after: None,
        highlight: Some(vec![]),
        stats: vec![],
        snippets: None,
        distinct: None,
    }
}

fn text_value(value: &str) -> Value {
    Value::Text(value.into())
}

#[test]
fn structured_search_counts_filters_sorts_and_pages_exactly() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let all = tx
        .search("docs", "text", "cotton OR linen", usize::MAX)
        .unwrap()
        .hits;
    assert!(all.len() > 30);
    let kind = |hit: &SearchHit| hit.row.values()["kind"].clone();
    let id = |hit: &SearchHit| match hit.key[0] {
        Value::Int(id) => id,
        _ => unreachable!(),
    };

    // No filters: the same hits in the same order, and the total is the match count.
    let plain = tx.search_request(&request("cotton OR linen")).unwrap();
    assert_eq!(plain.total as usize, all.len());
    assert_eq!(
        plain
            .hits
            .iter()
            .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
            .collect::<Vec<_>>(),
        all.iter()
            .map(|h| (h.key.clone(), h.score.to_bits()))
            .collect::<Vec<_>>()
    );

    // Facet counts equal a hand count over the reference match set.
    let mut faceted = request("cotton OR linen");
    faceted.limit = Some(5);
    faceted.facets = vec![
        SearchFacet::Terms {
            field: "kind".into(),
            size: 2,
        },
        SearchFacet::Ranges {
            field: "id".into(),
            bounds: vec![
                Value::Int(0),
                Value::Int(50),
                Value::Int(100),
                Value::Int(120),
            ],
        },
    ];
    let response = tx.search_request(&faceted).unwrap();
    assert_eq!(response.hits.len(), 5);
    assert_eq!(response.total as usize, all.len());
    let mut by_kind: BTreeMap<String, u64> = BTreeMap::new();
    for hit in &all {
        let Value::Text(kind) = kind(hit) else {
            unreachable!()
        };
        *by_kind.entry(kind).or_default() += 1;
    }
    let mut expected: Vec<_> = by_kind.into_iter().collect();
    expected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let terms = &response.facets[0];
    assert_eq!(terms.other_values, 1);
    assert_eq!(
        terms
            .buckets
            .iter()
            .map(|b| (b.value.clone(), b.count))
            .collect::<Vec<_>>(),
        expected[..2]
            .iter()
            .map(|(k, c)| (text_value(k), *c))
            .collect::<Vec<_>>()
    );
    let ranges = &response.facets[1];
    for (bucket, (low, high)) in ranges.buckets.iter().zip([(0, 50), (50, 100), (100, 120)]) {
        assert_eq!(bucket.value, Value::Int(low));
        assert_eq!(bucket.upper, Some(Value::Int(high)));
        assert_eq!(
            bucket.count as usize,
            all.iter().filter(|h| (low..high).contains(&id(h))).count()
        );
    }

    // Filters narrow hits, total and facets together, and leave scores untouched.
    let mut filtered = request("cotton OR linen");
    filtered.filters = vec![
        SearchFilter::In {
            field: "kind".into(),
            values: vec![text_value("k0"), text_value("k2")],
        },
        SearchFilter::Range {
            field: "id".into(),
            lower: Some((Value::Int(20), true)),
            upper: Some((Value::Int(120), false)),
        },
    ];
    filtered.facets = vec![SearchFacet::Terms {
        field: "kind".into(),
        size: 10,
    }];
    let narrowed = tx.search_request(&filtered).unwrap();
    let expected: Vec<_> = all
        .iter()
        .filter(|h| kind(h) != text_value("k1") && (20..120).contains(&id(h)))
        .collect();
    assert!(!expected.is_empty() && expected.len() < all.len());
    assert_eq!(narrowed.total as usize, expected.len());
    assert_eq!(
        narrowed
            .hits
            .iter()
            .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|h| (h.key.clone(), h.score.to_bits()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        narrowed.facets[0]
            .buckets
            .iter()
            .map(|b| b.count)
            .sum::<u64>(),
        narrowed.total
    );
    assert!(
        narrowed.facets[0]
            .buckets
            .iter()
            .all(|b| b.value != text_value("k1"))
    );
    let mut none = request("cotton");
    none.filters = vec![SearchFilter::Equals {
        field: "kind".into(),
        value: text_value("nope"),
    }];
    let none = tx.search_request(&none).unwrap();
    assert!(none.hits.is_empty() && none.total == 0);

    // Sorting by a column, both directions, with the key as tie-break.
    for descending in [false, true] {
        let mut sorted = request("cotton OR linen");
        sorted.sort = Some(SearchSort::Field {
            field: "kind".into(),
            descending,
        });
        let sorted = tx.search_request(&sorted).unwrap();
        let mut expected: Vec<_> = all.iter().map(|h| (kind(h), id(h))).collect();
        expected.sort_by(|a, b| {
            let (Value::Text(x), Value::Text(y)) = (&a.0, &b.0) else {
                unreachable!()
            };
            let kinds = if descending { y.cmp(x) } else { x.cmp(y) };
            kinds.then_with(|| a.1.cmp(&b.1))
        });
        assert_eq!(
            sorted
                .hits
                .iter()
                .map(|h| (kind(&h.hit), id(&h.hit)))
                .collect::<Vec<_>>(),
            expected
        );
    }

    // Paging by offset and by continuation key both walk every hit exactly once.
    let mut by_offset = Vec::new();
    let mut by_key = Vec::new();
    let mut after = None;
    for page in 0.. {
        let mut paged = request("cotton OR linen");
        paged.limit = Some(7);
        paged.offset = page * 7;
        let offset_page = tx.search_request(&paged).unwrap().hits;
        paged.offset = 0;
        paged.after = after.clone();
        let key_page = tx.search_request(&paged).unwrap().hits;
        assert_eq!(offset_page.len(), key_page.len());
        if offset_page.is_empty() {
            break;
        }
        after = key_page.last().map(|h| h.hit.key.clone());
        by_offset.extend(offset_page.into_iter().map(|h| h.hit.key));
        by_key.extend(key_page.into_iter().map(|h| h.hit.key));
    }
    let expected: Vec<_> = all.iter().map(|h| h.key.clone()).collect();
    assert_eq!(by_offset, expected);
    assert_eq!(by_key, expected);

    // Bounds and malformed requests fail instead of answering partially.
    let fails = |tx: &mut Transaction, edit: &dyn Fn(&mut SearchRequest)| {
        let mut bad = request("cotton");
        edit(&mut bad);
        tx.search_request(&bad).unwrap_err()
    };
    assert!(matches!(
        fails(&mut tx, &|r| r.limit = Some(1_001)),
        Error::ResourceLimit(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| r.facets = vec![SearchFacet::Terms {
            field: "kind".into(),
            size: 0
        }]),
        Error::ResourceLimit(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| r.facets = vec![SearchFacet::Ranges {
            field: "id".into(),
            bounds: vec![Value::Int(5), Value::Int(5)],
        }]),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| r.filters = vec![SearchFilter::Equals {
            field: "missing".into(),
            value: Value::Int(1),
        }]),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| r.filters = vec![SearchFilter::Equals {
            field: "id".into(),
            value: text_value("not a number"),
        }]),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| r.after = Some(vec![Value::Int(-1)])),
        Error::Validation(_)
    ));
    assert!(matches!(
        fails(&mut tx, &|r| {
            r.after = Some(vec![Value::Int(1)]);
            r.offset = 1;
        }),
        Error::ResourceLimit(_)
    ));
}

#[test]
fn structured_search_never_counts_or_reads_what_the_caller_cannot() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let read = AccessPolicy {
        read: true,
        ..AccessPolicy::default()
    };
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                using: Some(Expr::eq(
                    Expr::column("kind"),
                    Expr::Literal(text_value("k1")),
                )),
                ..read.clone()
            },
        )
        .unwrap();
    admin
        .grant(
            "masked",
            "t",
            "docs",
            AccessPolicy {
                denied_fields: ["kind".into()].into_iter().collect(),
                ..read
            },
        )
        .unwrap();
    admin.commit("grants").unwrap();
    let mut faceted = request("cotton OR linen");
    faceted.facets = vec![SearchFacet::Terms {
        field: "kind".into(),
        size: 10,
    }];
    let everyone = db
        .begin(&db.admin_session("t"))
        .unwrap()
        .search_request(&faceted)
        .unwrap();
    assert_eq!(everyone.facets[0].buckets.len(), 3);

    // A row condition: totals and buckets describe the visible rows only.
    let mut filtered = db.begin(&db.session("filtered", "t")).unwrap();
    let visible = filtered.search_request(&faceted).unwrap();
    assert!(visible.total > 0 && visible.total < everyone.total);
    assert_eq!(visible.facets[0].buckets.len(), 1);
    assert_eq!(visible.facets[0].buckets[0].value, text_value("k1"));
    assert_eq!(visible.facets[0].buckets[0].count, visible.total);

    // A denied column cannot be filtered, counted or sorted, whatever the answer would be.
    for edit in [
        (&|r: &mut SearchRequest| {
            r.filters = vec![SearchFilter::Equals {
                field: "kind".into(),
                value: text_value("k1"),
            }]
        }) as &dyn Fn(&mut SearchRequest),
        &|r| {
            r.facets = vec![SearchFacet::Terms {
                field: "kind".into(),
                size: 3,
            }]
        },
        &|r| {
            r.sort = Some(SearchSort::Field {
                field: "kind".into(),
                descending: false,
            })
        },
    ] {
        let mut masked = db.begin(&db.session("masked", "t")).unwrap();
        let mut denied = request("cotton");
        edit(&mut denied);
        assert_eq!(masked.search_request(&denied).unwrap_err(), Error::Denied);
    }
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    let allowed = masked.search_request(&request("cotton")).unwrap();
    assert!(allowed.total > 0);
    assert!(
        allowed
            .hits
            .iter()
            .all(|h| !h.hit.row.fields.contains_key("kind"))
    );
    // No grant at all: denied before anything is counted.
    let mut stranger = db.begin(&db.session("stranger", "t")).unwrap();
    assert_eq!(
        stranger.search_request(&request("cotton")).unwrap_err(),
        Error::Denied
    );
}

/// A one-column corpus under a chosen analyzer; ids are the row positions.
fn corpus(analyzer: &str, texts: &[&str], adjust: impl FnOnce(&mut SearchIndex)) -> Database {
    let db = Database::memory().unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.create_table(Table::new(
        "docs",
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            },
            Column {
                name: "title".into(),
                data_type: DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    let mut index = SearchIndex::new("text", [("title".into(), 1.0)]);
    index.analyzer = analyzer.into();
    adjust(&mut index);
    tx.create_search_index("docs", index).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    for (id, text) in texts.iter().enumerate() {
        tx.insert(
            "docs",
            Row::from([
                ("id".into(), Value::Int(id as i64)),
                ("title".into(), text_value(text)),
            ]),
        )
        .unwrap();
    }
    tx.commit("rows").unwrap();
    db
}

/// Matching ids in id order, required to be identical on the postings and reference paths.
fn ids(db: &Database, query: &str) -> Vec<i64> {
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let (fast, _) = tx
        .search_inner("docs", "text", query, usize::MAX, false, &[], false, true)
        .unwrap();
    let (reference, _) = tx
        .search_inner("docs", "text", query, usize::MAX, true, &[], false, true)
        .unwrap();
    let shape = |results: &SearchResults| {
        results
            .hits
            .iter()
            .map(|h| (h.key.clone(), h.score.to_bits()))
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&fast), shape(&reference), "{query}");
    let mut ids: Vec<_> = fast
        .hits
        .iter()
        .map(|hit| match hit.key[0] {
            Value::Int(id) => id,
            _ => unreachable!(),
        })
        .collect();
    ids.sort_unstable();
    ids
}

#[test]
fn analyzers_stem_and_fold_while_the_default_stays_exact() {
    let texts = [
        "Running shoes",
        "He runs daily",
        "A café crème",
        "CAFE menu",
        "runner",
    ];
    // unicode_v1 is word split plus lowercase and nothing else, as before analyzers existed.
    let plain = corpus("unicode_v1", &texts, |_| {});
    assert_eq!(ids(&plain, "running"), [0]);
    assert_eq!(ids(&plain, "run"), Vec::<i64>::new());
    assert_eq!(ids(&plain, "cafe"), [3]);
    assert_eq!(ids(&plain, "café"), [2]);
    let folded = corpus("folded_v1", &texts, |_| {});
    assert_eq!(ids(&folded, "cafe"), [2, 3]);
    assert_eq!(ids(&folded, "CAFÉ"), [2, 3]);
    assert_eq!(ids(&folded, "creme"), [2]);
    assert_eq!(ids(&folded, "run"), Vec::<i64>::new());
    let english = corpus("english_v1", &texts, |index| {
        index.stop_words.insert("A".into());
    });
    assert_eq!(ids(&english, "run"), [0, 1]);
    assert_eq!(ids(&english, "running"), [0, 1]);
    assert_eq!(ids(&english, "runs shoe"), [0]);
    assert_eq!(ids(&english, "runs menu"), Vec::<i64>::new());
    assert_eq!(ids(&english, "\"running shoes\""), [0]);
    assert_eq!(ids(&english, "\"run shoe\""), [0]);
    assert_eq!(ids(&english, "cafes"), [2, 3]);
    // A prefix describes stored terms, so it is folded but not stemmed.
    assert_eq!(ids(&english, "runn*"), [4]);
    assert_eq!(ids(&english, "run*"), [0, 1, 4]);

    // Published Snowball vectors, through the analyzer the index would use.
    for (analyzer, word, stem) in [
        ("english_v1", "consistently", "consist"),
        ("english_v1", "generously", "generous"),
        ("english_v1", "knightly", "knight"),
        ("french_v1", "continuellement", "continuel"),
        ("german_v1", "aufeinanderfolgenden", "aufeinanderfolg"),
        ("spanish_v1", "chicharrones", "chicharron"),
    ] {
        assert_eq!(
            search::analyze(analyzer, word).unwrap(),
            [stem],
            "{analyzer} {word}"
        );
    }
    assert_eq!(
        search::analyze("folded_v1", "Ångström ﬁancée").unwrap(),
        ["angstrom", "fiancee"]
    );
    assert_eq!(
        search::analyze("unicode_v1", "Ångström").unwrap(),
        ["ångström"]
    );
    assert!(search::analyze("klingon_v1", "x").is_err());
    assert_eq!(search_analyzers().len(), 20);

    // An unknown analyzer is refused when the index is defined.
    let db = Database::memory().unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.create_table(Table::new(
        "docs",
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            },
            Column {
                name: "title".into(),
                data_type: DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    let mut index = SearchIndex::new("text", [("title".into(), 1.0)]);
    index.analyzer = "klingon_v1".into();
    assert!(matches!(
        tx.create_search_index("docs", index),
        Err(Error::Validation(_))
    ));
}

#[test]
fn index_definitions_written_before_analyzers_decode_as_unicode_v1() {
    let stored = r#"{"name":"text","fields":{"title":1.0},"stop_words":["the"],"k1":1.2,"b":0.75}"#;
    let index: SearchIndex = serde_json::from_str(stored).unwrap();
    assert_eq!(index.analyzer, "unicode_v1");
    assert!(index.synonyms.is_empty());
    let mut expected = SearchIndex::new("text", [("title".into(), 1.0)]);
    expected.stop_words.insert("the".into());
    assert_eq!(index, expected);
}

#[test]
fn query_language_has_precedence_grouping_fuzzy_wildcards_and_boosts() {
    let db = corpus(
        "unicode_v1",
        &[
            "cotton twill",       // 0
            "cotton denim",       // 1
            "linen twill",        // 2
            "wool",               // 3
            "cotten",             // 4
            "colton",             // 5
            "woolen cottons",     // 6
            "linen denim cotton", // 7
        ],
        |index| {
            index
                .synonyms
                .insert("flax".into(), ["linen".to_owned()].into_iter().collect());
        },
    );
    // OR binds loosest, AND (also implied by adjacency) tighter, NOT tightest.
    assert_eq!(ids(&db, "cotton twill OR wool"), [0, 3]);
    assert_eq!(ids(&db, "cotton AND twill OR wool"), [0, 3]);
    assert_eq!(ids(&db, "cotton (twill OR denim)"), [0, 1, 7]);
    assert_eq!(ids(&db, "cotton AND (twill OR wool)"), [0]);
    assert_eq!(ids(&db, "(cotton OR linen) AND NOT denim"), [0, 2]);
    assert_eq!(ids(&db, "cotton NOT (twill OR denim)"), Vec::<i64>::new());
    assert_eq!(ids(&db, "NOT cotton linen"), [2]);
    assert_eq!(ids(&db, "((cotton))"), [0, 1, 7]);
    assert_eq!(ids(&db, "(\"linen denim\" OR wool) NOT twill"), [3, 7]);
    // Phrase slop: the words in order, spread over at most that many extra positions.
    assert_eq!(ids(&db, "\"linen cotton\""), Vec::<i64>::new());
    assert_eq!(ids(&db, "\"linen cotton\"~1"), [7]);
    assert_eq!(ids(&db, "\"linen denim cotton\"~0"), [7]);
    assert_eq!(ids(&db, "\"cotton linen\"~16"), Vec::<i64>::new());
    assert_eq!(ids(&db, "(\"linen cotton\"~2 OR wool) NOT twill"), [3, 7]);
    // Fuzzy: explicit distances, and a default that grows with the word.
    assert_eq!(ids(&db, "cotton~0"), [0, 1, 7]);
    assert_eq!(ids(&db, "cotton~1"), [0, 1, 4, 5, 6, 7]);
    assert_eq!(ids(&db, "cotton~"), [0, 1, 4, 5, 6, 7]);
    assert_eq!(ids(&db, "wool~"), [3]);
    assert_eq!(ids(&db, "wool~2"), [3, 6]);
    assert_eq!(ids(&db, "title:cotten~1 denim"), [1, 7]);
    // Wildcards.
    assert_eq!(ids(&db, "co*n"), [0, 1, 4, 5, 7]);
    assert_eq!(ids(&db, "co?ton"), [0, 1, 5, 7]);
    assert_eq!(ids(&db, "*en"), [2, 4, 6, 7]);
    assert_eq!(ids(&db, "w??l*"), [3, 6]);
    assert_eq!(ids(&db, "cot*"), [0, 1, 4, 6, 7]);
    // Synonyms widen an exact word; the stored word still matches.
    assert_eq!(ids(&db, "flax"), [2, 7]);
    assert_eq!(ids(&db, "flax twill"), [2]);

    // A boost scales that term's share of the score and nothing else.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let score = |tx: &mut Transaction, query: &str, id: i64| {
        tx.search("docs", "text", query, usize::MAX)
            .unwrap()
            .hits
            .iter()
            .find(|hit| hit.key == vec![Value::Int(id)])
            .map(|hit| hit.score)
            .unwrap()
    };
    let (cotton, twill) = (score(&mut tx, "cotton", 0), score(&mut tx, "twill", 0));
    assert_eq!(score(&mut tx, "cotton twill", 0), cotton + twill);
    assert_eq!(score(&mut tx, "cotton^3 twill", 0), 3.0 * cotton + twill);
    assert_eq!(
        score(&mut tx, "cotton^0.5 OR twill^2", 0),
        0.5 * cotton + 2.0 * twill
    );
    let top = |tx: &mut Transaction, query: &str| {
        tx.search("docs", "text", query, 1).unwrap().hits[0]
            .key
            .clone()
    };
    assert_eq!(top(&mut tx, "wool^100 OR cotton"), vec![Value::Int(3)]);
    assert_ne!(top(&mut tx, "wool OR cotton^100"), vec![Value::Int(3)]);

    for malformed in [
        "(cotton",
        "cotton)",
        "()",
        "cotton OR",
        "AND cotton",
        "cotton~3",
        "cotton~x",
        "cotton^0",
        "cotton^-1",
        "cotton^abc",
        "co*n~1",
        "***",
        "\"open phrase",
        "\"a\"b",
        "\"a b\"~",
        "\"a b\"~17",
        "\"a b\"~2x",
        "NOT",
        "",
    ] {
        assert!(
            matches!(
                tx.search("docs", "text", malformed, 5),
                Err(Error::Validation(_) | Error::Unsupported(_))
            ),
            "{malformed:?}"
        );
    }
    // Nesting is bounded; no query can exhaust the stack.
    let deep = format!("{}cotton{}", "(".repeat(40), ")".repeat(40));
    assert!(matches!(
        tx.search("docs", "text", &deep, 5),
        Err(Error::ResourceLimit(_))
    ));
    let negated = format!("{}cotton", "NOT ".repeat(40));
    assert!(matches!(
        tx.search("docs", "text", &negated, 5),
        Err(Error::ResourceLimit(_))
    ));
}

#[test]
fn fuzzy_and_wildcard_matching_agree_with_definitions() {
    // Edit distance against a plain full-table computation.
    fn edits(a: &str, b: &str) -> usize {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut table = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for (i, row) in table.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in table[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=a.len() {
            for j in 1..=b.len() {
                table[i][j] = (table[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]))
                    .min(table[i - 1][j] + 1)
                    .min(table[i][j - 1] + 1);
            }
        }
        table[a.len()][b.len()]
    }
    let words = [
        "", "a", "ab", "abc", "cotton", "cotten", "colton", "kitten", "sitting", "été", "ete",
    ];
    for a in words {
        for b in words {
            for distance in 0..=2u8 {
                assert_eq!(
                    search::within_edits(a, b, distance),
                    edits(a, b) <= usize::from(distance),
                    "{a:?} {b:?} {distance}"
                );
            }
        }
    }
    for (pattern, word, expected) in [
        ("*", "", true),
        ("*", "anything", true),
        ("?", "", false),
        ("?", "é", true),
        ("a*", "a", true),
        ("a*b", "ab", true),
        ("a*b", "axxb", true),
        ("a*b", "axxbc", false),
        ("a?c", "abc", true),
        ("a?c", "ac", false),
        ("*a*b*", "xxaxxbxx", true),
        ("*a*b*", "xxbxxaxx", false),
        ("a**b", "ab", true),
        ("abc", "abc", true),
        ("abc", "abd", false),
        ("", "", true),
        ("", "a", false),
    ] {
        assert_eq!(
            search::wildcard_matches(pattern, word),
            expected,
            "{pattern:?} {word:?}"
        );
    }
}

#[test]
fn highlights_locate_matching_words_by_scalar_offsets() {
    let texts = [
        "Les Cafés sont ouverts: café crème, CAFE noir",
        "running Runs runner",
        "nothing here",
    ];
    let db = corpus("english_v1", &texts, |index| {
        index.stop_words.insert("les".into());
    });
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let highlighted = |tx: &mut Transaction, query: &str, id: i64| {
        let mut wanted = request(query);
        wanted.highlight = Some(vec!["title".into()]);
        wanted.filters = vec![SearchFilter::Equals {
            field: "id".into(),
            value: Value::Int(id),
        }];
        let response = tx.search_request(&wanted).unwrap();
        let hit = &response.hits[0];
        let Value::Text(text) = hit.hit.row.values()["title"].clone() else {
            unreachable!()
        };
        let scalars: Vec<char> = text.chars().collect();
        hit.highlights[0]
            .ranges
            .iter()
            .map(|(start, end)| scalars[*start..*end].iter().collect::<String>())
            .collect::<Vec<_>>()
    };
    // Accents and case fold; offsets count scalar values, so text after "é" stays aligned.
    assert_eq!(highlighted(&mut tx, "cafe", 0), ["Cafés", "café", "CAFE"]);
    assert_eq!(
        highlighted(&mut tx, "cafe OR noir", 0),
        ["Cafés", "café", "CAFE", "noir"]
    );
    assert_eq!(
        highlighted(&mut tx, "\"cafe creme\"", 0),
        ["Cafés", "café", "crème", "CAFE"]
    );
    // Stemmed, prefix, wildcard and fuzzy matches are all located; negated terms are not.
    assert_eq!(highlighted(&mut tx, "run", 1), ["running", "Runs"]);
    assert_eq!(highlighted(&mut tx, "runn*", 1), ["runner"]);
    assert_eq!(highlighted(&mut tx, "r?n", 1), ["running", "Runs"]);
    assert_eq!(highlighted(&mut tx, "rum~1", 1), ["running", "Runs"]);
    assert_eq!(highlighted(&mut tx, "run NOT cafe", 1), ["running", "Runs"]);

    let mut wanted = request("cafe");
    wanted.highlight = Some(vec!["id".into()]);
    assert!(matches!(
        tx.search_request(&wanted),
        Err(Error::Validation(_))
    ));
}

/// `cat`, `n`, `at` and `price` have ordered indexes; `cat2` and `n2` hold the same values
/// without one, so a filter on them is the unnarrowed reference.
fn items(path: &std::path::Path) -> Database {
    let db = Database::open(path, [37; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let column = |name: &str, data_type, nullable| Column {
        name: name.into(),
        data_type,
        nullable,
    };
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int, false),
            column("title", DataType::Text, false),
            column("cat", DataType::Text, true),
            column("cat2", DataType::Text, true),
            column("n", DataType::Int, true),
            column("n2", DataType::Int, true),
            column("at", DataType::Timestamp, true),
            column(
                "price",
                DataType::Decimal {
                    precision: 12,
                    scale: 2,
                },
                false,
            ),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.create_search_index("docs", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    for id in 0..200i64 {
        tx.insert("docs", item(id)).unwrap();
    }
    for name in ["cat", "n", "at", "price"] {
        tx.create_index(
            "docs",
            OrderedIndex {
                name: format!("by_{name}"),
                columns: vec![name.into()],
                unique: false,
                state: IndexState::Ready,
            },
        )
        .unwrap();
    }
    tx.commit("items").unwrap();
    db
}

fn item(id: i64) -> Row {
    let cat = if id % 13 == 0 {
        Value::Null
    } else {
        Value::Text(format!("c{}", id % 5))
    };
    let n = if id % 11 == 0 {
        Value::Null
    } else {
        Value::Int(id % 17 - 5)
    };
    Row::from([
        ("id".into(), Value::Int(id)),
        (
            "title".into(),
            Value::Text(text(id as u64, 1 + id as u64 % 4)),
        ),
        ("cat".into(), cat.clone()),
        ("cat2".into(), cat),
        ("n".into(), n.clone()),
        ("n2".into(), n),
        (
            "at".into(),
            if id % 19 == 0 {
                Value::Null
            } else {
                Value::Timestamp(id * 3_600 - 7_200)
            },
        ),
        (
            "price".into(),
            Value::Decimal {
                coefficient: i128::from(id) * 25,
                scale: 2,
            },
        ),
    ])
}

fn equals(field: &str, value: Value) -> SearchFilter {
    SearchFilter::Equals {
        field: field.into(),
        value,
    }
}

fn range(field: &str, lower: Option<(Value, bool)>, upper: Option<(Value, bool)>) -> SearchFilter {
    SearchFilter::Range {
        field: field.into(),
        lower,
        upper,
    }
}

fn cents(coefficient: i128) -> Value {
    Value::Decimal {
        coefficient,
        scale: 2,
    }
}

#[test]
fn filter_index_sets_are_exactly_the_rows_the_filters_accept() {
    let directory = tempfile::tempdir().unwrap();
    let db = items(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    // Own uncommitted writes are part of the answer.
    tx.insert("docs", item(200)).unwrap();
    tx.delete("docs", &vec![Value::Int(7)]).unwrap();
    let table = tx.table("docs").unwrap();
    let rows = tx.scan("docs").unwrap().rows;
    // In identity order and without repeats: the narrowing walks these lists in order.
    let accepted = |filters: &[SearchFilter]| -> Vec<Identity> {
        rows.iter()
            .filter(|row| filters.iter().all(|filter| filter.accepts(row).unwrap()))
            .map(|row| record_key(&table, "t", &table.key(&row.values()).unwrap()).unwrap())
            .collect::<imbl::OrdSet<Identity>>()
            .into_iter()
            .collect()
    };
    let int = |n: i64, inclusive: bool| Some((Value::Int(n), inclusive));
    for filters in [
        vec![equals("cat", text_value("c2"))],
        vec![equals("cat", text_value("absent"))],
        vec![SearchFilter::In {
            field: "cat".into(),
            values: vec![text_value("c0"), text_value("c4"), text_value("absent")],
        }],
        vec![equals("n", Value::Int(0))],
        vec![equals("n", Value::Int(-5))],
        vec![range("n", int(-2, true), int(3, false))],
        vec![range("n", int(-2, false), None)],
        vec![range("n", None, int(0, true))],
        vec![range("n", int(5, true), int(1, true))],
        vec![range("n", int(4, true), int(4, true))],
        vec![range("n", int(4, false), int(4, true))],
        vec![equals("at", Value::Timestamp(3_600))],
        vec![range(
            "at",
            Some((Value::Timestamp(-3_600), false)),
            Some((Value::Timestamp(86_400), true)),
        )],
        vec![equals("price", cents(2_500))],
        vec![range(
            "price",
            Some((cents(1_000), true)),
            Some((cents(2_000), false)),
        )],
        // Several answered filters intersect; an unanswered one beside them is ignored
        // here and checked on the rows later.
        vec![
            equals("cat", text_value("c2")),
            range("n", int(0, true), None),
        ],
    ] {
        let found = tx.search_filter_set(&table, &filters).unwrap();
        assert_eq!(found, Some(accepted(&filters)), "{filters:?}");
    }
    let mixed = [equals("cat", text_value("c2")), equals("n2", Value::Int(3))];
    assert_eq!(
        tx.search_filter_set(&table, &mixed).unwrap(),
        Some(accepted(&mixed[..1]))
    );
    // No index, or a value that is not exactly the column's type: nothing is narrowed, so
    // the filter's own comparison (and its error, if any) decides on every match.
    for filter in [
        equals("cat2", text_value("c2")),
        equals("n2", Value::Int(0)),
        equals("n", text_value("0")),
        equals("n", cents(0)),
        equals("cat", Value::Null),
        equals(
            "price",
            Value::Decimal {
                coefficient: 250,
                scale: 1,
            },
        ),
        equals("price", Value::Int(25)),
        SearchFilter::In {
            field: "n".into(),
            values: vec![Value::Int(1), text_value("1")],
        },
        range("n", None, None),
        range("n", Some((text_value("1"), true)), None),
    ] {
        assert_eq!(
            tx.search_filter_set(&table, std::slice::from_ref(&filter))
                .unwrap(),
            None,
            "{filter:?}"
        );
    }
}

#[test]
fn narrowed_requests_answer_like_unnarrowed_ones() {
    let directory = tempfile::tempdir().unwrap();
    let db = items(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                read: true,
                using: Some(Expr::eq(
                    Expr::column("cat"),
                    Expr::Literal(text_value("c1")),
                )),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grant").unwrap();
    let twin = |filter: &SearchFilter| {
        let rename = |field: &str| format!("{field}2");
        match filter.clone() {
            SearchFilter::Equals { field, value } => SearchFilter::Equals {
                field: rename(&field),
                value,
            },
            SearchFilter::In { field, values } => SearchFilter::In {
                field: rename(&field),
                values,
            },
            SearchFilter::Range {
                field,
                lower,
                upper,
            } => SearchFilter::Range {
                field: rename(&field),
                lower,
                upper,
            },
        }
    };
    let int = |n: i64, inclusive: bool| Some((Value::Int(n), inclusive));
    let filters = [
        equals("cat", text_value("c2")),
        equals("cat", text_value("absent")),
        SearchFilter::In {
            field: "cat".into(),
            values: vec![text_value("c0"), text_value("c4")],
        },
        equals("n", Value::Int(3)),
        range("n", int(-2, true), int(3, false)),
        range("n", None, int(-4, true)),
        // Not exactly the column's type: unnarrowed on both sides, same outcome.
        equals("n", cents(300)),
        equals("n", text_value("3")),
    ];
    for principal in ["admin", "filtered"] {
        let session = if principal == "admin" {
            db.admin_session("t")
        } else {
            db.session(principal, "t")
        };
        let mut tx = db.begin(&session).unwrap();
        if principal == "admin" {
            tx.insert("docs", item(200)).unwrap();
            tx.delete("docs", &vec![Value::Int(9)]).unwrap();
        }
        for query in [
            "cotton",
            "\"cotton linen\"",
            "cotton OR linen",
            "cot*",
            "cotton NOT linen",
            "NOT cotton",
        ] {
            for filter in &filters {
                let mut narrowed = request(query);
                narrowed.filters = vec![filter.clone(), range("id", int(3, true), None)];
                narrowed.facets = vec![SearchFacet::Terms {
                    field: "cat".into(),
                    size: 10,
                }];
                narrowed.stats = vec!["n".into()];
                let mut reference = narrowed.clone();
                reference.filters[0] = twin(filter);
                let label = format!("{principal} {query} {filter:?}");
                match (tx.search_request(&narrowed), tx.search_request(&reference)) {
                    (Ok(a), Ok(b)) => {
                        let hits = |r: &SearchResponse| {
                            r.hits
                                .iter()
                                .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
                                .collect::<Vec<_>>()
                        };
                        assert_eq!(hits(&a), hits(&b), "{label}");
                        assert_eq!(a.total, b.total, "{label}");
                        assert_eq!(a.facets, b.facets, "{label}");
                        assert_eq!(a.stats, b.stats, "{label}");
                        assert_eq!(a.provenance, b.provenance, "{label}");
                    }
                    (Err(a), Err(b)) => assert_eq!(a, b, "{label}"),
                    (a, b) => panic!(
                        "{label}: {:?} vs {:?}",
                        a.map(|r| r.total),
                        b.map(|r| r.total)
                    ),
                }
            }
        }
    }
    // A phrase never matches across fields, on the merged path as on the reference scan.
    let phrased = Database::memory().unwrap();
    let mut tx = phrased.begin(&phrased.admin_session("t")).unwrap();
    let column = |name: &str| Column {
        name: name.into(),
        data_type: if name == "id" {
            DataType::Int
        } else {
            DataType::Text
        },
        nullable: false,
    };
    tx.create_table(Table::new(
        "docs",
        vec![column("id"), column("title"), column("body")],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.create_search_index(
        "docs",
        SearchIndex::new("text", [("title".into(), 2.0), ("body".into(), 1.0)]),
    )
    .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = phrased.begin(&phrased.admin_session("t")).unwrap();
    for (id, title, body) in [
        (0, "cotton", "linen"),
        (1, "wool", "cotton linen"),
        (2, "cotton linen", "wool"),
        (3, "linen", "cotton"),
        (4, "cotton wool", "wool linen"),
    ] {
        tx.insert(
            "docs",
            Row::from([
                ("id".into(), Value::Int(id)),
                ("title".into(), text_value(title)),
                ("body".into(), text_value(body)),
            ]),
        )
        .unwrap();
    }
    for query in [
        "\"cotton linen\"",
        "\"cotton linen\"~1",
        "\"cotton linen\" OR wool",
    ] {
        let (fast, postings) = tx
            .search_inner("docs", "text", query, usize::MAX, false, &[], false, true)
            .unwrap();
        let (reference, _) = tx
            .search_inner("docs", "text", query, usize::MAX, true, &[], false, true)
            .unwrap();
        assert!(postings, "{query}");
        let shape = |results: &SearchResults| {
            let mut hits: Vec<_> = results
                .hits
                .iter()
                .map(|hit| (format!("{:?}", hit.key), hit.score.to_bits()))
                .collect();
            hits.sort();
            hits
        };
        assert_eq!(shape(&fast), shape(&reference), "{query}");
    }
    let (fast, _) = tx
        .search_inner(
            "docs",
            "text",
            "\"cotton linen\"",
            10,
            false,
            &[],
            false,
            true,
        )
        .unwrap();
    let mut found: Vec<_> = fast
        .hits
        .iter()
        .map(|hit| format!("{:?}", hit.key))
        .collect();
    found.sort();
    let expected: Vec<_> = [1, 2]
        .map(|id| format!("{:?}", vec![Value::Int(id)]))
        .into();
    assert_eq!(found, expected);
    drop(tx);

    // The narrowing is real: a filter no row satisfies leaves nothing to read or score.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut none = request("cotton OR linen");
    none.filters = vec![equals("cat", text_value("absent"))];
    assert_eq!(tx.search_request(&none).unwrap().total, 0);
}

#[test]
fn histograms_and_stats_summarize_exactly_the_filtered_matches() {
    let directory = tempfile::tempdir().unwrap();
    let db = items(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let read = AccessPolicy {
        read: true,
        ..AccessPolicy::default()
    };
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                using: Some(Expr::eq(
                    Expr::column("cat"),
                    Expr::Literal(text_value("c1")),
                )),
                ..read.clone()
            },
        )
        .unwrap();
    admin
        .grant(
            "masked",
            "t",
            "docs",
            AccessPolicy {
                denied_fields: ["n".into()].into_iter().collect(),
                ..read
            },
        )
        .unwrap();
    admin.commit("grants").unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let all = tx
        .search("docs", "text", "cotton OR linen", usize::MAX)
        .unwrap()
        .hits;
    assert!(all.len() > 30);
    let field = |hit: &SearchHit, name: &str| hit.row.values()[name].clone();

    let mut summarized = request("cotton OR linen");
    summarized.limit = Some(3);
    summarized.facets = vec![
        SearchFacet::Histogram {
            field: "n".into(),
            interval: 5,
        },
        SearchFacet::Histogram {
            field: "at".into(),
            interval: 86_400,
        },
    ];
    summarized.stats = vec!["n".into(), "price".into(), "cat".into(), "at".into()];
    let response = tx.search_request(&summarized).unwrap();
    assert_eq!(response.hits.len(), 3);

    // Buckets start at multiples of the interval, floor toward negative infinity, hold
    // every non-NULL match once, and empty buckets are absent.
    let hand = |name: &str, interval: i64| {
        let mut counts: BTreeMap<i64, u64> = BTreeMap::new();
        for hit in &all {
            let value = match field(hit, name) {
                Value::Int(value) | Value::Timestamp(value) => value,
                _ => continue,
            };
            let mut start = value / interval * interval;
            if start > value {
                start -= interval;
            }
            *counts.entry(start).or_default() += 1;
        }
        counts
    };
    let numbers = hand("n", 5);
    assert!(numbers.contains_key(&-5) && numbers.len() > 2);
    assert_eq!(
        response.facets[0].buckets,
        numbers
            .iter()
            .map(|(start, count)| FacetBucket {
                value: Value::Int(*start),
                upper: Some(Value::Int(start + 5)),
                count: *count,
            })
            .collect::<Vec<_>>()
    );
    let days = hand("at", 86_400);
    assert!(days.contains_key(&-86_400));
    assert_eq!(
        response.facets[1].buckets,
        days.iter()
            .map(|(start, count)| FacetBucket {
                value: Value::Timestamp(*start),
                upper: Some(Value::Timestamp(start + 86_400)),
                count: *count,
            })
            .collect::<Vec<_>>()
    );

    // Statistics cover every match, not the page.
    let numbers: Vec<i64> = all
        .iter()
        .filter_map(|hit| match field(hit, "n") {
            Value::Int(n) => Some(n),
            _ => None,
        })
        .collect();
    assert!(numbers.len() < all.len());
    assert_eq!(
        response.stats[0],
        FieldStats {
            field: "n".into(),
            count: numbers.len() as u64,
            min: Value::Int(*numbers.iter().min().unwrap()),
            max: Value::Int(*numbers.iter().max().unwrap()),
            sum: Value::Int(numbers.iter().sum()),
        }
    );
    let ids: Vec<i128> = all
        .iter()
        .map(|hit| match hit.key[0] {
            Value::Int(id) => i128::from(id),
            _ => unreachable!(),
        })
        .collect();
    let price = &response.stats[1];
    assert_eq!(price.count as usize, all.len());
    assert_eq!(price.min, cents(ids.iter().min().unwrap() * 25));
    assert_eq!(price.max, cents(ids.iter().max().unwrap() * 25));
    assert!(
        price
            .sum
            .compare(&cents(ids.iter().sum::<i128>() * 25))
            .unwrap()
            .is_eq()
    );
    // A text column has an order but no sum.
    let cats: BTreeSet<String> = all
        .iter()
        .filter_map(|hit| match field(hit, "cat") {
            Value::Text(cat) => Some(cat),
            _ => None,
        })
        .collect();
    assert_eq!(response.stats[2].min, text_value(cats.first().unwrap()));
    assert_eq!(response.stats[2].max, text_value(cats.last().unwrap()));
    assert_eq!(response.stats[2].sum, Value::Null);
    assert_eq!(response.stats[3].sum, Value::Null);

    // Filters narrow the summaries with the hits; no match leaves NULLs and a zero count.
    let mut filtered = summarized.clone();
    filtered.filters = vec![equals("cat", text_value("c1"))];
    let narrowed = tx.search_request(&filtered).unwrap();
    let kept: Vec<i64> = all
        .iter()
        .filter(|hit| field(hit, "cat") == text_value("c1"))
        .filter_map(|hit| match field(hit, "n") {
            Value::Int(n) => Some(n),
            _ => None,
        })
        .collect();
    assert!(!kept.is_empty() && kept.len() < numbers.len());
    assert_eq!(narrowed.stats[0].count as usize, kept.len());
    assert_eq!(narrowed.stats[0].sum, Value::Int(kept.iter().sum()));
    assert_eq!(
        narrowed.facets[0]
            .buckets
            .iter()
            .map(|b| b.count)
            .sum::<u64>() as usize,
        kept.len()
    );
    let mut empty = summarized.clone();
    empty.query = "zzzz".into();
    let nothing = tx.search_request(&empty).unwrap();
    assert!(nothing.facets[0].buckets.is_empty());
    assert_eq!(
        nothing.stats[0],
        FieldStats {
            field: "n".into(),
            count: 0,
            min: Value::Null,
            max: Value::Null,
            sum: Value::Null,
        }
    );

    // A caller under a row condition summarizes only the rows it may see.
    let mut restricted = db.begin(&db.session("filtered", "t")).unwrap();
    let visible = restricted.search_request(&summarized).unwrap();
    assert_eq!(visible.stats[0], narrowed.stats[0]);
    assert_eq!(visible.facets, narrowed.facets);
    // A denied field can be neither summarized nor bucketed.
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert_eq!(
        masked.search_request(&summarized).unwrap_err(),
        Error::Denied
    );
    let mut only_stats = request("cotton");
    only_stats.stats = vec!["n".into()];
    assert_eq!(
        masked.search_request(&only_stats).unwrap_err(),
        Error::Denied
    );

    // Rejected shapes.
    let with_facet = |facet: SearchFacet| {
        let mut bad = request("cotton");
        bad.facets = vec![facet];
        bad
    };
    for (bad, unsupported) in [
        (
            with_facet(SearchFacet::Histogram {
                field: "n".into(),
                interval: 0,
            }),
            false,
        ),
        (
            with_facet(SearchFacet::Histogram {
                field: "n".into(),
                interval: -5,
            }),
            false,
        ),
        (
            with_facet(SearchFacet::Histogram {
                field: "cat".into(),
                interval: 5,
            }),
            true,
        ),
        (
            with_facet(SearchFacet::Histogram {
                field: "price".into(),
                interval: 5,
            }),
            true,
        ),
        (
            with_facet(SearchFacet::Histogram {
                field: "nope".into(),
                interval: 5,
            }),
            true,
        ),
    ] {
        let error = tx.search_request(&bad).unwrap_err();
        assert_eq!(
            matches!(error, Error::Unsupported(_)),
            unsupported,
            "{error:?}"
        );
    }
    let mut unknown = request("cotton");
    unknown.stats = vec!["nope".into()];
    assert!(matches!(
        tx.search_request(&unknown).unwrap_err(),
        Error::Validation(_)
    ));
    // More buckets than the bound is an error, never a truncated histogram.
    for id in 300..1_400i64 {
        let mut row = item(id);
        row.insert("title".into(), text_value("cotton"));
        row.insert("n".into(), Value::Int(id));
        row.insert("n2".into(), Value::Int(id));
        tx.insert("docs", row).unwrap();
    }
    assert!(matches!(
        tx.search_request(&with_facet(SearchFacet::Histogram {
            field: "n".into(),
            interval: 1,
        }))
        .unwrap_err(),
        Error::ResourceLimit(_)
    ));
    // A sum that does not fit is an error, never a wrapped or rounded total.
    for id in [2_000, 2_001] {
        let mut row = item(id);
        row.insert("title".into(), text_value("overflowing"));
        row.insert("n".into(), Value::Int(i64::MAX));
        row.insert("n2".into(), Value::Int(i64::MAX));
        tx.insert("docs", row).unwrap();
    }
    let mut overflow = request("overflowing");
    overflow.stats = vec!["n".into()];
    assert!(tx.search_request(&overflow).is_err());
}

#[test]
fn suggestions_count_authorized_rows_and_agree_with_the_scan() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let read = AccessPolicy {
        read: true,
        ..AccessPolicy::default()
    };
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                using: Some(Expr::eq(
                    Expr::column("kind"),
                    Expr::Literal(text_value("k1")),
                )),
                ..read.clone()
            },
        )
        .unwrap();
    admin
        .grant(
            "masked",
            "t",
            "docs",
            AccessPolicy {
                denied_fields: ["body".into()].into_iter().collect(),
                ..read
            },
        )
        .unwrap();
    admin.commit("grants").unwrap();

    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    // Own uncommitted writes count: id 1 is kind k1, id 0 was kind k0.
    let mut zebra = document(1);
    zebra.insert("id".into(), Value::Int(500));
    zebra.insert("title".into(), text_value("Zebra zebra cotton"));
    tx.insert("docs", zebra).unwrap();
    let mut hidden = document(3);
    hidden.insert("id".into(), Value::Int(501));
    hidden.insert("title".into(), text_value("zeppelin"));
    tx.insert("docs", hidden).unwrap();
    tx.delete("docs", &vec![Value::Int(2)]).unwrap();

    // A hand count: rows whose chosen fields hold a word starting with the prefix.
    let rows = tx.scan("docs").unwrap().rows;
    let hand = |fields: &[&str], prefix: &str| {
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for row in &rows {
            let mut held = BTreeSet::new();
            for field in fields {
                if let Value::Text(text) = &row.values()[*field] {
                    held.extend(
                        text.split_whitespace()
                            .map(str::to_lowercase)
                            .filter(|word| word.starts_with(prefix) && word != "the"),
                    );
                }
            }
            for word in held {
                *counts.entry(word).or_default() += 1;
            }
        }
        let mut expected: Vec<_> = counts
            .into_iter()
            .map(|(term, documents)| SearchSuggestion { term, documents })
            .collect();
        expected.sort_by(|a, b| {
            b.documents
                .cmp(&a.documents)
                .then_with(|| a.term.cmp(&b.term))
        });
        expected
    };
    for (field, fields) in [
        (None, &["title", "body"][..]),
        (Some("title"), &["title"][..]),
        (Some("body"), &["body"][..]),
    ] {
        for prefix in ["c", "co", "cot", "cotton", "w", "z", "ze", "t", "th", "q"] {
            let fast = tx
                .search_suggest_inner("docs", "text", field, prefix, 100, false)
                .unwrap();
            let reference = tx
                .search_suggest_inner("docs", "text", field, prefix, 100, true)
                .unwrap();
            assert_eq!(fast, reference, "{field:?} {prefix}");
            assert_eq!(fast, hand(fields, prefix), "{field:?} {prefix}");
        }
    }
    // Case is the index's, the limit truncates after ordering, the stop word is absent.
    assert_eq!(
        tx.search_suggest("docs", "text", None, " COT ", 1).unwrap(),
        hand(&["title", "body"], "cot")[..1]
    );
    assert_eq!(
        tx.search_suggest("docs", "text", Some("title"), "ze", 10)
            .unwrap(),
        [
            SearchSuggestion {
                term: "zebra".into(),
                documents: 1
            },
            SearchSuggestion {
                term: "zeppelin".into(),
                documents: 1
            }
        ]
    );
    assert!(
        tx.search_suggest("docs", "text", None, "the", 10)
            .unwrap()
            .is_empty()
    );
    tx.commit("writes").unwrap();

    // A caller under a row condition is offered only terms of rows it may read.
    let mut restricted = db.begin(&db.session("filtered", "t")).unwrap();
    assert_eq!(
        restricted
            .search_suggest("docs", "text", None, "ze", 10)
            .unwrap(),
        [SearchSuggestion {
            term: "zebra".into(),
            documents: 1
        }]
    );
    let visible = restricted
        .search_suggest("docs", "text", None, "c", 100)
        .unwrap();
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let everything = admin
        .search_suggest("docs", "text", None, "c", 100)
        .unwrap();
    assert!(!visible.is_empty());
    for suggestion in &visible {
        let all = everything
            .iter()
            .find(|other| other.term == suggestion.term)
            .unwrap();
        assert!(suggestion.documents <= all.documents);
    }
    assert!(
        visible.iter().map(|s| s.documents).sum::<u64>()
            < everything.iter().map(|s| s.documents).sum::<u64>()
    );

    // Refusals: denied index field, no grant, unknown names and out-of-bound shapes.
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert_eq!(
        masked
            .search_suggest("docs", "text", Some("title"), "c", 10)
            .unwrap_err(),
        Error::Denied
    );
    let mut stranger = db.begin(&db.session("stranger", "t")).unwrap();
    for index in ["text", "missing"] {
        assert_eq!(
            stranger
                .search_suggest("docs", index, None, "c", 10)
                .unwrap_err(),
            Error::Denied
        );
    }
    assert_eq!(
        admin
            .search_suggest("docs", "missing", None, "c", 10)
            .unwrap_err(),
        Error::NotFound
    );
    for (field, prefix, limit) in [
        (Some("kind"), "c", 10),
        (None, "", 10),
        (None, "   ", 10),
        (None, "two words", 10),
    ] {
        assert!(matches!(
            admin
                .search_suggest("docs", "text", field, prefix, limit)
                .unwrap_err(),
            Error::Validation(_)
        ));
    }
    for limit in [0, 101] {
        assert!(matches!(
            admin
                .search_suggest("docs", "text", None, "c", limit)
                .unwrap_err(),
            Error::ResourceLimit(_)
        ));
    }

    // Folding analyzers complete an unaccented prefix; terms come back as indexed.
    let folded = corpus(
        "english_v1",
        &["Café crème", "cafés running", "Cab"],
        |_| {},
    );
    let mut tx = folded.begin(&folded.admin_session("t")).unwrap();
    let terms = |tx: &mut Transaction, prefix: &str| {
        let fast = tx
            .search_suggest_inner("docs", "text", None, prefix, 10, false)
            .unwrap();
        let reference = tx
            .search_suggest_inner("docs", "text", None, prefix, 10, true)
            .unwrap();
        assert_eq!(fast, reference, "{prefix}");
        fast.into_iter()
            .map(|s| (s.term, s.documents))
            .collect::<Vec<_>>()
    };
    assert_eq!(terms(&mut tx, "CAF"), [("cafe".to_string(), 2)]);
    assert_eq!(
        terms(&mut tx, "ca"),
        [("cafe".to_string(), 2), ("cab".to_string(), 1)]
    );
    assert_eq!(terms(&mut tx, "run"), [("run".to_string(), 1)]);
}

// ---- Stored search settings --------------------------------------------------------

/// Replaces the fixture index's settings, starting from the defaults.
fn configure(tx: &mut Transaction, adjust: impl FnOnce(&mut SearchSettings)) {
    let mut settings = SearchSettings::default();
    adjust(&mut settings);
    tx.update_search_settings("docs", "text", settings).unwrap();
}

fn keys(response: &SearchResponse) -> Vec<i64> {
    response
        .hits
        .iter()
        .map(|found| match found.hit.key[0] {
            Value::Int(id) => id,
            _ => unreachable!(),
        })
        .collect()
}

/// Hit ids of a structured request, in ranked order.
fn ranked(db: &Database, query: &str) -> Vec<i64> {
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    keys(&tx.search_request(&request(query)).unwrap())
}

/// A two-field corpus with a number to rank by and a nullable brand to fold by.
fn shop(rows: &[(&str, &str, Option<i64>, Option<&str>)], settings: SearchSettings) -> Database {
    let db = Database::memory().unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let column = |name: &str, data_type, nullable| Column {
        name: name.into(),
        data_type,
        nullable,
    };
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int, false),
            column("title", DataType::Text, false),
            column("body", DataType::Text, false),
            column("rank", DataType::Int, true),
            column("brand", DataType::Text, true),
        ],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    let mut index = SearchIndex::new("text", [("title".into(), 1.0), ("body".into(), 1.0)]);
    index.settings = settings;
    tx.create_search_index("docs", index).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    for (id, (title, body, rank, brand)) in rows.iter().enumerate() {
        tx.insert(
            "docs",
            Row::from([
                ("id".into(), Value::Int(id as i64)),
                ("title".into(), text_value(title)),
                ("body".into(), text_value(body)),
                ("rank".into(), rank.map_or(Value::Null, Value::Int)),
                ("brand".into(), brand.map_or(Value::Null, text_value)),
            ]),
        )
        .unwrap();
    }
    tx.commit("rows").unwrap();
    db
}

fn rules(ranking: &[RankingRule]) -> SearchSettings {
    SearchSettings {
        ranking: ranking.to_vec(),
        ..SearchSettings::default()
    }
}

#[test]
fn settings_default_to_todays_behaviour() {
    // A definition written before settings existed decodes to the defaults.
    let old: SearchIndex = serde_json::from_str(
        r#"{"name":"text","fields":{"title":1.0},"stop_words":[],"k1":1.2,"b":0.75}"#,
    )
    .unwrap();
    assert_eq!(old.settings, SearchSettings::default());

    // With default settings a structured request answers exactly like the plain search.
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    for query in QUERIES {
        let plain = tx.search("docs", "text", query, usize::MAX).unwrap();
        let mut all = request(query);
        all.limit = Some(1_000);
        let structured = tx.search_request(&all).unwrap();
        let shape = |hits: Vec<&SearchHit>| {
            hits.into_iter()
                .map(|hit| (hit.key.clone(), hit.score.to_bits()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shape(plain.hits.iter().collect()),
            shape(structured.hits.iter().map(|found| &found.hit).collect()),
            "{query}"
        );
    }
}

#[test]
fn updating_settings_rewrites_no_record_and_no_posting() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "reader",
            "t",
            "docs",
            AccessPolicy {
                read: true,
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grant").unwrap();

    let wanted = SearchSettings {
        facets: vec![FacetSetting {
            field: "kind".into(),
            kind: FacetKind::Terms,
            size: 5,
            order: FacetOrder::Alpha,
        }],
        typo: TypoTolerance {
            enabled: true,
            exempt_words: ["Cotton".into()].into_iter().collect(),
            ..TypoTolerance::default()
        },
        prefix: PrefixMode::Last,
        ranking: vec![RankingRule::Typo, RankingRule::Score],
        default_limit: Some(20),
        ..SearchSettings::default()
    };
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let records = tx.working.records.clone();
    let access = tx.working.access.clone();
    let stats = tx.working.text_stats.clone();
    tx.update_search_settings("docs", "text", wanted.clone())
        .unwrap();
    assert!(tx.working.records.ptr_eq(&records));
    assert_eq!(tx.working.access, access);
    assert_eq!(tx.working.text_stats, stats);
    assert!(tx.writes.is_empty());
    // Exempt words are stored as the index analyzes them.
    let stored = tx.table("docs").unwrap().search[0].settings.clone();
    assert_eq!(
        stored.typo.exempt_words,
        ["cotton".to_string()].into_iter().collect()
    );

    tx.commit("settings").unwrap();

    // A rejected update leaves the catalog as it was, and an unknown index is not found.
    let mut invalid = wanted.clone();
    invalid.default_limit = Some(0);
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert!(matches!(
        tx.update_search_settings("docs", "text", invalid),
        Err(Error::Validation(_))
    ));
    assert_eq!(tx.table("docs").unwrap().search[0].settings, stored);
    drop(tx);
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(
        tx.update_search_settings("docs", "missing", wanted.clone())
            .unwrap_err(),
        Error::NotFound
    );
    drop(tx);

    let mut reader = db.begin(&db.session("reader", "t")).unwrap();
    assert_eq!(
        reader
            .update_search_settings("docs", "text", wanted)
            .unwrap_err(),
        Error::Denied
    );
    drop(reader);
    drop(db);
    // Settings are catalog state: they survive a reopen and the index still agrees.
    let db = Database::open(directory.path(), [31; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(tx.table("docs").unwrap().search[0].settings, stored);
    assert!(assert_paths_agree(&mut tx, true) > 0);
    db.check_integrity().unwrap();
}

#[test]
fn settings_validation_rejects_every_out_of_bound_field() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let facet = |field: &str, kind, size| FacetSetting {
        field: field.into(),
        kind,
        size,
        order: FacetOrder::Count,
    };
    let rank = |field: &str| CustomRank {
        field: field.into(),
        descending: false,
    };
    type Adjust = Box<dyn Fn(&mut SearchSettings)>;
    let cases: Vec<(&str, Adjust)> = vec![
        (
            "unknown facet column",
            Box::new(move |s| s.facets = vec![facet("nope", FacetKind::Terms, 10)]),
        ),
        (
            "facet twice",
            Box::new(move |s| s.facets = vec![facet("kind", FacetKind::Terms, 10); 2]),
        ),
        (
            "facet size zero",
            Box::new(move |s| s.facets = vec![facet("kind", FacetKind::Terms, 0)]),
        ),
        (
            "facet size large",
            Box::new(move |s| s.facets = vec![facet("kind", FacetKind::Terms, 1_001)]),
        ),
        (
            "histogram on text",
            Box::new(move |s| {
                s.facets = vec![facet("kind", FacetKind::Histogram { interval: 5 }, 10)]
            }),
        ),
        (
            "histogram interval",
            Box::new(move |s| {
                s.facets = vec![facet("id", FacetKind::Histogram { interval: 0 }, 10)]
            }),
        ),
        ("typo length zero", Box::new(|s| s.typo.min_len_one = 0)),
        (
            "typo lengths reversed",
            Box::new(|s| s.typo.min_len_one = 9),
        ),
        ("typo length large", Box::new(|s| s.typo.min_len_two = 65)),
        (
            "typo field outside index",
            Box::new(|s| {
                s.typo.disabled_fields.insert("kind".into());
            }),
        ),
        (
            "exempt phrase",
            Box::new(|s| {
                s.typo.exempt_words.insert("two words".into());
            }),
        ),
        (
            "rule twice",
            Box::new(|s| s.ranking = vec![RankingRule::Typo, RankingRule::Typo]),
        ),
        (
            "attribute outside index",
            Box::new(|s| s.attribute_order = vec!["kind".into()]),
        ),
        (
            "attribute twice",
            Box::new(|s| s.attribute_order = vec!["title".into(), "title".into()]),
        ),
        (
            "custom rank unknown",
            Box::new(move |s| s.custom_ranking = vec![rank("nope")]),
        ),
        (
            "custom rank twice",
            Box::new(move |s| s.custom_ranking = vec![rank("id"), rank("id")]),
        ),
        (
            "custom rank many",
            Box::new(move |s| s.custom_ranking = vec![rank("id"); 9]),
        ),
        (
            "distinct unknown",
            Box::new(|s| s.distinct = Some("nope".into())),
        ),
        (
            "snippet outside index",
            Box::new(|s| {
                s.snippets.insert("kind".into(), 10);
            }),
        ),
        (
            "snippet zero words",
            Box::new(|s| {
                s.snippets.insert("title".into(), 0);
            }),
        ),
        (
            "snippet many words",
            Box::new(|s| {
                s.snippets.insert("title".into(), 201);
            }),
        ),
        ("page zero", Box::new(|s| s.default_limit = Some(0))),
        ("page large", Box::new(|s| s.default_limit = Some(1_001))),
        (
            "highlight outside index",
            Box::new(|s| s.default_highlight = vec!["kind".into()]),
        ),
        (
            "highlight twice",
            Box::new(|s| s.default_highlight = vec!["title".into(); 2]),
        ),
    ];
    for (name, adjust) in cases {
        let mut settings = SearchSettings::default();
        adjust(&mut settings);
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        assert!(
            matches!(
                tx.update_search_settings("docs", "text", settings.clone()),
                Err(Error::Validation(_))
            ),
            "{name}"
        );
        // The same bounds hold when an index is created with settings.
        let mut index = SearchIndex::new("other", [("title".into(), 1.0), ("body".into(), 1.0)]);
        index.settings = settings;
        assert!(tx.create_search_index("docs", index).is_err(), "{name}");
    }
}

#[test]
fn tolerant_and_prefix_queries_agree_on_both_paths() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let queries = [
        "coton",
        "cottn linen",
        "cot",
        "wov blu",
        "title:coton",
        "body:linne title:den",
        "the",
        "th",
        "cotton NOT linn",
        "\"cotton linen\"",
        "denim wo",
        "coton~0",
        "(coton OR wol) fabr",
    ];
    let mut found = 0;
    for typo in [false, true] {
        for prefix in [PrefixMode::None, PrefixMode::Last, PrefixMode::All] {
            for disabled in [false, true] {
                let mut tx = db.begin(&db.admin_session("t")).unwrap();
                configure(&mut tx, |settings| {
                    settings.typo.enabled = typo;
                    settings.prefix = prefix;
                    if disabled {
                        settings.typo.disabled_fields.insert("body".into());
                    }
                });
                for query in queries {
                    let run = |tx: &mut Transaction, reference| {
                        tx.search_inner(
                            "docs",
                            "text",
                            query,
                            usize::MAX,
                            reference,
                            &[],
                            true,
                            true,
                        )
                        .map(|(results, _)| {
                            results
                                .hits
                                .iter()
                                .map(|hit| (hit.key.clone(), hit.score.to_bits()))
                                .collect::<Vec<_>>()
                        })
                    };
                    let fast = run(&mut tx, false);
                    let reference = run(&mut tx, true);
                    assert_eq!(fast, reference, "{query} {typo} {prefix:?} {disabled}");
                    found += fast.map_or(0, |hits| hits.len());
                }
                // Settings never change what the plain search and SQL functions answer.
                assert!(assert_paths_agree(&mut tx, true) > 0);
            }
        }
    }
    assert!(found > 0);
    // The settings do what they say: a misspelling and an unfinished word both find rows.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(tx.search_request(&request("coton")).unwrap().total, 0);
    assert_eq!(tx.search_request(&request("cott")).unwrap().total, 0);
    let exact = tx.search_request(&request("cotton")).unwrap().total;
    configure(&mut tx, |settings| settings.typo.enabled = true);
    assert!(tx.search_request(&request("coton")).unwrap().total >= exact);
    configure(&mut tx, |settings| settings.prefix = PrefixMode::Last);
    assert!(tx.search_request(&request("cott")).unwrap().total > exact);
    // A trailing space ends the word, so it is no longer a prefix.
    assert_eq!(tx.search_request(&request("cott ")).unwrap().total, 0);

    // A stop word is dropped, except as the start of a word still being typed.
    let db = corpus("unicode_v1", &["theory of cloth", "cloth"], |index| {
        index.stop_words.insert("the".into());
        index.settings.prefix = PrefixMode::Last;
    });
    assert_eq!(ranked(&db, "the"), [0]);
    assert_eq!(ranked(&db, "the cloth"), [1, 0]);
    assert_eq!(ranked(&db, "cloth the"), [0]);
}

#[test]
fn typo_tolerance_spares_phrases_operators_negations_exempt_words_and_short_words() {
    let texts = ["cotton shirt", "cottan shirt", "cot", "linen shirts"];
    let db = corpus("unicode_v1", &texts, |index| {
        index.settings.typo.enabled = true;
        index.settings.typo.exempt_words.insert("shirt".into());
    });
    let found = |query: &str| {
        let mut ids = ranked(&db, query);
        ids.sort_unstable();
        ids
    };
    assert_eq!(found("cotton"), [0, 1]);
    assert_eq!(found("\"cotton\""), [0]);
    assert_eq!(found("cotton~0"), [0]);
    assert_eq!(found("cotton*"), [0]);
    assert_eq!(found("NOT cotton"), [1, 2, 3]);
    // Shorter than the one-edit length: exact only.
    assert_eq!(found("cog"), Vec::<i64>::new());
    assert_eq!(found("shirt"), [0, 1]);
    assert_eq!(found("shirts"), [0, 1, 3]);
    // The plain search never applies settings.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(
        tx.search("docs", "text", "cotton", 10).unwrap().hits.len(),
        1
    );
}

#[test]
fn field_split_is_score_neutral() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let shape = |tx: &mut Transaction| {
        tx.search_request(&request("cotton linen OR wool"))
            .unwrap()
            .hits
            .iter()
            .map(|found| (found.hit.key.clone(), found.hit.score.to_bits()))
            .collect::<Vec<_>>()
    };
    let exact = shape(&mut tx);
    // Tolerance on, but every field exact: each word is split per field and nothing else.
    configure(&mut tx, |settings| {
        settings.typo.enabled = true;
        settings.typo.disabled_fields = ["title".into(), "body".into()].into_iter().collect();
    });
    assert!(!exact.is_empty());
    assert_eq!(shape(&mut tx), exact);
}

#[test]
fn ranking_rules_order_identically_for_restricted_callers() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "filtered",
            "t",
            "docs",
            AccessPolicy {
                read: true,
                using: Some(Expr::eq(
                    Expr::column("kind"),
                    Expr::Literal(text_value("k1")),
                )),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    // Rules that read only the hit's own terms: the order cannot depend on which rows
    // the caller sees, unlike a score, whose statistics follow the visible corpus.
    configure(&mut admin, |settings| {
        settings.typo.enabled = true;
        settings.prefix = PrefixMode::Last;
        settings.ranking = vec![
            RankingRule::Typo,
            RankingRule::Attribute,
            RankingRule::Proximity,
            RankingRule::Exactness,
        ];
        settings.attribute_order = vec!["body".into(), "title".into()];
    });
    admin.commit("settings").unwrap();
    for query in ["coton line", "wool OR denim", "blue indgo fab"] {
        let mut admin = db.begin(&db.admin_session("t")).unwrap();
        let everyone = admin.search_request(&request(query)).unwrap();
        let visible: Vec<i64> = everyone
            .hits
            .iter()
            .filter(|found| found.hit.row.values()["kind"] == text_value("k1"))
            .map(|found| match found.hit.key[0] {
                Value::Int(id) => id,
                _ => unreachable!(),
            })
            .collect();
        let mut filtered = db.begin(&db.session("filtered", "t")).unwrap();
        let subset = filtered.search_request(&request(query)).unwrap();
        assert!(!visible.is_empty() && visible.len() < everyone.hits.len());
        assert_eq!(keys(&subset), visible, "{query}");
    }
}

#[test]
fn each_ranking_rule_orders_a_constructed_corpus() {
    let row = |title: &'static str, body: &'static str| (title, body, None, None);
    // Typo: the unedited word first.
    let mut typo = rules(&[RankingRule::Typo]);
    typo.typo.enabled = true;
    let db = shop(&[row("cottan", "x"), row("cotton", "x")], typo);
    assert_eq!(ranked(&db, "cotton"), [1, 0]);

    // Attribute: a match in the more important field first, in either order.
    for (order, expected) in [(["body", "title"], [1, 0]), (["title", "body"], [0, 1])] {
        let mut attribute = rules(&[RankingRule::Attribute]);
        attribute.attribute_order = order.map(String::from).to_vec();
        let db = shop(&[row("linen", "x"), row("x", "linen")], attribute);
        assert_eq!(ranked(&db, "linen"), expected);
    }

    // Proximity: words next to each other first; words in different fields are farthest.
    let db = shop(
        &[
            row("cotton", "linen"),
            row("cotton a b linen", "x"),
            row("cotton linen", "x"),
        ],
        rules(&[RankingRule::Proximity]),
    );
    assert_eq!(ranked(&db, "cotton linen"), [2, 1, 0]);

    // Exactness: a whole word before a longer word it only starts.
    let mut exact = rules(&[RankingRule::Exactness]);
    exact.prefix = PrefixMode::All;
    let db = shop(&[row("cottonwood", "x"), row("cotton", "x")], exact);
    assert_eq!(ranked(&db, "cotton"), [1, 0]);

    // Custom ranking breaks what the rules leave tied; rows without a value come last.
    for (descending, expected) in [(true, [1, 0, 2]), (false, [0, 1, 2])] {
        let mut custom = rules(&[RankingRule::Typo]);
        custom.custom_ranking = vec![CustomRank {
            field: "rank".into(),
            descending,
        }];
        let db = shop(
            &[
                ("cotton", "x", Some(1), None),
                ("cotton", "x", Some(5), None),
                ("cotton", "x", None, None),
            ],
            custom,
        );
        assert_eq!(ranked(&db, "cotton"), expected);
    }

    // Everything tied: primary key.
    let db = shop(
        &[row("cotton", "x"), row("cotton", "x"), row("cotton", "x")],
        rules(&[RankingRule::Typo, RankingRule::Exactness]),
    );
    assert_eq!(ranked(&db, "cotton"), [0, 1, 2]);
    // A field sort still overrides the rules.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut sorted = request("cotton");
    sorted.sort = Some(SearchSort::Field {
        field: "id".into(),
        descending: true,
    });
    assert_eq!(keys(&tx.search_request(&sorted).unwrap()), [2, 1, 0]);
}

#[test]
fn distinct_keeps_best_ranked_and_totals_groups() {
    let mut settings = rules(&[RankingRule::Typo]);
    settings.custom_ranking = vec![CustomRank {
        field: "rank".into(),
        descending: true,
    }];
    settings.distinct = Some("brand".into());
    let db = shop(
        &[
            ("cotton", "x", Some(1), Some("a")),
            ("cotton", "x", Some(9), Some("a")),
            ("cotton", "x", Some(5), Some("b")),
            ("cotton", "x", Some(3), None),
            ("cotton", "x", Some(2), None),
        ],
        settings,
    );
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut folded = request("cotton");
    folded.facets = vec![SearchFacet::Terms {
        field: "brand".into(),
        size: 10,
    }];
    let response = tx.search_request(&folded).unwrap();
    // The best of brand `a`, brand `b`, and both rows without a brand.
    assert_eq!(keys(&response), [1, 2, 3, 4]);
    assert_eq!(response.total, 4);
    // Facets describe the matching rows, not the folded hits.
    assert_eq!(response.facets[0].buckets[0].count, 2);

    // Paging by offset and by continuation walks the folded list once.
    let mut walked = Vec::new();
    let mut page = request("cotton");
    page.limit = Some(2);
    let first = tx.search_request(&page).unwrap();
    walked.extend(keys(&first));
    page.after = Some(first.hits[1].hit.key.clone());
    walked.extend(keys(&tx.search_request(&page).unwrap()));
    assert_eq!(walked, [1, 2, 3, 4]);
    page.after = None;
    page.offset = 2;
    assert_eq!(keys(&tx.search_request(&page).unwrap()), [3, 4]);

    // A request may turn the stored fold off, but not on without a stored column.
    let mut unfolded = request("cotton");
    unfolded.distinct = Some(false);
    assert_eq!(tx.search_request(&unfolded).unwrap().total, 5);
    configure(&mut tx, |_| {});
    let mut wanted = request("cotton");
    wanted.distinct = Some(true);
    assert!(matches!(
        tx.search_request(&wanted),
        Err(Error::Validation(_))
    ));
}

#[test]
fn configured_facets_follow_stored_options_and_authorization() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "masked",
            "t",
            "docs",
            AccessPolicy {
                read: true,
                denied_fields: ["kind".into()].into_iter().collect(),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    configure(&mut admin, |settings| {
        settings.facets = vec![
            FacetSetting {
                field: "kind".into(),
                kind: FacetKind::Terms,
                size: 2,
                order: FacetOrder::Alpha,
            },
            FacetSetting {
                field: "id".into(),
                kind: FacetKind::Histogram { interval: 50 },
                size: 10,
                order: FacetOrder::Count,
            },
        ];
    });
    admin.commit("settings").unwrap();
    let configured = |field: Option<&str>| {
        let mut wanted = request("cotton OR linen OR wool");
        wanted.facets = vec![SearchFacet::Configured {
            field: field.map(String::from),
        }];
        wanted
    };
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let all = admin.search_request(&configured(None)).unwrap();
    assert_eq!(all.facets.len(), 2);
    let values: Vec<_> = all.facets[0].buckets.iter().map(|b| &b.value).collect();
    assert_eq!(values, [&text_value("k0"), &text_value("k1")]);
    assert_eq!(all.facets[0].other_values, 1);
    assert_eq!(all.facets[1].field, "id");
    assert_eq!(
        all.facets[1].buckets.iter().map(|b| b.count).sum::<u64>(),
        all.total
    );
    // The stored facet is the explicit one with the stored options; only order differs.
    let mut explicit = configured(None);
    explicit.facets = vec![SearchFacet::Terms {
        field: "kind".into(),
        size: 3,
    }];
    let by_count = admin.search_request(&explicit).unwrap();
    for bucket in &all.facets[0].buckets {
        let same = by_count.facets[0]
            .buckets
            .iter()
            .find(|b| b.value == bucket.value);
        assert_eq!(same.unwrap().count, bucket.count);
    }
    let one = admin.search_request(&configured(Some("kind"))).unwrap();
    assert_eq!(one.facets, all.facets[..1]);
    for missing in ["title", "nope"] {
        assert!(matches!(
            admin.search_request(&configured(Some(missing))),
            Err(Error::Validation(_))
        ));
    }

    // A reader who may not read `kind`: asking for it by name is denied, asking for all
    // configured facets leaves it out, and nothing says whether it is configured.
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert_eq!(
        masked
            .search_request(&configured(Some("kind")))
            .unwrap_err(),
        Error::Denied
    );
    let visible = masked.search_request(&configured(None)).unwrap();
    assert_eq!(visible.facets.len(), 1);
    assert_eq!(visible.facets[0].field, "id");
}

#[test]
fn hidden_custom_ranking_or_distinct_field_is_denied() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let grant = |name: &str, settings: &dyn Fn(&mut SearchSettings)| {
        let mut admin = db.begin(&db.admin_session("t")).unwrap();
        admin
            .grant(
                "masked",
                "t",
                "docs",
                AccessPolicy {
                    read: true,
                    denied_fields: ["kind".into()].into_iter().collect(),
                    ..AccessPolicy::default()
                },
            )
            .unwrap();
        configure(&mut admin, settings);
        admin.commit(name).unwrap();
    };
    grant("ranking", &|settings| {
        settings.custom_ranking = vec![CustomRank {
            field: "kind".into(),
            descending: false,
        }]
    });
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert_eq!(
        masked.search_request(&request("cotton")).unwrap_err(),
        Error::Denied
    );
    // An explicit field sort does not use the custom ranking, so nothing hidden orders it.
    let mut sorted = request("cotton");
    sorted.sort = Some(SearchSort::Field {
        field: "id".into(),
        descending: false,
    });
    assert!(masked.search_request(&sorted).unwrap().total > 0);
    drop(masked);

    grant("distinct", &|settings| {
        settings.distinct = Some("kind".into())
    });
    let mut masked = db.begin(&db.session("masked", "t")).unwrap();
    assert_eq!(
        masked.search_request(&request("cotton")).unwrap_err(),
        Error::Denied
    );
    let mut unfolded = request("cotton");
    unfolded.distinct = Some(false);
    assert!(masked.search_request(&unfolded).unwrap().total > 0);
}

#[test]
fn snippets_are_bounded_windows_with_inner_highlights() {
    let text = "éa alpha beta cotton gamma delta cotton linen epsilon";
    let db = corpus("unicode_v1", &[text, "wool"], |_| {});
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut wanted = request("cotton linen OR wool");
    wanted.highlight = Some(vec!["title".into()]);
    let slice = |text: &str, start: usize, end: usize| -> String {
        text.chars().skip(start).take(end - start).collect()
    };
    for (words, expected) in [
        (3, "delta cotton linen"),
        (1, "cotton"),
        (5, "cotton gamma delta cotton linen"),
        (200, text),
    ] {
        wanted.snippets = Some([("title".into(), words)].into_iter().collect());
        let response = tx.search_request(&wanted).unwrap();
        let found = response
            .hits
            .iter()
            .find(|found| found.hit.key == vec![Value::Int(0)])
            .unwrap();
        let snippet = &found.snippets[0];
        assert_eq!(slice(text, snippet.start, snippet.end), expected, "{words}");
        // Its ranges are exactly the highlights that fall inside the window.
        let inside: Vec<_> = found.highlights[0]
            .ranges
            .iter()
            .filter(|range| range.0 >= snippet.start && range.1 <= snippet.end)
            .copied()
            .collect();
        assert_eq!(snippet.ranges, inside);
        assert!(!snippet.ranges.is_empty());
        // A text shorter than the window is returned whole.
        let short = response
            .hits
            .iter()
            .find(|found| found.hit.key == vec![Value::Int(1)])
            .unwrap();
        assert_eq!((short.snippets[0].start, short.snippets[0].end), (0, 4));
    }
    for (field, words) in [("title", 0), ("title", 201), ("id", 5)] {
        wanted.snippets = Some([(field.into(), words)].into_iter().collect());
        assert!(tx.search_request(&wanted).is_err(), "{field} {words}");
    }
}

#[test]
fn request_fields_override_stored_defaults() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut bare = request("cotton");
    bare.limit = None;
    bare.highlight = None;
    // Without a stored default a request must say how many hits it wants.
    assert!(matches!(
        tx.search_request(&bare),
        Err(Error::Validation(_))
    ));
    configure(&mut tx, |settings| {
        settings.default_limit = Some(2);
        settings.default_highlight = vec!["title".into()];
        settings.snippets.insert("body".into(), 3);
    });
    let stored = tx.search_request(&bare).unwrap();
    assert_eq!(stored.hits.len(), 2);
    assert!(stored.total > 2);
    assert_eq!(stored.hits[0].highlights.len(), 1);
    assert_eq!(stored.hits[0].highlights[0].field, "title");
    assert_eq!(stored.hits[0].snippets.len(), 1);
    assert_eq!(stored.hits[0].snippets[0].field, "body");

    let mut explicit = bare.clone();
    explicit.limit = Some(1);
    explicit.highlight = Some(vec![]);
    explicit.snippets = Some(BTreeMap::new());
    let overridden = tx.search_request(&explicit).unwrap();
    assert_eq!(overridden.hits.len(), 1);
    assert!(overridden.hits[0].highlights.is_empty());
    assert!(overridden.hits[0].snippets.is_empty());
    explicit.limit = Some(0);
    assert!(tx.search_request(&explicit).unwrap().hits.is_empty());
}

#[test]
fn default_sort_applies_and_request_overrides() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let by_score = keys(&tx.search_request(&request("cotton OR linen")).unwrap());
    let mut explicit = request("cotton OR linen");
    explicit.sort = Some(SearchSort::Field {
        field: "kind".into(),
        descending: true,
    });
    let by_kind = keys(&tx.search_request(&explicit).unwrap());
    assert_ne!(by_score, by_kind);

    configure(&mut tx, |settings| {
        settings.default_sort = Some(CustomRank {
            field: "kind".into(),
            descending: true,
        });
    });
    // A request that names no order follows the index; one that names the score gets it.
    assert_eq!(
        keys(&tx.search_request(&request("cotton OR linen")).unwrap()),
        by_kind
    );
    let mut scored = request("cotton OR linen");
    scored.sort = Some(SearchSort::Score);
    assert_eq!(keys(&tx.search_request(&scored).unwrap()), by_score);

    // The default must name an orderable column of the table.
    let unknown = SearchSettings {
        default_sort: Some(CustomRank {
            field: "missing".into(),
            descending: false,
        }),
        ..SearchSettings::default()
    };
    assert!(matches!(
        tx.update_search_settings("docs", "text", unknown),
        Err(Error::Validation(_))
    ));
}

#[test]
fn proximity_is_the_smallest_gap_and_its_work_is_linear_in_the_row() {
    let index = SearchIndex::new("text", [("title".into(), 1.0)]);
    let term = |word: &str, slot| SearchTerm {
        slot,
        ..SearchTerm::exact(None, word.into())
    };
    let terms = [term("a", 0), term("b", 1)];
    let row = |a: Vec<usize>, b: Vec<usize>| {
        let mut derived = Derived::default();
        derived.terms.insert(
            "text:title".into(),
            [("a".to_string(), a), ("b".to_string(), b)].into(),
        );
        derived
    };
    let priority = ["title".to_string()];
    // The merged answer equals the gap over every pair of positions, in any order.
    let cases: [(Vec<usize>, Vec<usize>); 4] = [
        (vec![0, 40, 90], vec![43, 7, 200]),
        (vec![5], vec![5]),
        (vec![100], vec![0, 1, 2]),
        (vec![3, 30], vec![20]),
    ];
    for (a, b) in cases {
        let brute = a
            .iter()
            .flat_map(|x| b.iter().map(move |y| x.abs_diff(*y)))
            .min()
            .unwrap()
            .min(8);
        let (signals, _) =
            search::rank_signals(&index, &priority, &terms, &row(a.clone(), b.clone()));
        assert_eq!(signals.proximity as usize, brute, "{a:?} {b:?}");
    }
    // Two words repeated 10,000 times each cost about their count, not its square.
    let (_, work) = search::rank_signals(
        &index,
        &priority,
        &terms,
        &row(
            (0..20_000).step_by(2).collect(),
            (1..20_000).step_by(2).collect(),
        ),
    );
    assert!(work < 100_000, "{work}");
}

/// A structured request answered from postings keeps only the page as built rows, counts
/// the other matches, and reads filter, facet, statistic and sort columns from the stored
/// records. A session with a row condition that every row passes is answered by the scan
/// instead and builds every row, so the two must return the same response.
#[test]
fn a_request_answered_from_postings_equals_the_same_request_answered_by_the_scan() {
    let directory = tempfile::tempdir().unwrap();
    let db = items(directory.path());
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "scanner",
            "t",
            "docs",
            AccessPolicy {
                read: true,
                using: Some(Expr::Binary {
                    left: Box::new(Expr::column("id")),
                    op: BinaryOp::Ge,
                    right: Box::new(Expr::Literal(Value::Int(0))),
                }),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("scanner").unwrap();
    let (first, second) = (WORDS[0], WORDS[1]);
    let mut requests = Vec::new();
    for query in [
        first.to_owned(),
        format!("{first} OR {second}"),
        format!("{first} {second}"),
        format!("\"{first} {second}\""),
        format!("{first} NOT {second}"),
        format!("{}*", &first[..2]),
    ] {
        // Page only: nothing but the best hits is needed.
        for (offset, limit) in [(0, 5), (3, 4), (0, 1_000), (500, 10)] {
            let mut paged = request(&query);
            (paged.offset, paged.limit) = (offset, Some(limit));
            requests.push(paged);
        }
        // Every match is needed: filters, counts, statistics, another order, a cursor.
        let mut filtered = request(&query);
        filtered.limit = Some(7);
        filtered.filters = vec![SearchFilter::Equals {
            field: "cat".into(),
            value: text_value("c1"),
        }];
        requests.push(filtered.clone());
        let mut counted = request(&query);
        counted.limit = Some(3);
        counted.facets = vec![
            SearchFacet::Terms {
                field: "cat".into(),
                size: 3,
            },
            SearchFacet::Terms {
                field: "n".into(),
                size: 50,
            },
            SearchFacet::Histogram {
                field: "n".into(),
                interval: 4,
            },
        ];
        counted.stats = vec!["n".into(), "price".into()];
        requests.push(counted.clone());
        counted.filters = filtered.filters.clone();
        requests.push(counted);
        let mut sorted = request(&query);
        (sorted.offset, sorted.limit) = (2, Some(6));
        sorted.sort = Some(SearchSort::Field {
            field: "n".into(),
            descending: true,
        });
        requests.push(sorted);
    }
    let answer = |session: &Session, request: &SearchRequest| {
        let mut tx = db.begin(session).unwrap();
        let response = tx.search_request(request).unwrap();
        let hits: Vec<_> = response
            .hits
            .iter()
            .map(|hit| (hit.hit.key.clone(), hit.hit.score, hit.hit.row.values()))
            .collect();
        (
            hits,
            response.total,
            format!("{:?}", response.facets),
            format!("{:?}", response.stats),
        )
    };
    let (postings, scan) = (db.admin_session("t"), db.session("scanner", "t"));
    let mut nonempty = 0;
    for request in &requests {
        let expected = answer(&scan, request);
        assert_eq!(answer(&postings, request), expected, "{request:?}");
        nonempty += usize::from(expected.1 > 0);
        // A page never carries a row that was left unbuilt.
        assert!(expected.0.iter().all(|(_, _, row)| row.len() == 8));
    }
    assert!(
        nonempty > requests.len() / 2,
        "the fixture must exercise real matches"
    );
    // Continuing after a key reads every match on both paths as well.
    let mut cursor = request(first);
    cursor.limit = Some(4);
    let page = answer(&postings, &cursor);
    cursor.after = Some(page.0[1].0.clone());
    assert_eq!(answer(&postings, &cursor), answer(&scan, &cursor));
}

#[test]
fn every_posting_a_search_copies_is_charged_as_work() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    for (query, words) in [
        ("cotton", &["cotton"][..]),
        ("body:wo*", &["wool", "woven"]),
    ] {
        let copied: u64 = tx
            .working
            .totals
            .impacts
            .iter()
            .filter(|(entry, _)| {
                words.iter().any(|word| {
                    entry.ends_with(&format!(":body:{word}"))
                        || (query == "cotton" && entry.ends_with(&format!(":title:{word}")))
                })
            })
            .map(|(_, records)| records.len() as u64)
            .sum();
        assert!(copied > 0, "{query} must match postings");
        let before = tx.work;
        let (_, postings) = tx
            .search_inner("docs", "text", query, 5, false, &[], false, true)
            .unwrap();
        assert!(postings, "{query} must use postings");
        assert!(
            tx.work - before >= copied,
            "{query}: charged {} for {copied} copied postings",
            tx.work - before
        );
    }
}

#[test]
fn page_rows_built_from_postings_equal_point_reads_over_runs_and_later_writes() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let admin = db.admin_session("t");
    // The documents move into a run on disk; later writes and deletes sit above it.
    db.checkpoint(&admin).unwrap();
    let mut tx = db.begin(&admin).unwrap();
    for id in (0..150).step_by(5) {
        let mut row = document(id);
        row.insert(
            "title".into(),
            Value::Text(format!("cotton rewritten {id}")),
        );
        tx.put("docs", row).unwrap();
    }
    for id in (1..150).step_by(11) {
        tx.delete("docs", &vec![Value::Int(id)]).unwrap();
    }
    tx.commit("rewrite").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    // And one write inside the reading transaction itself.
    let mut row = document(3);
    row.insert("title".into(), Value::Text("cotton seen only here".into()));
    tx.put("docs", row).unwrap();
    let mut filtered = request("cotton");
    filtered.limit = Some(40);
    filtered.filters = vec![SearchFilter::Equals {
        field: "kind".into(),
        value: text_value("k0"),
    }];
    let mut faceted = request("cotton");
    faceted.limit = Some(40);
    faceted.facets = vec![SearchFacet::Terms {
        field: "kind".into(),
        size: 3,
    }];
    for request in [request("cotton"), filtered, faceted] {
        let response = tx.search_request(&request).unwrap();
        assert!(!response.hits.is_empty());
        for hit in response.hits {
            let read = tx.get("docs", &hit.hit.key).unwrap().unwrap();
            assert_eq!(hit.hit.row.values(), read.values(), "{:?}", hit.hit.key);
        }
    }
}

/// Facet columns of every kind a code covers or leaves out: short and long text, Null, an
/// integer with more than 64 distinct values, booleans, timestamps and arrays.
fn tagged(path: &std::path::Path) -> Database {
    let db = Database::open(path, [43; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let column = |name: &str, data_type, nullable| Column {
        name: name.into(),
        data_type,
        nullable,
    };
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int, false),
            column("title", DataType::Text, false),
            column("tag", DataType::Text, true),
            column("n", DataType::Int, true),
            column("flag", DataType::Bool, true),
            column("at", DataType::Timestamp, true),
            column("labels", DataType::Array(Box::new(DataType::Text)), true),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.create_search_index("docs", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    for id in 0..240i64 {
        tx.insert("docs", tagged_row(id, 0)).unwrap();
    }
    tx.create_index(
        "docs",
        OrderedIndex {
            name: "by_tag".into(),
            columns: vec!["tag".into()],
            unique: false,
            state: IndexState::Ready,
        },
    )
    .unwrap();
    tx.commit("tagged").unwrap();
    db
}

fn tagged_row(id: i64, round: i64) -> Row {
    let shift = id + round;
    let tag = if shift % 9 == 0 {
        Value::Null
    } else if shift % 4 == 0 {
        // Longer than a code holds: counted from the row.
        Value::Text(format!("a tag longer than fifteen bytes {}", shift % 3))
    } else {
        Value::Text(format!("t{}", shift % 6))
    };
    let labels = if id % 3 == 0 {
        Value::Null
    } else {
        let label = |n: i64| Value::Text(format!("l{}", n % 4));
        Value::Array(vec![label(shift), label(shift), label(shift + 1)])
    };
    Row::from([
        ("id".into(), Value::Int(id)),
        (
            "title".into(),
            Value::Text(text(id as u64, 1 + id as u64 % 4)),
        ),
        ("tag".into(), tag),
        (
            "n".into(),
            if id % 10 == 0 {
                Value::Null
            } else {
                Value::Int(shift % 90 - 20)
            },
        ),
        ("flag".into(), Value::Bool(shift % 2 == 0)),
        ("at".into(), Value::Timestamp(shift % 5 * 1_000)),
        ("labels".into(), labels),
    ])
}

/// Every record a posting holds carries the codes its row derives under its table now.
fn assert_codes_fresh(tx: &Transaction) {
    let mut checked = 0;
    for (_, records) in tx.working.totals.impacts.iter() {
        for (_, impact) in records.iter() {
            let record = &impact.record;
            let table = &tx.working.tables[&record.table];
            assert_eq!(record.derived.codes, facet_codes(table, &record.row));
            assert_eq!(record.derived.codes.len(), table.columns.len());
            checked += 1;
        }
    }
    assert!(checked > 0);
}

#[test]
fn facet_codes_follow_every_write_migration_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let db = tagged(directory.path());
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    assert_codes_fresh(&tx);
    for id in (0..240).step_by(7) {
        tx.put("docs", tagged_row(id, 1)).unwrap();
    }
    tx.delete("docs", &vec![Value::Int(5)]).unwrap();
    let rewrite = tx.savepoint();
    tx.put("docs", tagged_row(11, 2)).unwrap();
    tx.rollback_to(rewrite).unwrap();
    assert_codes_fresh(&tx);
    tx.commit("writes").unwrap();
    let mut tx = db.begin(&session).unwrap();
    tx.put("docs", tagged_row(12, 3)).unwrap();
    tx.rollback().unwrap();

    // Adding a column moves no code: every row is derived again under the new table.
    let mut tx = db.begin(&session).unwrap();
    let catalog = tx.admin_catalog().unwrap();
    tx.apply_migration(&SchemaMigration {
        catalog_epoch: catalog.catalog_epoch,
        security_epoch: catalog.security_epoch,
        changes: vec![SchemaChange::AddColumn {
            table: "docs".into(),
            column: Column {
                name: "added".into(),
                data_type: DataType::Text,
                nullable: true,
            },
            default: Some(text_value("x")),
        }],
        cascade: false,
    })
    .unwrap();
    assert_codes_fresh(&tx);
    tx.commit("added").unwrap();
    drop(db);

    // Codes are not saved: postings rebuilt at open derive them again.
    let db = Database::open(directory.path(), [43; 32]).unwrap();
    let tx = db.begin(&db.admin_session("t")).unwrap();
    assert_codes_fresh(&tx);
}

#[test]
fn facet_codes_are_equal_exactly_when_buckets_are() {
    let values = [
        Value::Null,
        Value::Bool(false),
        Value::Bool(true),
        Value::Int(0),
        Value::Int(-1),
        Value::Int(i64::MAX),
        Value::Timestamp(0),
        Value::Text(String::new()),
        text_value("a"),
        text_value("a\u{0}"),
        text_value("fourteen bytes"),
        text_value("exactly fifteen"),
        text_value("more than fifteen bytes"),
        Value::Float(1.0),
        Value::Array(vec![text_value("a")]),
    ];
    for a in &values {
        let code = facet_code(a);
        if code != 0 {
            assert!(encode_key(&vec![a.clone()]).unwrap().len() < 16);
        }
        for b in &values {
            let other = facet_code(b);
            if code != 0 && other != 0 {
                assert_eq!(
                    code == other,
                    encode_key(&vec![a.clone()]).unwrap() == encode_key(&vec![b.clone()]).unwrap(),
                    "{a:?} {b:?}"
                );
            }
        }
    }
    assert_eq!(facet_code(&Value::Null), 0);
    assert_eq!(facet_code(&text_value("more than fifteen bytes")), 0);
    assert_ne!(facet_code(&text_value("t1")), 0);
}

#[test]
fn facets_counted_while_merging_equal_counts_over_every_match() {
    let directory = tempfile::tempdir().unwrap();
    let db = tagged(directory.path());
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    // Uncommitted writes and a record decoded without codes are counted the same way.
    tx.put("docs", tagged_row(3, 4)).unwrap();
    tx.delete("docs", &vec![Value::Int(8)]).unwrap();
    let facets = || {
        ["tag", "n", "flag", "at", "labels"]
            .into_iter()
            .map(|field| SearchFacet::Terms {
                field: field.into(),
                size: 100,
            })
            .collect::<Vec<_>>()
    };
    let filters = [
        vec![],
        vec![equals("tag", text_value("t1"))],
        vec![equals(
            "tag",
            text_value("a tag longer than fifteen bytes 2"),
        )],
        // Not answered by an index: the request keeps counting every match.
        vec![range("n", Some((Value::Int(0), true)), None)],
    ];
    for query in [
        "cotton",
        "cotton OR linen",
        "cotton linen",
        "\"cotton linen\"",
        "cot*",
    ] {
        for narrow in &filters {
            for (offset, limit) in [(0, 10), (3, 2), (0, 1_000)] {
                let mut merged = request(query);
                merged.facets = facets();
                merged.filters = narrow.clone();
                merged.offset = offset;
                merged.limit = Some(limit);
                // Stats need every match, so this one counts them all.
                let mut every = merged.clone();
                every.stats = vec!["id".into()];
                let label = format!("{query} {narrow:?} {offset} {limit}");
                let fast = tx.search_request(&merged).unwrap();
                let slow = tx.search_request(&every).unwrap();
                assert_eq!(fast.total, slow.total, "{label}");
                assert_eq!(
                    format!("{:?}", fast.facets),
                    format!("{:?}", slow.facets),
                    "{label}"
                );
                assert_eq!(
                    fast.hits
                        .iter()
                        .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
                        .collect::<Vec<_>>(),
                    slow.hits
                        .iter()
                        .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
                        .collect::<Vec<_>>(),
                    "{label}"
                );
            }
        }
    }
    // The fast path is the one taken for an unfiltered term query.
    let columns = [2usize, 3, 6];
    let (results, _) = tx
        .search_inner_ordered(
            "docs",
            "text",
            "cotton",
            usize::MAX,
            false,
            &[],
            true,
            false,
            10,
            Some((&columns, 10)),
        )
        .unwrap();
    assert!(results.counted.is_some());
    assert!(results.hits.len() <= 10);
    assert!(results.matched > 10);
}

#[test]
fn filters_checked_by_facet_code_equal_filters_checked_on_every_row() {
    let directory = tempfile::tempdir().unwrap();
    let db = tagged(directory.path());
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    // Uncommitted writes, and one value only two records hold.
    tx.put("docs", tagged_row(3, 4)).unwrap();
    tx.delete("docs", &vec![Value::Int(8)]).unwrap();
    for id in [11, 13] {
        let mut row = tagged_row(id, 0);
        row.insert("tag".into(), text_value("rare"));
        tx.put("docs", row).unwrap();
    }
    let table = tx.working.tables["docs"].clone();
    let common = equals("tag", text_value("t1"));
    let long = equals("tag", text_value("a tag longer than fifteen bytes 2"));
    let both = SearchFilter::In {
        field: "tag".into(),
        values: vec![text_value("t1"), text_value("t2")],
    };
    // A value held by more records than the bound is left to codes; a rare one, or one
    // without a code, is read from the index.
    let coded = |tx: &mut Transaction, filter: &SearchFilter| {
        let (_, answered, coded) = tx
            .search_filter_answer(&table, std::slice::from_ref(filter), 5)
            .unwrap();
        assert_eq!(answered, 1, "{filter:?}");
        !coded.is_empty()
    };
    assert!(coded(&mut tx, &common));
    assert!(coded(&mut tx, &both));
    assert!(!coded(&mut tx, &equals("tag", text_value("rare"))));
    assert!(!coded(&mut tx, &long));
    let filters = [
        vec![common.clone()],
        vec![both.clone()],
        vec![equals("tag", text_value("rare"))],
        vec![equals("tag", text_value("absent"))],
        vec![long],
        vec![common.clone(), equals("flag", Value::Bool(true))],
        vec![both, range("n", Some((Value::Int(0), true)), None)],
    ];
    for query in [
        "cotton",
        "cotton OR linen",
        "cotton linen",
        "\"cotton linen\"",
        "cot*",
    ] {
        // Every match, unfiltered, in score order: the reference each filter is checked on.
        let mut all = request(query);
        all.limit = Some(1_000);
        let all = tx.search_request(&all).unwrap();
        assert_eq!(all.total as usize, all.hits.len(), "{query}");
        assert!(query != "cotton" || all.total > 20);
        for narrow in &filters {
            for (offset, limit) in [(0, 10), (3, 2), (0, 1_000)] {
                let mut filtered = request(query);
                filtered.filters = narrow.clone();
                filtered.offset = offset;
                filtered.limit = Some(limit);
                let got = tx.search_request(&filtered).unwrap();
                let expected: Vec<_> = all
                    .hits
                    .iter()
                    .filter(|h| {
                        narrow.iter().all(|f| {
                            f.accepts_value(
                                h.hit
                                    .row
                                    .fields
                                    .get(f.field())
                                    .map_or(&Value::Null, |d| d.value()),
                            )
                            .unwrap()
                        })
                    })
                    .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
                    .collect();
                let label = format!("{query} {narrow:?} {offset} {limit}");
                assert_eq!(got.total, expected.len() as u64, "{label}");
                assert_eq!(
                    got.hits
                        .iter()
                        .map(|h| (h.hit.key.clone(), h.hit.score.to_bits()))
                        .collect::<Vec<_>>(),
                    expected
                        .into_iter()
                        .skip(offset)
                        .take(limit)
                        .collect::<Vec<_>>(),
                    "{label}"
                );
            }
        }
    }
    // A record whose codes do not cover the columns is checked on its row.
    let filters = [CodeFilter {
        column: 2,
        codes: vec![facet_code(&text_value("t1"))],
        filter: &common,
    }];
    let mut seen = [0; 2];
    for (_, records) in tx.working.totals.impacts.iter() {
        for (_, impact) in records.iter() {
            let record = &impact.record;
            let expected = common
                .accepts_value(record.row.get("tag").unwrap_or(&Value::Null))
                .unwrap();
            let width = table.columns.len();
            assert_eq!(passes_codes(width, &filters, record).unwrap(), expected);
            let mut uncoded = (**record).clone();
            uncoded.derived.codes.clear();
            assert_eq!(passes_codes(width, &filters, &uncoded).unwrap(), expected);
            seen[expected as usize] += 1;
        }
    }
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

/// Whether `text` holds the phrase's significant words in order, each at least as far after
/// the previous one as the phrase puts it, all within the phrase's span plus `slop`: every
/// choice of positions is tried.
fn phrase_by_every_choice(text: &[&str], words: &[&str], stop: &str, slop: usize) -> bool {
    fn from(text: &[&str], rest: &[(usize, &str)], prev: (usize, usize), span: usize) -> bool {
        let Some(&(i, w)) = rest.first() else {
            return true;
        };
        (prev.0 + i - prev.1..text.len())
            .filter(|&p| text[p] == w)
            .any(|p| p <= span && from(text, &rest[1..], (p, i), span))
    }
    let significant: Vec<(usize, &str)> = words
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, w)| *w != stop)
        .collect();
    let Some(&(first, word)) = significant.first() else {
        return false;
    };
    let last = significant.last().map_or(first, |(i, _)| *i);
    (0..text.len())
        .filter(|&s| text[s] == word)
        .any(|s| from(text, &significant[1..], (s, first), s + last - first + slop))
}

#[test]
fn compact_phrase_positions_equal_independent_positional_choices() {
    let alphabet = ["cotton", "linen", "the", "wool"];
    let mut state = 93u64;
    let mut choose = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        alphabet[(state >> 32) as usize % alphabet.len()]
    };
    for n in 0..2000 {
        let text: Vec<_> = (0..1 + n % 16).map(|_| choose()).collect();
        let words: Vec<_> = (0..1 + n % 4).map(|_| choose()).collect();
        let masks: Vec<_> = words
            .iter()
            .enumerate()
            .filter(|(_, w)| **w != "the")
            .map(|(offset, word)| {
                let mask = text
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| *w == word)
                    .fold(0, |m, (p, _)| m | (1u128 << p));
                (offset, mask)
            })
            .collect();
        for slop in [0, 1, 2, 4] {
            assert_eq!(
                phrase_masks_match(&masks, slop),
                phrase_by_every_choice(&text, &words, "the", slop),
                "{text:?} {words:?} ~{slop}"
            );
        }
    }
    assert!(phrase_masks_match(
        &[(0, 1u128 << 126), (1, 1u128 << 127)],
        0
    ));
    assert!(!phrase_masks_match(&[(0, 1u128 << 127), (1, 1)], 16));
    assert!(!phrase_masks_match(&[(0, 1), (128, 1u128 << 127)], 0));
}

#[test]
fn long_phrase_fields_never_use_truncated_position_masks() {
    let a = format!("{} cotton linen", vec!["wool"; 128].join(" "));
    let b = format!("{} cotton wool linen", vec!["wool"; 127].join(" "));
    let c = format!("{} cotton linen", vec!["wool"; 126].join(" "));
    let d = format!("{} cotton", vec!["wool"; 128].join(" "));
    let db = corpus("unicode_v1", &[&a, &b, &c, &d], |_| {});
    assert_eq!(ids(&db, "\"cotton linen\""), vec![0, 2]);
    assert_eq!(ids(&db, "\"cotton linen\"~1"), vec![0, 1, 2]);
    assert!(ids(&db, "\"cotton cotton\"").is_empty());
}

#[test]
fn integrity_rejects_a_stale_accelerated_position_mask() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    {
        let mut inner = db.inner.lock().unwrap();
        let totals = &mut Arc::make_mut(&mut inner.state).totals;
        let entry = totals.impacts.keys().next().unwrap().clone();
        let postings = totals.impacts.get_mut(&entry).unwrap();
        let key = postings.keys().next().unwrap().clone();
        postings.get_mut(&key).unwrap().positions ^= 1;
    }
    assert_eq!(db.check_integrity(), Err(Error::Corruption));
}

#[test]
fn phrase_positions_match_every_choice_of_positions() {
    let vocabulary = ["a", "b", "c", "the"];
    let index = SearchIndex {
        name: "s".into(),
        fields: [("title".to_string(), 1.0), ("body".to_string(), 1.0)].into(),
        stop_words: ["the".to_string()].into(),
        k1: 1.2,
        b: 0.75,
        analyzer: "unicode_v1".into(),
        synonyms: BTreeMap::new(),
        settings: SearchSettings::default(),
        related: BTreeMap::new(),
    };
    let mut state = 7u64;
    let mut next = |below: usize| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize % below
    };
    let (mut matched, mut missed) = (0, 0);
    for _ in 0..4_000 {
        let fields: Vec<Vec<&str>> = (0..2)
            .map(|_| (0..next(10)).map(|_| vocabulary[next(4)]).collect())
            .collect();
        let mut d = Derived::default();
        for (name, words) in ["title", "body"].iter().zip(&fields) {
            let mut posting = BTreeMap::<String, Vec<usize>>::new();
            for (position, word) in words.iter().enumerate() {
                if *word != "the" {
                    posting.entry(word.to_string()).or_default().push(position);
                }
            }
            d.terms.insert(format!("s:{name}"), posting);
        }
        let words: Vec<&str> = (0..1 + next(4)).map(|_| vocabulary[next(4)]).collect();
        let slop = next(3);
        let field = [None, Some("title"), Some("body")][next(3)];
        let query = SearchQuery::Phrase {
            field: field.map(str::to_string),
            words: words.iter().map(|w| w.to_string()).collect(),
            slot: 0,
            slop,
        };
        let expected = ["title", "body"]
            .iter()
            .zip(&fields)
            .filter(|(name, _)| field.is_none_or(|f| f == **name))
            .any(|(_, text)| phrase_by_every_choice(text, &words, "the", slop));
        assert_eq!(
            query.matches(&index, &d),
            expected,
            "{words:?}~{slop} in {field:?} of {fields:?}"
        );
        if expected { matched += 1 } else { missed += 1 }
    }
    assert!(
        matched > 500 && missed > 500,
        "{matched} matched, {missed} missed"
    );
}
