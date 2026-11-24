//! Related search fields stay exact: the postings of an indexed row always equal what a
//! fresh derivation over the current related rows gives, and reading them needs the same
//! authority as reading the join.
use super::*;

fn column(name: &str, data_type: DataType, nullable: bool) -> Column {
    Column {
        name: name.into(),
        data_type,
        nullable,
    }
}

fn relation(table: &str, many: bool) -> SearchRelation {
    SearchRelation {
        table: table.into(),
        columns: vec!["author".into()],
        many,
    }
}

/// `notes.text` searches a note's body and its author's name; `people.who` searches a
/// person's name and the bodies of their notes.
fn note_index() -> SearchIndex {
    let mut index = SearchIndex::new("text", [("body".into(), 1.0), ("author.name".into(), 2.0)]);
    index
        .related
        .insert("author".into(), relation("people", false));
    index
}
fn people_index() -> SearchIndex {
    let mut index = SearchIndex::new("who", [("name".into(), 1.0), ("notes.body".into(), 1.0)]);
    index
        .related
        .insert("notes".into(), relation("notes", true));
    index
}

fn schema(tx: &mut Transaction, storage: StoragePolicy) {
    tx.create_table(Table::new(
        "people",
        vec![
            column("id", DataType::Int, false),
            column("name", DataType::Text, false),
            column("secret", DataType::Text, true),
        ],
        vec!["id".into()],
        storage,
    ))
    .unwrap();
    let mut notes = Table::new(
        "notes",
        vec![
            column("id", DataType::Int, false),
            column("author", DataType::Int, true),
            column("body", DataType::Text, false),
        ],
        vec!["id".into()],
        storage,
    );
    notes.foreign_keys.push(ForeignKey {
        columns: vec!["author".into()],
        parent_table: "people".into(),
        parent_columns: vec!["id".into()],
        on_delete: ReferentialAction::SetNull,
    });
    tx.create_table(notes).unwrap();
    tx.create_index(
        "notes",
        OrderedIndex {
            name: "notes_author".into(),
            columns: vec!["author".into()],
            unique: false,
            state: IndexState::Ready,
        },
    )
    .unwrap();
    tx.create_search_index("notes", note_index()).unwrap();
    tx.create_search_index("people", people_index()).unwrap();
}

fn person(id: i64, name: &str) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("name".into(), Value::Text(name.into())),
        ("secret".into(), Value::Null),
    ])
}
fn note(id: i64, author: Option<i64>, body: &str) -> Row {
    Row::from([
        ("id".into(), Value::Int(id)),
        ("author".into(), author.map_or(Value::Null, Value::Int)),
        ("body".into(), Value::Text(body.into())),
    ])
}

fn library() -> Database {
    seeded(Database::memory().unwrap(), StoragePolicy::MemoryOnly)
}
fn seeded(db: Database, storage: StoragePolicy) -> Database {
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    schema(&mut tx, storage);
    tx.commit("schema").unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.insert("people", person(1, "Alice Walker")).unwrap();
    tx.insert("people", person(2, "Bob Stone")).unwrap();
    tx.insert("notes", note(10, Some(1), "cotton shirt care"))
        .unwrap();
    tx.insert("notes", note(11, Some(1), "linen trousers"))
        .unwrap();
    tx.insert("notes", note(12, Some(2), "wool socks")).unwrap();
    tx.insert("notes", note(13, None, "orphan cotton")).unwrap();
    tx.commit("seed").unwrap();
    db
}

fn found(tx: &mut Transaction, table: &str, index: &str, query: &str) -> Vec<i64> {
    let mut ids = tx
        .search(table, index, query, 100)
        .unwrap()
        .hits
        .iter()
        .map(|hit| match hit.key[0] {
            Value::Int(id) => id,
            _ => unreachable!(),
        })
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids
}

/// Stored derived state, postings and statistics all equal a fresh derivation.
fn exact(tx: &Transaction) {
    for entry in tx.working.records.iter() {
        let (key, stored) = entry.unwrap();
        let t = &tx.working.tables[&stored.table];
        let (derived, _) =
            related::derive_row(&tx.working, t, &stored.tenant, &stored.row).unwrap();
        assert_eq!(derived, stored.derived, "{key}");
    }
    assert_eq!(tx.working.access, build_access(&tx.working).unwrap());
    assert_eq!(
        tx.working.text_stats,
        build_text_stats(&tx.working).unwrap()
    );
}

#[test]
fn catalogs_without_relations_serialize_unchanged() {
    let plain = SearchIndex::new("text", [("body".into(), 1.0)]);
    let json = serde_json::to_string(&plain).unwrap();
    assert!(!json.contains("related"));
    assert_eq!(serde_json::from_str::<SearchIndex>(&json).unwrap(), plain);
}

#[test]
fn related_definitions_reject_what_is_not_one_declared_hop() {
    let db = library();
    type Spoil<'a> = (&'a str, &'a dyn Fn(&mut SearchIndex));
    let attempts: [Spoil; 7] = [
        ("field without a relation", &|index| {
            index.related.clear();
        }),
        ("relation without a field", &|index| {
            index.fields.remove("author.name");
        }),
        ("unknown table", &|index| {
            index.related.get_mut("author").unwrap().table = "nobody".into();
        }),
        ("no such foreign key", &|index| {
            index.related.get_mut("author").unwrap().columns = vec!["id".into()];
        }),
        ("self reference", &|index| {
            index.related.get_mut("author").unwrap().table = "notes".into();
        }),
        ("column that is not text", &|index| {
            index.fields.remove("author.name");
            index.fields.insert("author.id".into(), 1.0);
        }),
        ("wrong direction", &|index| {
            index.related.get_mut("author").unwrap().many = true;
        }),
    ];
    for (what, spoil) in attempts {
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        let mut index = note_index();
        index.name = "other".into();
        spoil(&mut index);
        assert!(
            matches!(
                tx.create_search_index("notes", index),
                Err(Error::Validation(_))
            ),
            "{what}"
        );
        assert_eq!(tx.table("notes").unwrap().search.len(), 1, "{what}");
    }
    // What a relation stands on cannot be removed from under it.
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert!(tx.drop_index("notes", "notes_author").is_err());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(found(&mut tx, "people", "who", "linen"), [1]);
    exact(&tx);
}

#[test]
fn related_text_is_indexed_on_create_and_survives_reload() {
    let directory = tempfile::tempdir().unwrap();
    {
        let db = Database::open(directory.path(), [7; 32]).unwrap();
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        tx.create_table(Table::new(
            "people",
            vec![
                column("id", DataType::Int, false),
                column("name", DataType::Text, false),
                column("secret", DataType::Text, true),
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
        tx.commit("people").unwrap();
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        tx.insert("people", person(1, "Alice Walker")).unwrap();
        tx.commit("alice").unwrap();
        // The second table and both indexes arrive over rows that already exist.
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        let mut notes = Table::new(
            "notes",
            vec![
                column("id", DataType::Int, false),
                column("author", DataType::Int, true),
                column("body", DataType::Text, false),
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        );
        notes.foreign_keys.push(ForeignKey {
            columns: vec!["author".into()],
            parent_table: "people".into(),
            parent_columns: vec!["id".into()],
            on_delete: ReferentialAction::Restrict,
        });
        tx.create_table(notes).unwrap();
        tx.create_index(
            "notes",
            OrderedIndex {
                name: "notes_author".into(),
                columns: vec!["author".into()],
                unique: false,
                state: IndexState::Ready,
            },
        )
        .unwrap();
        tx.commit("notes").unwrap();
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        tx.insert("notes", note(10, Some(1), "cotton shirt"))
            .unwrap();
        tx.commit("row").unwrap();
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        tx.create_search_index("notes", note_index()).unwrap();
        tx.create_search_index("people", people_index()).unwrap();
        assert_eq!(found(&mut tx, "notes", "text", "walker"), [10]);
        assert_eq!(found(&mut tx, "people", "who", "cotton"), [1]);
        tx.commit("indexes").unwrap();
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        tx.put("people", person(1, "Alice Rivers")).unwrap();
        tx.commit("rename").unwrap();
    }
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    db.check_integrity().unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(found(&mut tx, "notes", "text", "rivers"), [10]);
    assert!(found(&mut tx, "notes", "text", "walker").is_empty());
    assert_eq!(found(&mut tx, "people", "who", "shirt"), [1]);
    exact(&tx);
}

#[test]
fn parent_and_child_writes_keep_postings_exact() {
    let db = library();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    exact(&tx);
    assert_eq!(found(&mut tx, "notes", "text", "alice"), [10, 11]);
    assert_eq!(found(&mut tx, "people", "who", "cotton"), [1]);

    // A parent's text changes: every note that references it follows, no other does.
    tx.put("people", person(1, "Carol Walker")).unwrap();
    exact(&tx);
    assert!(found(&mut tx, "notes", "text", "alice").is_empty());
    assert_eq!(found(&mut tx, "notes", "text", "carol"), [10, 11]);
    assert_eq!(found(&mut tx, "notes", "text", "bob"), [12]);

    // A child is added, moved to another parent, reworded and deleted.
    tx.insert("notes", note(14, Some(2), "denim jacket"))
        .unwrap();
    exact(&tx);
    assert_eq!(found(&mut tx, "people", "who", "denim"), [2]);
    tx.put("notes", note(14, Some(1), "denim jacket")).unwrap();
    exact(&tx);
    assert_eq!(found(&mut tx, "people", "who", "denim"), [1]);
    assert_eq!(found(&mut tx, "notes", "text", "carol"), [10, 11, 14]);
    tx.put("notes", note(14, Some(1), "twill jacket")).unwrap();
    exact(&tx);
    assert!(found(&mut tx, "people", "who", "denim").is_empty());
    assert_eq!(found(&mut tx, "people", "who", "twill"), [1]);

    // A savepoint rollback restores the postings with the rows.
    let savepoint = tx.savepoint();
    tx.delete("notes", &vec![Value::Int(14)]).unwrap();
    exact(&tx);
    assert!(found(&mut tx, "people", "who", "twill").is_empty());
    tx.rollback_to(savepoint).unwrap();
    exact(&tx);
    assert_eq!(found(&mut tx, "people", "who", "twill"), [1]);

    // Deleting a parent sets its notes' reference to NULL: they lose the related text.
    tx.delete("people", &vec![Value::Int(1)]).unwrap();
    exact(&tx);
    assert!(found(&mut tx, "notes", "text", "carol").is_empty());
    assert_eq!(found(&mut tx, "notes", "text", "cotton"), [10, 13]);
    tx.commit("writes").unwrap();

    let tx = db.begin(&db.admin_session("t")).unwrap();
    exact(&tx);
}

#[test]
fn phrases_never_span_children_and_too_many_children_reject_the_write() {
    let db = library();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    // Alice's notes read "cotton shirt care" and "linen trousers": a phrase inside one
    // note matches, the words that end one and start the next do not.
    assert_eq!(found(&mut tx, "people", "who", "\"shirt care\""), [1]);
    assert!(found(&mut tx, "people", "who", "\"care linen\"").is_empty());

    for id in 0..(related::MAX_RELATED_CHILDREN as i64 - 1) {
        tx.insert("notes", note(100 + id, Some(2), "filler"))
            .unwrap();
    }
    exact(&tx);
    // Bob now has exactly the most notes one row may gather; one more is refused whole.
    let savepoint = tx.savepoint();
    assert!(matches!(
        tx.insert("notes", note(999, Some(2), "overflow")),
        Err(Error::ResourceLimit(_))
    ));
    tx.rollback_to(savepoint).unwrap();
    assert!(found(&mut tx, "notes", "text", "overflow").is_empty());
    exact(&tx);
}

#[test]
fn related_fields_need_whole_read_of_the_related_table_and_join_columns() {
    let db = library();
    let read = || AccessPolicy {
        read: true,
        ..AccessPolicy::default()
    };
    let cases: [(&str, Option<AccessPolicy>, AccessPolicy, bool); 6] = [
        ("everything readable", Some(read()), read(), true),
        ("no grant on the related table", None, read(), false),
        (
            "related column hidden",
            Some(AccessPolicy {
                denied_fields: ["name".into()].into_iter().collect(),
                ..read()
            }),
            read(),
            false,
        ),
        (
            "related rows filtered",
            Some(AccessPolicy {
                using: Some(Expr::Literal(Value::Bool(true))),
                ..read()
            }),
            read(),
            false,
        ),
        (
            "join column hidden",
            Some(read()),
            AccessPolicy {
                denied_fields: ["author".into()].into_iter().collect(),
                ..read()
            },
            false,
        ),
        (
            "unrelated column of the related table hidden",
            Some(AccessPolicy {
                denied_fields: ["secret".into()].into_iter().collect(),
                ..read()
            }),
            read(),
            true,
        ),
    ];
    for (number, (what, people, notes, allowed)) in cases.into_iter().enumerate() {
        let user = format!("user{number}");
        let mut admin = db.begin(&db.admin_session("t")).unwrap();
        if let Some(policy) = people {
            admin.grant(&user, "t", "people", policy).unwrap();
        }
        admin.grant(&user, "t", "notes", notes).unwrap();
        admin.commit(format!("grant{number}")).unwrap();
        let mut tx = db.begin(&db.session(&user, "t")).unwrap();
        let search = tx.search("notes", "text", "alice", 10);
        let suggest = tx.search_suggest("notes", "text", None, "al", 10);
        if allowed {
            assert_eq!(search.unwrap().hits.len(), 2, "{what}");
            assert_eq!(suggest.unwrap().len(), 1, "{what}");
        } else {
            // Refused whole: the own field is not searched without the related one.
            assert!(matches!(search, Err(Error::Denied)), "{what}");
            assert!(matches!(suggest, Err(Error::Denied)), "{what}");
            assert!(
                matches!(tx.search("notes", "text", "cotton", 10), Err(Error::Denied)),
                "{what}"
            );
        }
    }
}

#[test]
fn restricted_callers_on_the_indexed_table_agree_with_the_reference_scan() {
    let db = library();
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "reader",
            "t",
            "people",
            AccessPolicy {
                read: true,
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    // A row condition on the indexed table keeps this caller on the scan path.
    admin
        .grant(
            "reader",
            "t",
            "notes",
            AccessPolicy {
                read: true,
                using: Some(Expr::Literal(Value::Bool(true))),
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grants").unwrap();
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    let mut reader = db.begin(&db.session("reader", "t")).unwrap();
    for query in [
        "alice",
        "author.name:walker",
        "cotton OR bob",
        "\"alice walker\"",
    ] {
        let shape = |results: SearchResults| {
            results
                .hits
                .iter()
                .map(|hit| (hit.key.clone(), hit.score.to_bits()))
                .collect::<Vec<_>>()
        };
        let whole = shape(admin.search("notes", "text", query, 100).unwrap());
        assert!(!whole.is_empty(), "{query}");
        assert_eq!(
            shape(reader.search("notes", "text", query, 100).unwrap()),
            whole,
            "{query}"
        );
    }
}

#[test]
fn a_parent_writer_needs_no_write_grant_on_the_indexed_table() {
    let db = library();
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    admin
        .grant(
            "clerk",
            "t",
            "people",
            AccessPolicy {
                read: true,
                write: true,
                ..AccessPolicy::default()
            },
        )
        .unwrap();
    admin.commit("grant").unwrap();
    let mut clerk = db.begin(&db.session("clerk", "t")).unwrap();
    assert!(clerk.put("notes", note(10, Some(1), "mine")).is_err());
    let mut clerk = db.begin(&db.session("clerk", "t")).unwrap();
    clerk.put("people", person(1, "Dana Walker")).unwrap();
    clerk.commit("rename").unwrap();
    let mut admin = db.begin(&db.admin_session("t")).unwrap();
    // The note's own row is untouched; only what the index says about it moved.
    assert_eq!(found(&mut admin, "notes", "text", "dana"), [10, 11]);
    assert_eq!(found(&mut admin, "notes", "text", "shirt"), [10]);
    exact(&admin);
}

#[test]
fn related_rewrites_conflict_with_a_concurrent_writer_of_the_indexed_row() {
    let db = library();
    let mut rename = db.begin(&db.admin_session("t")).unwrap();
    let mut edit = db.begin(&db.admin_session("t")).unwrap();
    rename.put("people", person(1, "Erin Walker")).unwrap();
    edit.put("notes", note(10, Some(1), "cotton shirt washed"))
        .unwrap();
    rename.commit("rename").unwrap();
    // The note's postings were rewritten under it: the second writer must not win with
    // postings derived from the old name.
    assert!(edit.commit("edit").is_err());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(found(&mut tx, "notes", "text", "erin"), [10, 11]);
    exact(&tx);
}

#[test]
fn tenants_never_share_related_text() {
    let db = library();
    let mut other = db.begin(&db.admin_session("u")).unwrap();
    other.insert("people", person(1, "Zed Other")).unwrap();
    other.insert("notes", note(10, Some(1), "private")).unwrap();
    other.commit("other").unwrap();
    let mut other = db.begin(&db.admin_session("u")).unwrap();
    assert_eq!(found(&mut other, "notes", "text", "zed"), [10]);
    assert!(found(&mut other, "notes", "text", "alice").is_empty());
    assert!(found(&mut other, "people", "who", "cotton").is_empty());
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert!(found(&mut tx, "notes", "text", "zed").is_empty());
    assert!(found(&mut tx, "people", "who", "private").is_empty());
    exact(&tx);
}

#[test]
fn related_fields_highlight_snippet_and_rank_by_attribute() {
    let db = library();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    let mut settings = SearchSettings {
        ranking: vec![RankingRule::Attribute],
        attribute_order: vec!["author.name".into(), "body".into()],
        ..SearchSettings::default()
    };
    settings.snippets.insert("author.name".into(), 1);
    tx.update_search_settings("notes", "text", settings)
        .unwrap();
    tx.commit("settings").unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    tx.insert("notes", note(20, Some(2), "a note about alice"))
        .unwrap();
    let request = SearchRequest {
        table: "notes".into(),
        index: "text".into(),
        query: "alice".into(),
        filters: vec![],
        facets: vec![],
        sort: None,
        offset: 0,
        limit: Some(10),
        after: None,
        highlight: Some(vec!["author.name".into()]),
        snippets: None,
        distinct: None,
        stats: vec![],
    };
    let response = tx.search_request(&request).unwrap();
    let keys = response
        .hits
        .iter()
        .map(|found| found.hit.key[0].clone())
        .collect::<Vec<_>>();
    // A match in the author's name outranks one in the body.
    assert_eq!(keys, [Value::Int(10), Value::Int(11), Value::Int(20)]);
    assert_eq!(response.hits[0].highlights[0].ranges, [(0, 5)]);
    assert_eq!(response.hits[0].snippets[0].field, "author.name");
    assert!(response.hits[2].highlights[0].ranges.is_empty());
    // A related field is searchable text only: it is no column to filter or sort by.
    let mut sorted = request.clone();
    sorted.sort = Some(SearchSort::Field {
        field: "author.name".into(),
        descending: false,
    });
    assert!(matches!(
        tx.search_request(&sorted),
        Err(Error::Validation(_))
    ));
    // Offsets of a to-many field index into the children's texts, one per line.
    let mut people = request.clone();
    people.table = "people".into();
    people.index = "who".into();
    people.query = "linen".into();
    people.highlight = Some(vec!["notes.body".into()]);
    let response = tx.search_request(&people).unwrap();
    let text = "cotton shirt care\nlinen trousers";
    assert_eq!(response.hits[0].highlights[0].ranges, [(18, 23)]);
    assert_eq!(&text[18..23], "linen");
}

#[test]
fn migrations_keep_related_postings_and_refuse_to_strand_a_relation() {
    let directory = tempfile::tempdir().unwrap();
    let db = seeded(
        Database::open(directory.path(), [9; 32]).unwrap(),
        StoragePolicy::Durable,
    );
    let migrate = |change: SchemaChange| {
        let mut tx = db.begin(&db.admin_session("t")).unwrap();
        let catalog = tx.admin_catalog().unwrap();
        let outcome = tx.apply_migration(&SchemaMigration {
            catalog_epoch: catalog.catalog_epoch,
            security_epoch: catalog.security_epoch,
            changes: vec![change],
            cascade: false,
        });
        if outcome.is_ok() {
            exact(&tx);
            tx.commit(format!("migration{}", catalog.catalog_epoch))
                .unwrap();
        }
        outcome.map(|_| ())
    };
    // A migration that rebuilds both tables' rows leaves the related postings exact.
    migrate(SchemaChange::AddColumn {
        table: "people".into(),
        column: column("city", DataType::Text, true),
        default: None,
    })
    .unwrap();
    migrate(SchemaChange::AddColumn {
        table: "notes".into(),
        column: column("pinned", DataType::Bool, true),
        default: None,
    })
    .unwrap();
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(found(&mut tx, "notes", "text", "alice"), [10, 11]);
    assert_eq!(found(&mut tx, "people", "who", "wool"), [2]);
    drop(tx);
    // Renaming or dropping what a relation names is refused, not followed or ignored.
    for change in [
        SchemaChange::RenameColumn {
            table: "people".into(),
            column: "name".into(),
            new_name: "label".into(),
        },
        SchemaChange::RenameColumn {
            table: "notes".into(),
            column: "author".into(),
            new_name: "writer".into(),
        },
        SchemaChange::RenameTable {
            table: "people".into(),
            new_name: "humans".into(),
        },
        SchemaChange::Constraints {
            table: "notes".into(),
            primary_key: vec!["id".into()],
            unique: vec![],
            foreign_keys: vec![],
            checks: vec![],
        },
    ] {
        assert!(migrate(change.clone()).is_err(), "{change:?}");
    }
    let mut tx = db.begin(&db.admin_session("t")).unwrap();
    assert_eq!(found(&mut tx, "notes", "text", "alice"), [10, 11]);
    exact(&tx);
}
