use db_core::*;
use std::collections::{BTreeMap, BTreeSet};

fn column(name: &str, data_type: DataType) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable: false,
    }
}
fn row(values: impl IntoIterator<Item = (&'static str, Value)>) -> Row {
    values.into_iter().map(|(k, v)| (k.into(), v)).collect()
}

#[test]
fn path_patches_preserve_hidden_values_and_replacement_cannot_guess_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [8; 32]).unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int),
            column("attrs", DataType::Json { schema: None }),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    let original = row([
        ("id", Value::Int(1)),
        (
            "attrs",
            Value::Json(serde_json::json!({"secret":"hidden","public":1,"array":["hidden",2]})),
        ),
    ]);
    tx.insert("docs", original.clone()).unwrap();
    tx.grant(
        "writer",
        "team",
        "docs",
        AccessPolicy {
            read: true,
            write: true,
            denied_paths: BTreeMap::from([(
                "attrs".into(),
                vec!["$.secret".into(), "$.array[0]".into()],
            )]),
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("setup").unwrap();
    let user = db.session("writer", "team");
    let mut tx = db.begin(&user).unwrap();
    tx.patch_json(
        "docs",
        &vec![Value::Int(1)],
        "attrs",
        "$.public",
        Some(Datum::input(Value::Json(serde_json::json!(3)))),
    )
    .unwrap();
    tx.commit("public-patch").unwrap();
    let mut tx = db.begin(&user).unwrap();
    let read = tx.get("docs", &vec![Value::Int(1)]).unwrap().unwrap();
    assert_eq!(
        read.fields["attrs"].value(),
        &Value::Json(serde_json::json!({"public":3,"array":[null,2]}))
    );
    assert_eq!(
        tx.patch_json(
            "docs",
            &vec![Value::Int(1)],
            "attrs",
            "$.secret",
            Some(Datum::input(Value::Json(serde_json::json!("hidden"))))
        )
        .unwrap_err(),
        Error::Denied
    );
    let mut tx = db.begin(&user).unwrap();
    assert_eq!(tx.put("docs", original.clone()).unwrap_err(), Error::Denied);
    let mut tx = db.begin(&user).unwrap();
    let token = tx
        .get_versioned("docs", &vec![Value::Int(1)])
        .unwrap()
        .unwrap()
        .version;
    assert_eq!(
        tx.compare_and_set("docs", &vec![Value::Int(1)], Some(&token), original)
            .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn field_phrases_stop_words_and_quoted_boolean_words_use_one_analyzer() {
    let db = Database::memory().unwrap();
    let session = db.admin_session("t");
    let mut tx = db.begin(&session).unwrap();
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
    index.stop_words = BTreeSet::from(["and".into()]);
    table.search.push(index);
    tx.create_table(table).unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&session).unwrap();
    tx.insert(
        "docs",
        row([
            ("id", Value::Int(1)),
            ("title", Value::Text("cotton and denim".into())),
            ("body", Value::Text("cotton OR denim".into())),
        ]),
    )
    .unwrap();
    assert_eq!(
        tx.search("docs", "text", "title:\"cotton and denim\"", 20)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        tx.search("docs", "text", "body:\"cotton OR denim\"", 20)
            .unwrap()
            .hits
            .len(),
        1
    );
    assert_eq!(
        tx.search("docs", "text", "title:\"cotton OR denim\"", 20)
            .unwrap()
            .hits
            .len(),
        0
    );
    assert_eq!(
        tx.search("docs", "text", "and cotton", 20)
            .unwrap()
            .hits
            .len(),
        1
    );
}

#[test]
fn hidden_parent_constraints_require_explicit_probe_authority() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [9; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "parents",
        vec![column("id", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    let mut child = Table::new(
        "children",
        vec![column("id", DataType::Int), column("parent", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    child.foreign_keys.push(ForeignKey {
        on_delete: Default::default(),
        columns: vec!["parent".into()],
        parent_table: "parents".into(),
        parent_columns: vec!["id".into()],
    });
    tx.create_table(child).unwrap();
    tx.insert("parents", row([("id", Value::Int(1))])).unwrap();
    tx.grant(
        "writer",
        "t",
        "children",
        AccessPolicy {
            read: true,
            write: true,
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("setup").unwrap();
    let user = db.session("writer", "t");
    for parent in [1, 2] {
        let mut tx = db.begin(&user).unwrap();
        assert_eq!(
            tx.insert(
                "children",
                row([("id", Value::Int(1)), ("parent", Value::Int(parent))])
            )
            .unwrap_err(),
            Error::Denied
        );
    }
}

#[test]
fn malformed_paths_and_nonfinite_portable_values_fail_before_encoding() {
    assert!(json_path(&serde_json::json!({}), "$.missing[").is_err());
    assert!(serde_json::to_vec(&Value::Float(f64::NAN)).is_err());
    assert!(serde_json::to_vec(&Value::Array(vec![Value::Float(f64::INFINITY)])).is_err());
    let a = encode_key(&vec![Value::Int(i64::MIN)]).unwrap();
    let b = encode_key(&vec![Value::Int(-1)]).unwrap();
    let c = encode_key(&vec![Value::Int(i64::MAX)]).unwrap();
    assert!(a < b && b < c);
}

#[test]
fn staged_cas_versions_advance_and_array_removal_cannot_shift_hidden_values() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [10; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "docs",
        vec![
            column("id", DataType::Int),
            column("attrs", DataType::Json { schema: None }),
        ],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&admin).unwrap();
    let original = row([
        ("id", Value::Int(1)),
        (
            "attrs",
            Value::Json(serde_json::json!({"a":["public","secret","secret"]})),
        ),
    ]);
    tx.insert("docs", original.clone()).unwrap();
    let before = tx
        .get_versioned("docs", &vec![Value::Int(1)])
        .unwrap()
        .unwrap()
        .version;
    tx.put("docs", original.clone()).unwrap();
    assert!(
        !tx.compare_and_set("docs", &vec![Value::Int(1)], Some(&before), original)
            .unwrap()
    );
    tx.grant(
        "writer",
        "t",
        "docs",
        AccessPolicy {
            read: true,
            write: true,
            denied_paths: BTreeMap::from([("attrs".into(), vec!["$.a[1]".into()])]),
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("seed").unwrap();
    let mut tx = db.begin(&db.session("writer", "t")).unwrap();
    assert_eq!(
        tx.patch_json("docs", &vec![Value::Int(1)], "attrs", "$.a[0]", None)
            .unwrap_err(),
        Error::Denied
    );
}

#[test]
fn revocation_during_a_statement_prevents_result_emission() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path(), [11; 32]).unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "records",
        vec![column("id", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::Durable,
    ))
    .unwrap();
    tx.insert("records", row([("id", Value::Int(1))])).unwrap();
    tx.grant(
        "reader",
        "t",
        "records",
        AccessPolicy {
            read: true,
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("setup").unwrap();
    let mut reader = db.begin(&db.session("reader", "t")).unwrap();
    let result = reader.statement(|reader| {
        let result = reader.get("records", &vec![Value::Int(1)])?;
        let mut admin_tx = db.begin(&admin)?;
        admin_tx.grant("reader", "t", "records", AccessPolicy::default())?;
        admin_tx.commit("revoke")?;
        Ok(result)
    });
    assert_eq!(result.unwrap_err(), Error::Denied);
}

#[test]
fn unreadable_catalog_descriptions_do_not_reveal_existence() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("t");
    let mut tx = db.begin(&admin).unwrap();
    tx.create_table(Table::new(
        "private",
        vec![column("id", DataType::Int)],
        vec!["id".into()],
        StoragePolicy::MemoryOnly,
    ))
    .unwrap();
    tx.commit("schema").unwrap();
    let tx = db.begin(&db.session("reader", "t")).unwrap();
    assert_eq!(tx.readable_table("private").unwrap_err(), Error::Denied);
    assert_eq!(tx.readable_table("missing").unwrap_err(), Error::Denied);
}

#[test]
fn public_catalog_omits_unreadable_tables_columns_and_policy_expressions() {
    let db = Database::memory().unwrap();
    let admin = db.admin_session("team");
    let mut tx = db.begin(&admin).unwrap();
    for name in ["visible", "private"] {
        let mut table = Table::new(
            name,
            vec![
                column("id", DataType::Int),
                column("secret", DataType::Text),
                column("hidden", DataType::Text),
                column("document", DataType::Json { schema: None }),
            ],
            vec!["id".into(), "secret".into()],
            StoragePolicy::MemoryOnly,
        );
        table.hidden_fields.insert("hidden".into());
        tx.create_table(table).unwrap();
    }
    tx.grant(
        "reader",
        "team",
        "visible",
        AccessPolicy {
            read: true,
            denied_fields: BTreeSet::from(["secret".into()]),
            denied_paths: BTreeMap::from([("document".into(), vec!["$.private".into()])]),
            ..Default::default()
        },
    )
    .unwrap();
    tx.commit("catalog-setup").unwrap();
    let tx = db.begin(&db.session("reader", "team")).unwrap();
    let catalog = tx.catalog().unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].name, "visible");
    assert_eq!(
        catalog[0]
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["id"]
    );
    assert!(catalog[0].primary_key.is_empty());
    assert!(
        db.begin(&db.session("reader", "other"))
            .unwrap()
            .catalog()
            .unwrap()
            .is_empty()
    );
    let mut revoke = db.begin(&admin).unwrap();
    revoke
        .grant("reader", "team", "visible", AccessPolicy::default())
        .unwrap();
    revoke.commit("catalog-revoke").unwrap();
    assert_eq!(tx.catalog().unwrap_err(), Error::Denied);
}
