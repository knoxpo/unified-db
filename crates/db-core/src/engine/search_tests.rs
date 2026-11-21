//! The postings search path must answer exactly like the exhaustive reference scan.
use super::*;

const WORDS: [&str; 12] = [
    "cotton", "cottage", "linen", "denim", "wool", "woven", "the", "blue", "indigo", "yarn",
    "fabric", "twill",
];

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

const QUERIES: [&str; 22] = [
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
                .search_inner("docs", "text", query, limit, false, &[])
                .unwrap();
            let (reference, forced) = tx
                .search_inner("docs", "text", query, limit, true, &[])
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
    assert_eq!(tx.working.text_stats, build_text_stats(&tx.working));
    assert_eq!(tx.working.access, build_access(&tx.working));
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
    assert_eq!(tx.working.text_stats, build_text_stats(&tx.working));
    assert!(tx.working.text_stats.keys().all(|key| !key.contains(":l:")));
    tx.create_search_index("docs", SearchIndex::new("text", [("title".into(), 1.0)]))
        .unwrap();
    assert_eq!(tx.working.text_stats, build_text_stats(&tx.working));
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
        sort: SearchSort::Score,
        offset: 0,
        limit: 1_000,
        after: None,
        highlight: vec![],
        stats: vec![],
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
    faceted.limit = 5;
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
        sorted.sort = SearchSort::Field {
            field: "kind".into(),
            descending,
        };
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
        paged.limit = 7;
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
        fails(&mut tx, &|r| r.limit = 1_001),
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
            r.sort = SearchSort::Field {
                field: "kind".into(),
                descending: false,
            }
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
        .search_inner("docs", "text", query, usize::MAX, false, &[])
        .unwrap();
    let (reference, _) = tx
        .search_inner("docs", "text", query, usize::MAX, true, &[])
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
        wanted.highlight = vec!["title".into()];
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
    wanted.highlight = vec!["id".into()];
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
    let accepted = |filters: &[SearchFilter]| -> imbl::OrdSet<String> {
        rows.iter()
            .filter(|row| filters.iter().all(|filter| filter.accepts(row).unwrap()))
            .map(|row| record_key(&table, "t", &table.key(&row.values()).unwrap()).unwrap())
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
        for query in ["cotton OR linen", "cot*", "cotton NOT linen", "NOT cotton"] {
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
    summarized.limit = 3;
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
