use super::*;

fn document(id: i64, value: i64) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("value".into(), Value::Int(value)),
        ("title".into(), Value::Text(format!("shared term{value}"))),
        ("attrs".into(), Value::Json(serde_json::json!({"n": value}))),
    ])
}

fn edge(id: i64, src: i64, dst: i64) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("src".into(), Value::Int(src)),
        ("dst".into(), Value::Int(dst)),
    ])
}

fn fixture() -> Database {
    let db = Database::memory().unwrap();
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    for name in ["a", "b"] {
        let mut table = Table::new(
            name,
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "value".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "title".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
                Column {
                    name: "attrs".into(),
                    data_type: DataType::Json { schema: None },
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::MemoryOnly,
        );
        table.indexes.push(OrderedIndex {
            name: "value_idx".into(),
            columns: vec!["value".into()],
            unique: true,
            state: IndexState::Ready,
        });
        table.json_indexes.push(JsonPathIndex {
            name: "json_idx".into(),
            field: "attrs".into(),
            path: "$.n".into(),
            data_type: DataType::Int,
            state: IndexState::Ready,
        });
        table
            .search
            .push(SearchIndex::new("text", [("title".into(), 1.0)]));
        tx.create_table(table).unwrap();
    }
    let mut table = Table::new(
        "edges",
        ["id", "src", "dst"]
            .into_iter()
            .map(|name| Column {
                name: name.into(),
                data_type: DataType::Int,
                nullable: false,
            })
            .collect(),
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    );
    table.edge = Some(EdgeType {
        on_delete: Default::default(),
        from_table: "a".into(),
        to_table: "a".into(),
        from_columns: vec!["src".into()],
        to_columns: vec!["dst".into()],
    });
    tx.create_table(table).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    for table in ["a", "b"] {
        for id in 1..=3 {
            tx.insert(table, document(id, id)).unwrap();
        }
    }
    tx.insert("edges", edge(10, 1, 2)).unwrap();
    tx.insert("edges", edge(11, 2, 3)).unwrap();
    tx.commit("data").unwrap();
    db
}

fn assert_access(state: &State) {
    assert_eq!(state.access, build_access(state).unwrap());
    assert_eq!(state.text_stats, build_text_stats(state).unwrap());
    assert_eq!(state.access.bytes(), state.access.bytes_recomputed());
}

#[test]
fn row_writes_share_metadata_receipts_and_unaffected_posting_roots() {
    let db = fixture();
    let mut writer = db.begin(&db.admin_session("t")).unwrap();
    let original = writer.working.0.clone();
    let cloned = (*original).clone();
    assert!(original.records.ptr_eq(&cloned.records));
    assert!(original.access.ptr_eq(&cloned.access));
    assert!(original.table_versions.ptr_eq(&cloned.table_versions));
    assert!(original.receipts.ptr_eq(&cloned.receipts));
    writer.put("a", document(1, 10)).unwrap();
    assert!(writer.working.tables.ptr_eq(&original.tables));
    assert!(writer.working.schemas.ptr_eq(&original.schemas));
    assert!(writer.working.grants.ptr_eq(&original.grants));
    assert!(writer.working.receipts.ptr_eq(&original.receipts));
    let table = writer.table("b").unwrap();
    let bucket = format!("{}text:title:shared", access_prefix(&table, "t", "text"));
    assert!(
        writer.working.totals.impacts[bucket.as_str()]
            .ptr_eq(&original.totals.impacts[bucket.as_str()])
    );
    assert_access(&writer.working);
}

#[test]
fn reads_statements_and_savepoints_pin_one_root_without_copying_state() {
    let db = fixture();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let root = tx.snapshot.clone();
    assert!(Arc::ptr_eq(&root, &tx.working.0));
    for _ in 0..16 {
        let point = tx.savepoint();
        assert!(Arc::ptr_eq(&root, &tx.savepoints.last().unwrap().working.0));
        tx.statement(|tx| {
            tx.lookup_primary("a", &vec![Value::Int(1)])?;
            tx.scan("a")?;
            tx.lookup_index("a", "json_idx", &vec![Value::Int(1)])?;
            tx.search("a", "text", "shared", 10)?;
            tx.traverse("edges", &vec![Value::Int(1)], 2, false)?;
            Ok(())
        })
        .unwrap();
        tx.rollback_to(point).unwrap();
        assert!(Arc::ptr_eq(&root, &tx.working.0));
    }
    assert_access(&root);
}

#[test]
fn mutation_detaches_and_failed_statement_or_savepoint_restores_exact_root() {
    let db = fixture();
    let session = db.admin_session("t");
    let mut old_reader = db.begin(&session).unwrap();
    let mut writer = db.begin(&session).unwrap();
    let original = writer.working.0.clone();
    let point = writer.savepoint();
    writer.put("a", document(1, 10)).unwrap();
    assert!(!Arc::ptr_eq(&original, &writer.working.0));
    assert_access(&writer.working);
    let updated = writer.working.0.clone();
    assert_eq!(
        writer.put("a", document(1, 2)).unwrap_err(),
        Error::Constraint
    );
    assert!(Arc::ptr_eq(&updated, &writer.working.0));
    assert_access(&writer.working);
    writer.rollback_to(point).unwrap();
    assert!(Arc::ptr_eq(&original, &writer.working.0));
    writer.put("a", document(1, 10)).unwrap();
    writer.commit("update").unwrap();
    assert_eq!(
        old_reader
            .get("a", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .values(),
        document(1, 1)
    );
    assert!(
        old_reader
            .lookup_index("a", "value_idx", &vec![Value::Int(10)])
            .unwrap()
            .rows
            .is_empty()
    );
    let mut current = db.begin(&session).unwrap();
    assert_eq!(
        current
            .lookup_index("a", "value_idx", &vec![Value::Int(10)])
            .unwrap()
            .rows[0]
            .values(),
        document(1, 10)
    );
    assert_access(&current.working);
}

#[test]
fn incremental_updates_preserve_shared_postings_tenants_and_edge_buckets() {
    let db = fixture();
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
    let original = tx.working.0.clone();
    let point = tx.savepoint();
    tx.put("a", document(1, 10)).unwrap();
    tx.delete("a", &vec![Value::Int(3)]).unwrap_err(); // referenced node cannot disappear
    assert_access(&tx.working);
    tx.rollback_to(point).unwrap();
    assert!(Arc::ptr_eq(&original, &tx.working.0));
    tx.put("edges", edge(10, 1, 3)).unwrap();
    assert_access(&tx.working);
    assert_eq!(
        tx.traverse("edges", &vec![Value::Int(1)], 1, false)
            .unwrap()
            .rows[0]
            .fields["id"]
            .value(),
        &Value::Int(3)
    );
    let valid = tx.working.0.clone();
    assert_eq!(
        tx.put("edges", edge(10, 1, 99)).unwrap_err(),
        Error::Constraint
    );
    assert!(Arc::ptr_eq(&valid, &tx.working.0));
    assert_access(&tx.working);
    tx.rollback_to(point).unwrap();
    tx.delete("b", &vec![Value::Int(1)]).unwrap();
    assert_eq!(tx.search("b", "text", "shared", 10).unwrap().hits.len(), 2);
    assert_access(&tx.working);
    tx.commit("delete").unwrap();
    let mut other = db.begin(&db.admin_session("other")).unwrap();
    other.insert("b", document(1, 7)).unwrap();
    other.commit("tenant").unwrap();
    let mut current = db.begin(&session).unwrap();
    assert!(
        current
            .lookup_index("b", "value_idx", &vec![Value::Int(7)])
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        current
            .search("b", "text", "shared", 10)
            .unwrap()
            .hits
            .len(),
        2
    );
    assert_access(&current.working);
}

#[test]
fn disjoint_commits_patch_the_current_root_and_keep_older_indexes_pinned() {
    let db = fixture();
    let session = db.admin_session("t");
    let mut old = db.begin(&session).unwrap();
    let mut a = db.begin(&session).unwrap();
    let mut b = db.begin(&session).unwrap();
    a.put("a", document(1, 10)).unwrap();
    b.put("b", document(1, 20)).unwrap();
    a.commit("a").unwrap();
    b.commit("b").unwrap();
    let mut current = db.begin(&session).unwrap();
    for (table, value) in [("a", 10), ("b", 20)] {
        assert_eq!(
            current
                .lookup_index(table, "json_idx", &vec![Value::Int(value)])
                .unwrap()
                .rows[0]
                .values(),
            document(1, value)
        );
        assert_eq!(
            old.lookup_index(table, "value_idx", &vec![Value::Int(1)])
                .unwrap()
                .rows[0]
                .values(),
            document(1, 1)
        );
    }
    assert_access(&current.working);
    assert_access(&old.working);
}

#[test]
fn disjoint_payload_updates_preserving_unique_keys_both_commit() {
    let db = fixture();
    let session = db.admin_session("t");
    let mut first = db.begin(&session).unwrap();
    let mut second = db.begin(&session).unwrap();
    let mut a = document(1, 1);
    a.insert("title".into(), Value::Text("new first title".into()));
    let mut b = document(2, 2);
    b.insert("title".into(), Value::Text("new second title".into()));
    first.put("a", a.clone()).unwrap();
    second.put("a", b.clone()).unwrap();
    first.commit("payload-first").unwrap();
    second.commit("payload-second").unwrap();
    let mut current = db.begin(&session).unwrap();
    assert_eq!(
        current
            .get("a", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .values(),
        a
    );
    assert_eq!(
        current
            .get("a", &vec![Value::Int(2)])
            .unwrap()
            .unwrap()
            .values(),
        b
    );
    assert_access(&current.working);
}

#[test]
fn changed_unique_claims_and_stale_own_rows_still_conflict() {
    let db = fixture();
    let session = db.admin_session("t");
    let mut first = db.begin(&session).unwrap();
    let mut second = db.begin(&session).unwrap();
    first.put("a", document(1, 50)).unwrap();
    second.put("a", document(2, 50)).unwrap();
    first.commit("claim-first").unwrap();
    assert_eq!(second.commit("claim-second"), Err(Error::Conflict));
    let mut stale = db.begin(&session).unwrap();
    let mut changed = db.begin(&session).unwrap();
    let mut unchanged_key = document(1, 50);
    unchanged_key.insert("title".into(), Value::Text("stale payload".into()));
    stale.put("a", unchanged_key).unwrap();
    changed.put("a", document(1, 60)).unwrap();
    changed.commit("change-own-key").unwrap();
    assert_eq!(stale.commit("stale-payload"), Err(Error::Conflict));
    let mut current = db.begin(&session).unwrap();
    assert_eq!(current.put("a", document(3, 60)), Err(Error::Constraint));
    assert_access(&current.working);
}
