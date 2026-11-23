use super::*;

#[test]
fn independent_updates_and_deletes_do_not_revalidate_unrelated_rows() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let mut setup = db.begin(&session).unwrap();
    for name in ["independent", "unrelated"] {
        setup
            .create_table(Table::new(
                name,
                vec![Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                }],
                vec!["id".into()],
                StoragePolicy::Durable,
            ))
            .unwrap();
    }
    let row = |id| Row::from([("id".into(), Value::Int(id))]);
    setup.insert("independent", row(1)).unwrap();
    for id in 0..512 {
        setup.insert("unrelated", row(id)).unwrap();
    }
    setup.commit("independent-setup").unwrap();
    let mut update = db.begin(&session).unwrap();
    update.work = 10_000_000 - 64;
    update.put("independent", row(1)).unwrap();
    update.commit("bounded-update").unwrap();
    let mut delete = db.begin(&session).unwrap();
    delete.work = 10_000_000 - 64;
    assert!(delete.delete("independent", &vec![Value::Int(1)]).unwrap());
    delete.commit("bounded-delete").unwrap();
    db.check_integrity().unwrap();
}

#[test]
fn append_checks_primary_foreign_key_without_recharging_existing_children() {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let column = |name: &str, nullable| Column {
        name: name.into(),
        data_type: DataType::Text,
        nullable,
    };
    let mut setup = db.begin(&session).unwrap();
    setup
        .create_table(Table::new(
            "parents",
            vec![column("id", false)],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
    let mut children = Table::new(
        "children",
        vec![column("id", false), column("parent_id", true)],
        vec!["id".into()],
        StoragePolicy::Durable,
    );
    children.foreign_keys.push(ForeignKey {
        columns: vec!["parent_id".into()],
        parent_table: "parents".into(),
        parent_columns: vec!["id".into()],
        on_delete: Default::default(),
    });
    setup.create_table(children).unwrap();
    setup
        .insert(
            "parents",
            Row::from([("id".into(), Value::Text("p".into()))]),
        )
        .unwrap();
    let row = |id: String| {
        Row::from([
            ("id".into(), Value::Text(id)),
            ("parent_id".into(), Value::Text("p".into())),
        ])
    };
    for n in 0..512 {
        setup.insert("children", row(format!("c{n}"))).unwrap();
    }
    setup.commit("setup").unwrap();
    let mut insert = db.begin(&session).unwrap();
    insert.work = 10_000_000 - 64;
    insert.insert("children", row("new".into())).unwrap();
    insert.commit("append").unwrap();
    db.check_integrity().unwrap();
}
