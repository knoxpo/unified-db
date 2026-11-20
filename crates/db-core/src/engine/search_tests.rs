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
                .search_inner("docs", "text", query, limit, false)
                .unwrap();
            let (reference, forced) = tx.search_inner("docs", "text", query, limit, true).unwrap();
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
