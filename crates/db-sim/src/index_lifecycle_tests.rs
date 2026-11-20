//! Small deterministic lifecycle examples for the blocking index APIs.
use db_core::{
    Column, DataType, Database, Error, IndexState, JsonPathIndex, LabeledRow, OrderedIndex, Row,
    SearchIndex, StoragePolicy, Table, Transaction, Value,
};
use std::collections::BTreeMap;

fn product(id: &str, category: &str, title: &str, gsm: i64) -> Row {
    Row::from([
        ("id".into(), Value::Text(id.into())),
        ("category".into(), Value::Text(category.into())),
        ("title".into(), Value::Text(title.into())),
        (
            "attributes".into(),
            Value::Json(serde_json::json!({"gsm":gsm})),
        ),
    ])
}

fn fixture(path: &std::path::Path) -> Database {
    let db = Database::open(path, [73; 32]).unwrap();
    let mut tx = db.begin(&db.admin_session("lifecycle")).unwrap();
    tx.create_table(Table::new(
        "products",
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "category".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "title".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "attributes".into(),
                data_type: DataType::Json { schema: None },
                nullable: false,
            },
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    for row in [
        product("p1", "woven", "cotton fabric", 100),
        product("p2", "woven", "cotton yarn", 100),
        product("p3", "knit", "linen fabric", 200),
    ] {
        tx.insert("products", row).unwrap();
    }
    tx.commit("fixture").unwrap();
    db
}

fn add_indexes(tx: &mut Transaction) {
    tx.create_index(
        "products",
        OrderedIndex {
            name: "category_idx".into(),
            columns: vec!["category".into()],
            unique: false,
            state: IndexState::Building,
        },
    )
    .unwrap();
    tx.create_json_index(
        "products",
        JsonPathIndex {
            name: "gsm_idx".into(),
            field: "attributes".into(),
            path: "$.gsm".into(),
            data_type: DataType::Int,
            state: IndexState::Building,
        },
    )
    .unwrap();
    tx.create_search_index(
        "products",
        SearchIndex::new("title_text", [("title".into(), 1.0)]),
    )
    .unwrap();
}

fn by_id(rows: impl IntoIterator<Item = Row>) -> BTreeMap<String, Row> {
    rows.into_iter()
        .map(|row| {
            let Value::Text(id) = &row["id"] else {
                panic!("text id fixture")
            };
            (id.clone(), row)
        })
        .collect()
}

fn canonical(tx: &mut Transaction) -> BTreeMap<String, Row> {
    by_id(
        tx.scan("products")
            .unwrap()
            .rows
            .iter()
            .map(LabeledRow::values),
    )
}

fn title_words(row: &Row) -> Vec<&str> {
    let Value::Text(title) = &row["title"] else {
        panic!("text title fixture")
    };
    title.split_ascii_whitespace().collect()
}

fn assert_index_answers(tx: &mut Transaction, expected_matches: usize) {
    let table = tx.table("products").unwrap();
    assert_eq!(table.indexes.len(), 1);
    assert_eq!(table.json_indexes.len(), 1);
    assert_eq!(table.search.len(), 1);
    assert_eq!(table.indexes[0].state, IndexState::Ready);
    assert_eq!(table.json_indexes[0].state, IndexState::Ready);
    let rows = canonical(tx);
    let category: BTreeMap<_, _> = rows
        .iter()
        .filter(|(_, row)| row["category"] == Value::Text("woven".into()))
        .map(|(id, row)| (id.clone(), row.clone()))
        .collect();
    let gsm: BTreeMap<_, _> = rows
        .iter()
        .filter(|(_, row)| {
            let Value::Json(value) = &row["attributes"] else {
                return false;
            };
            value.get("gsm").and_then(serde_json::Value::as_i64) == Some(100)
        })
        .map(|(id, row)| (id.clone(), row.clone()))
        .collect();
    let text: BTreeMap<_, _> = rows
        .iter()
        .filter(|(_, row)| title_words(row).contains(&"cotton"))
        .map(|(id, row)| (id.clone(), row.clone()))
        .collect();
    assert_eq!(category.len(), expected_matches);
    assert_eq!(gsm.len(), expected_matches);
    assert_eq!(text.len(), expected_matches);
    assert_eq!(
        by_id(
            tx.lookup_index(
                "products",
                "category_idx",
                &vec![Value::Text("woven".into())]
            )
            .unwrap()
            .rows
            .iter()
            .map(LabeledRow::values)
        ),
        category
    );
    assert_eq!(
        by_id(
            tx.lookup_index("products", "gsm_idx", &vec![Value::Int(100)])
                .unwrap()
                .rows
                .iter()
                .map(LabeledRow::values)
        ),
        gsm
    );
    let hits = tx.search("products", "title_text", "cotton", 10).unwrap();
    assert_eq!(by_id(hits.hits.iter().map(|hit| hit.row.values())), text);
    // Independent single-field BM25 over canonical, ordinary ASCII fixture terms.
    let count = rows.len() as f64;
    let frequency = text.len() as f64;
    let idf = (1.0 + (count - frequency + 0.5) / (frequency + 0.5)).ln();
    let average = rows
        .values()
        .map(|row| title_words(row).len())
        .sum::<usize>() as f64
        / count;
    for hit in hits.hits {
        let row = hit.row.values();
        let words = title_words(&row);
        let tf = words.iter().filter(|word| **word == "cotton").count() as f64;
        let score = idf * tf * 2.2 / (tf + 1.2 * (0.25 + 0.75 * words.len() as f64 / average));
        assert!((hit.score - score).abs() < 1e-12);
    }
}

fn assert_no_indexes(tx: &mut Transaction) {
    let table = tx.table("products").unwrap();
    assert!(table.indexes.is_empty());
    assert!(table.json_indexes.is_empty());
    assert!(table.search.is_empty());
    assert_eq!(canonical(tx).len(), 3);
    assert!(matches!(
        tx.lookup_index(
            "products",
            "category_idx",
            &vec![Value::Text("woven".into())]
        ),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        tx.lookup_index("products", "gsm_idx", &vec![Value::Int(100)]),
        Err(Error::NotFound)
    ));
    assert!(matches!(
        tx.search("products", "title_text", "cotton", 10),
        Err(Error::NotFound)
    ));
}

#[test]
fn blocking_index_lifecycle_publishes_atomically_and_preserves_old_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    {
        let db = fixture(directory.path());
        let session = db.admin_session("lifecycle");
        let mut before_create = db.begin(&session).unwrap();
        assert_no_indexes(&mut before_create);
        let mut creator = db.begin(&session).unwrap();
        add_indexes(&mut creator);
        assert_index_answers(&mut creator, 2);
        assert_no_indexes(&mut db.begin(&session).unwrap());
        creator.commit("create-indexes").unwrap();
        assert_no_indexes(&mut before_create);
        let mut indexed_old = db.begin(&session).unwrap();
        assert_index_answers(&mut indexed_old, 2);
        let mut update = db.begin(&session).unwrap();
        update
            .put("products", product("p3", "woven", "cotton cloth", 100))
            .unwrap();
        assert_index_answers(&mut update, 3);
        update.commit("update-indexed-row").unwrap();
        assert_index_answers(&mut indexed_old, 2);
        let mut before_drop = db.begin(&session).unwrap();
        assert_index_answers(&mut before_drop, 3);
        let mut dropper = db.begin(&session).unwrap();
        for index in ["category_idx", "gsm_idx", "title_text"] {
            dropper.drop_index("products", index).unwrap();
        }
        assert_no_indexes(&mut dropper);
        assert_index_answers(&mut db.begin(&session).unwrap(), 3);
        dropper.commit("drop-indexes").unwrap();
        assert_index_answers(&mut before_drop, 3);
        assert_index_answers(&mut indexed_old, 2);
        let mut after_drop = db.begin(&session).unwrap();
        assert_no_indexes(&mut after_drop);
        let mut recreate = db.begin(&session).unwrap();
        add_indexes(&mut recreate);
        recreate.commit("recreate-indexes").unwrap();
        assert_no_indexes(&mut after_drop);
        let mut rebuilding = db.begin(&session).unwrap();
        let original_version = rebuilding.table("products").unwrap().version;
        rebuilding.rebuild_index("products").unwrap();
        assert_eq!(
            rebuilding.table("products").unwrap().version,
            original_version + 1
        );
        assert_index_answers(&mut rebuilding, 3);
        let mut during_rebuild = db.begin(&session).unwrap();
        assert_eq!(
            during_rebuild.table("products").unwrap().version,
            original_version
        );
        rebuilding.commit("rebuild-indexes").unwrap();
        assert_eq!(
            during_rebuild.table("products").unwrap().version,
            original_version
        );
        assert_index_answers(&mut during_rebuild, 3);
        let mut current = db.begin(&session).unwrap();
        assert_eq!(
            current.table("products").unwrap().version,
            original_version + 1
        );
        assert_index_answers(&mut current, 3);
        assert_index_answers(&mut indexed_old, 2);
        for tx in [
            before_create,
            indexed_old,
            before_drop,
            after_drop,
            during_rebuild,
            current,
        ] {
            tx.rollback().unwrap();
        }
        db.check_integrity().unwrap();
        db.checkpoint(&session).unwrap();
    }
    let reopened = Database::open(directory.path(), [73; 32]).unwrap();
    reopened.check_integrity().unwrap();
    assert_index_answers(
        &mut reopened
            .begin(&reopened.admin_session("lifecycle"))
            .unwrap(),
        3,
    );
}

#[test]
fn failed_unique_and_json_builds_leave_no_ghost_catalog_or_index_entries() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let session = db.admin_session("lifecycle");
    let mut setup = db.begin(&session).unwrap();
    add_indexes(&mut setup);
    setup.commit("existing-indexes").unwrap();
    let mut baseline = db.begin(&session).unwrap();
    let descriptor = baseline.table("products").unwrap();
    let rows = canonical(&mut baseline);
    baseline.rollback().unwrap();
    for unique in [true, false] {
        let mut failed = db.begin(&session).unwrap();
        let error = if unique {
            failed.create_index(
                "products",
                OrderedIndex {
                    name: "failed_build".into(),
                    columns: vec!["category".into()],
                    unique: true,
                    state: IndexState::Building,
                },
            )
        } else {
            failed.create_json_index(
                "products",
                JsonPathIndex {
                    name: "failed_build".into(),
                    field: "attributes".into(),
                    path: "$.gsm".into(),
                    data_type: DataType::Text,
                    state: IndexState::Building,
                },
            )
        };
        if unique {
            assert_eq!(error, Err(Error::Constraint));
        } else {
            assert!(matches!(error, Err(Error::Validation(_))));
        }
        assert!(!failed.has_writes());
        failed.rollback().unwrap();
        let mut current = db.begin(&session).unwrap();
        assert_eq!(current.table("products").unwrap(), descriptor);
        assert_eq!(canonical(&mut current), rows);
        assert!(matches!(
            current.lookup_index(
                "products",
                "failed_build",
                &vec![Value::Text("woven".into())]
            ),
            Err(Error::NotFound)
        ));
        assert_index_answers(&mut current, 2);
        current.rollback().unwrap();
        db.check_integrity().unwrap();
    }
}

#[test]
fn cancelled_rebuild_preserves_committed_catalog_and_answers() {
    let directory = tempfile::tempdir().unwrap();
    let db = fixture(directory.path());
    let session = db.admin_session("lifecycle");
    let mut setup = db.begin(&session).unwrap();
    add_indexes(&mut setup);
    setup.commit("indexed-fixture").unwrap();
    let mut baseline = db.begin(&session).unwrap();
    let descriptor = baseline.table("products").unwrap();
    let rows = canonical(&mut baseline);
    baseline.rollback().unwrap();
    let mut cancelled = db.begin(&session).unwrap();
    cancelled.cancel();
    assert_eq!(cancelled.rebuild_index("products"), Err(Error::Cancelled));
    assert!(!cancelled.has_writes());
    cancelled.rollback().unwrap();
    let mut current = db.begin(&session).unwrap();
    assert_eq!(current.table("products").unwrap(), descriptor);
    assert_eq!(canonical(&mut current), rows);
    assert_index_answers(&mut current, 2);
    current.rollback().unwrap();
    db.check_integrity().unwrap();
}

// Blocking builds run inside one transaction, so the only durable interruption
// point is publication. A crash there must leave every index absent or complete.
#[test]
fn crash_while_publishing_index_build_recovers_absent_or_complete_never_partial() {
    use db_core::storage::FaultPoint;
    let directory = tempfile::tempdir().unwrap();
    for (case, fault) in [
        FaultPoint::BeforeAppend,
        FaultPoint::MidFrame,
        FaultPoint::BeforeSync,
        FaultPoint::AfterSync,
    ]
    .into_iter()
    .enumerate()
    {
        let path = directory.path().join(case.to_string());
        let db = fixture(&path);
        let session = db.admin_session("lifecycle");
        let mut builder = db.begin(&session).unwrap();
        add_indexes(&mut builder);
        db.inject_storage_fault(Some(fault)).unwrap();
        let outcome = builder.commit("build-indexes");
        assert_eq!(
            outcome,
            Err(if fault == FaultPoint::BeforeAppend {
                Error::StorageUnavailable
            } else {
                Error::CommitUnknown
            }),
            "{fault:?}"
        );
        drop(db);

        let db = Database::open(&path, [73; 32]).unwrap();
        let session = db.admin_session("lifecycle");
        let published = db.lookup_receipt(&session, "build-indexes").unwrap();
        match fault {
            FaultPoint::BeforeAppend | FaultPoint::MidFrame => assert!(published.is_none()),
            FaultPoint::AfterSync => assert!(published.is_some()),
            _ => {}
        }
        let mut recovered = db.begin(&session).unwrap();
        if published.is_some() {
            assert_index_answers(&mut recovered, 2);
        } else {
            assert_no_indexes(&mut recovered);
        }
        recovered.rollback().unwrap();
        db.check_integrity().unwrap();
    }
}
