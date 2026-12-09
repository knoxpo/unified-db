use crate::*;
use db_core::{Database, Session, Transaction};
use db_schema::diff::{Options, plan};

/// Runs operations the way the server does: statements inside a transaction return rows,
/// a lone write commits and returns only its receipt.
pub(crate) struct Embedded {
    db: Database,
    session: Session,
    open: BTreeMap<u64, Transaction>,
    next: u64,
    pub log: Vec<String>,
}
impl Embedded {
    fn one(&mut self, tx: &mut Transaction, operation: Operation) -> db_core::Result<Output> {
        match operation {
            Operation::Sql { query, params } => {
                self.log.push(query.clone());
                let result = db_sql::execute(tx, &query, &params)?;
                Ok(Output::Rows {
                    columns: result.columns,
                    rows: result.rows,
                    affected: result.affected,
                })
            }
            Operation::Traverse {
                table,
                start,
                hops,
                inbound,
            } => Ok(Output::Records(
                tx.traverse(&table, &start, hops, inbound)?
                    .rows
                    .into_iter()
                    .map(|row| row.values())
                    .collect(),
            )),
            Operation::Search {
                table,
                index,
                query,
                limit,
            } => Ok(Output::Search(
                tx.search(&table, &index, &query, limit)?
                    .hits
                    .into_iter()
                    .map(|hit| db_core::wire::WireSearchHit {
                        key: hit.key,
                        row: hit.row.values(),
                        score: hit.score,
                    })
                    .collect(),
            )),
            Operation::PatchJson {
                table,
                key,
                field,
                path,
                replacement,
            } => {
                tx.patch_json(
                    &table,
                    &key,
                    &field,
                    &path,
                    replacement.map(db_core::Datum::input),
                )?;
                Ok(Output::Ok)
            }
            _ => Err(Error::Unsupported("operation".into())),
        }
    }
    fn dispatch(
        &mut self,
        id: Option<u64>,
        request: String,
        operation: Operation,
    ) -> db_core::Result<Output> {
        match (operation, id) {
            (Operation::Begin, None) => {
                self.next += 1;
                self.open.insert(self.next, self.db.begin(&self.session)?);
                Ok(Output::Transaction(self.next))
            }
            (Operation::Commit, Some(id)) => {
                let tx = self.open.remove(&id).ok_or(Error::NotFound)?;
                tx.commit(request).map(Output::Receipt)
            }
            (Operation::Rollback, Some(id)) => {
                self.open.remove(&id).ok_or(Error::NotFound)?.rollback()?;
                Ok(Output::Ok)
            }
            (operation, Some(id)) => {
                let mut tx = self.open.remove(&id).ok_or(Error::NotFound)?;
                let output = self.one(&mut tx, operation);
                self.open.insert(id, tx);
                output
            }
            (operation, None) => {
                let mut tx = self.db.begin(&self.session)?;
                let output = self.one(&mut tx, operation)?;
                if tx.has_writes() {
                    tx.commit(request).map(Output::Receipt)
                } else {
                    tx.rollback()?;
                    Ok(output)
                }
            }
        }
    }
}
impl Executor for Embedded {
    fn execute(
        &mut self,
        transaction: Option<u64>,
        request_id: String,
        operation: Operation,
    ) -> std::result::Result<Output, ClientError> {
        self.dispatch(transaction, request_id, operation)
            .map_err(ClientError::Database)
    }
}

pub(crate) const SHOP: &str = include_str!("shop.udb");

pub(crate) fn shop() -> (tempfile::TempDir, Orm<Embedded>) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [9; 32]).unwrap();
    let schema = db_schema::parse(SHOP).unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    plan(&schema, &tx.admin_catalog().unwrap(), Options::default())
        .unwrap()
        .apply(&mut tx)
        .unwrap();
    tx.commit("schema").unwrap();
    let executor = Embedded {
        db,
        session,
        open: BTreeMap::new(),
        next: 0,
        log: Vec::new(),
    };
    (directory, Orm::new(executor, schema).unwrap())
}
fn text(value: &str) -> Value {
    Value::Text(value.into())
}
fn values(pairs: &[(&str, Value)]) -> Vec<(String, Value)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}
fn write(pairs: &[(&str, Value)]) -> Write {
    Write {
        values: values(pairs),
        nested: Vec::new(),
    }
}
fn get<'a>(record: &'a Record, field: &str) -> &'a Value {
    match &record[field] {
        Node::Value(value) => value,
        other => panic!("{field} is {other:?}"),
    }
}
fn many<'a>(record: &'a Record, relation: &str) -> &'a [Record] {
    match &record[relation] {
        Node::Many(records) => records,
        other => panic!("{relation} is {other:?}"),
    }
}
fn include(relation: &str, query: Query) -> Vec<(String, Query)> {
    vec![(relation.to_string(), query)]
}
fn relation(name: &str, quantifier: Quantifier, filter: Option<Filter>) -> Filter {
    Filter::Relation {
        relation: name.into(),
        quantifier,
        filter: filter.map(Box::new),
    }
}
fn compare(field: &str, op: Op, value: Value) -> Filter {
    Filter::Compare {
        field: field.into(),
        op,
        value,
    }
}
fn names(records: &[Record]) -> Vec<String> {
    records
        .iter()
        .map(|r| match get(r, "name") {
            Value::Text(name) => name.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// Ann (admin, 40) manages Bob (30) and Cy (no age). Ann wrote posts 1 and 2, Bob post 3.
fn seed(orm: &mut Orm<Embedded>) -> Record {
    let ann = Write {
        values: values(&[
            ("email", text("ann@x")),
            ("name", text("Ann")),
            ("role", text("ADMIN")),
            ("age", Value::Int(40)),
        ]),
        nested: vec![
            (
                "posts".into(),
                Nested::Create(vec![
                    write(&[
                        ("id", Value::Int(1)),
                        ("title", text("Hello 100%")),
                        ("views", Value::Int(10)),
                    ]),
                    write(&[
                        ("id", Value::Int(2)),
                        ("title", text("Second")),
                        ("published", Value::Bool(true)),
                    ]),
                ]),
            ),
            (
                "profile".into(),
                Nested::Create(vec![write(&[
                    ("id", Value::Int(1)),
                    ("bio", text("writes")),
                ])]),
            ),
            (
                "reports".into(),
                Nested::Create(vec![
                    Write {
                        values: values(&[
                            ("email", text("bob@x")),
                            ("name", text("Bob")),
                            ("age", Value::Int(30)),
                        ]),
                        nested: vec![(
                            "posts".into(),
                            Nested::Create(vec![write(&[
                                ("id", Value::Int(3)),
                                ("title", text("Bob writes")),
                            ])]),
                        )],
                    },
                    write(&[("email", text("cy@x")), ("name", text("Cy"))]),
                ]),
            ),
        ],
    };
    let ann = orm.create("User", ann, &Query::default()).unwrap();
    let bob = orm
        .find_unique(
            "User",
            &values(&[("email", text("bob@x"))]),
            &Query::default(),
        )
        .unwrap()
        .unwrap();
    for (user, post, stars) in [(&ann, 3, 5), (&bob, 1, 4), (&bob, 2, 2)] {
        let like = write(&[
            ("userId", get(user, "id").clone()),
            ("postId", Value::Int(post)),
            ("stars", Value::Int(stars)),
        ]);
        orm.create("Like", like, &Query::default()).unwrap();
    }
    ann
}

#[test]
fn nested_creates_fill_defaults_and_includes_read_them_back() {
    let (_directory, mut orm) = shop();
    let ann = seed(&mut orm);
    assert!(matches!(get(&ann, "id"), Value::Uuid(_)));
    assert!(matches!(get(&ann, "createdAt"), Value::Timestamp(t) if *t > 0));
    assert_eq!(get(&ann, "managerId"), &Value::Null);

    let query = Query {
        order: vec![("name".into(), false)],
        include: vec![
            (
                "posts".into(),
                Query {
                    order: vec![("id".into(), true)],
                    include: include(
                        "likes",
                        Query {
                            include: include("user", Query::default()),
                            ..Query::default()
                        },
                    ),
                    ..Query::default()
                },
            ),
            ("profile".into(), Query::default()),
            (
                "manager".into(),
                Query {
                    select: Some(vec!["name".into()]),
                    ..Query::default()
                },
            ),
        ],
        ..Query::default()
    };
    let users = orm.find_many("User", &query).unwrap();
    assert_eq!(names(&users), ["Ann", "Bob", "Cy"]);
    let posts = many(&users[0], "posts");
    assert_eq!(
        posts
            .iter()
            .map(|p| get(p, "id").clone())
            .collect::<Vec<_>>(),
        [Value::Int(2), Value::Int(1)]
    );
    assert_eq!(get(&posts[1], "views"), &Value::Int(10));
    assert_eq!(
        get(&posts[0], "views"),
        &Value::Int(0),
        "client-side default"
    );
    // Composite-key relation, two levels down, then back up to a to-one.
    let liker = match &many(&posts[1], "likes")[0]["user"] {
        Node::One(Some(user)) => user,
        other => panic!("{other:?}"),
    };
    assert_eq!(get(liker, "name"), &text("Bob"));
    assert!(matches!(&users[0]["profile"], Node::One(Some(p)) if get(p, "bio") == &text("writes")));
    assert_eq!(users[2]["profile"], Node::One(None));
    assert_eq!(users[0]["manager"], Node::One(None));
    let Node::One(Some(manager)) = &users[1]["manager"] else {
        panic!()
    };
    assert_eq!(
        manager.keys().collect::<Vec<_>>(),
        ["name"],
        "select trims the included record"
    );

    // Per-parent take and skip inside an include.
    let sliced = Query {
        filter: Some(Filter::eq("name", text("Ann"))),
        include: include(
            "posts",
            Query {
                take: Some(1),
                skip: Some(1),
                ..Query::default()
            },
        ),
        select: Some(vec!["email".into()]),
        ..Query::default()
    };
    let ann = orm.find_first("User", &sliced).unwrap().unwrap();
    assert_eq!(ann.keys().collect::<Vec<_>>(), ["email", "posts"]);
    assert_eq!(get(&many(&ann, "posts")[0], "id"), &Value::Int(2));
}

#[test]
fn filters_translate_to_the_same_rows_sql_returns() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    let mut find = |filter: Filter| {
        let query = Query {
            filter: Some(filter),
            order: vec![("name".into(), false)],
            ..Query::default()
        };
        names(&orm.find_many("User", &query).unwrap())
    };
    assert_eq!(find(compare("age", Op::Ge, Value::Int(30))), ["Ann", "Bob"]);
    assert_eq!(find(Filter::eq("age", Value::Null)), ["Cy"]);
    assert_eq!(find(compare("age", Op::Ne, Value::Null)), ["Ann", "Bob"]);
    assert_eq!(
        find(Filter::Not(Box::new(Filter::eq("role", text("ADMIN"))))),
        ["Bob", "Cy"]
    );
    let emails = Filter::In {
        field: "email".into(),
        values: vec![text("cy@x"), text("ann@x")],
        negated: false,
    };
    assert_eq!(find(emails), ["Ann", "Cy"]);
    assert_eq!(
        find(Filter::In {
            field: "email".into(),
            values: vec![],
            negated: false
        }),
        [""; 0]
    );
    let text_filter = |mode, value: &str, insensitive| Filter::Text {
        field: "name".into(),
        mode,
        text: value.into(),
        insensitive,
    };
    assert_eq!(find(text_filter(TextMode::StartsWith, "b", true)), ["Bob"]);
    assert_eq!(find(text_filter(TextMode::StartsWith, "b", false)), [""; 0]);
    assert_eq!(find(text_filter(TextMode::EndsWith, "y", false)), ["Cy"]);
    assert_eq!(
        find(Filter::Or(vec![
            Filter::eq("name", text("Cy")),
            Filter::eq("name", text("Bob"))
        ])),
        ["Bob", "Cy"]
    );

    // Relation quantifiers, including one nested inside another.
    let published = Filter::eq("published", Value::Bool(true));
    assert_eq!(
        find(relation("posts", Quantifier::Some, Some(published.clone()))),
        ["Ann"]
    );
    assert_eq!(find(relation("posts", Quantifier::None, None)), ["Cy"]);
    assert_eq!(
        find(relation(
            "posts",
            Quantifier::Every,
            Some(Filter::eq("published", Value::Bool(false)))
        )),
        ["Bob", "Cy"]
    );
    assert_eq!(
        find(relation(
            "manager",
            Quantifier::Is,
            Some(Filter::eq("name", text("Ann")))
        )),
        ["Bob", "Cy"]
    );
    assert_eq!(find(relation("manager", Quantifier::IsNot, None)), ["Ann"]);
    assert_eq!(find(relation("profile", Quantifier::Is, None)), ["Ann"]);
    let liked_by_bob = relation(
        "likes",
        Quantifier::Some,
        Some(relation(
            "user",
            Quantifier::Is,
            Some(Filter::eq("name", text("Bob"))),
        )),
    );
    assert_eq!(
        find(relation("posts", Quantifier::Some, Some(liked_by_bob))),
        ["Ann"]
    );

    // A wildcard in the search text is data, not a pattern.
    let mut titled = |needle: &str| {
        let query = Query {
            filter: Some(Filter::Text {
                field: "title".into(),
                mode: TextMode::Contains,
                text: needle.into(),
                insensitive: false,
            }),
            ..Query::default()
        };
        orm.find_many("Post", &query).unwrap().len()
    };
    assert_eq!(
        (titled("100%"), titled("%"), titled("_"), titled("e")),
        (1, 1, 0, 3)
    );
}

#[test]
fn values_never_reach_the_statement_text() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    let hostile = "x' OR '1'='1";
    let query = Query {
        filter: Some(Filter::eq("email", text(hostile))),
        ..Query::default()
    };
    assert!(orm.find_many("User", &query).unwrap().is_empty());
    orm.create(
        "User",
        write(&[("email", text(hostile)), ("name", text(hostile))]),
        &Query::default(),
    )
    .unwrap();
    assert_eq!(orm.find_many("User", &query).unwrap().len(), 1);
    orm.update_many(
        "User",
        Some(&Filter::eq("name", text(hostile))),
        values(&[("age", Value::Int(1))]),
    )
    .unwrap();
    assert!(
        orm.executor().log.iter().all(|sql| !sql.contains("OR '1'")),
        "{:#?}",
        orm.executor().log
    );
    // Names come only from the schema; an unknown one never becomes SQL.
    let bad = Query {
        filter: Some(Filter::eq("email\" = 1 --", text("x"))),
        ..Query::default()
    };
    assert!(matches!(
        orm.find_many("User", &bad),
        Err(OrmError::Invalid(_))
    ));
}

#[test]
fn updates_apply_nested_writes_and_bulk_changes() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    let key = |email: &str| values(&[("email", text(email))]);
    let post = |id: i64| values(&[("id", Value::Int(id))]);

    // Move post 3 to Ann, delete post 2, add post 4, and hand Cy to Bob.
    let update = Write {
        values: values(&[("age", Value::Int(41))]),
        nested: vec![
            ("posts".into(), Nested::Connect(vec![post(3)])),
            ("posts".into(), Nested::Delete(vec![post(2)])),
            (
                "posts".into(),
                Nested::Create(vec![write(&[
                    ("id", Value::Int(4)),
                    ("title", text("Fourth")),
                ])]),
            ),
            ("reports".into(), Nested::Disconnect(vec![key("cy@x")])),
        ],
    };
    let query = Query {
        include: include("posts", Query::default()),
        ..Query::default()
    };
    let ann = orm.update("User", &key("ann@x"), update, &query).unwrap();
    assert_eq!(get(&ann, "age"), &Value::Int(41));
    let ids: Vec<_> = many(&ann, "posts")
        .iter()
        .map(|p| get(p, "id").clone())
        .collect();
    assert_eq!(ids, [Value::Int(1), Value::Int(3), Value::Int(4)]);
    let cy = orm
        .find_unique("User", &key("cy@x"), &Query::default())
        .unwrap()
        .unwrap();
    assert_eq!(get(&cy, "managerId"), &Value::Null);

    // The owning side: connect by a unique key, then disconnect.
    let connect = Write {
        values: vec![],
        nested: vec![("manager".into(), Nested::Connect(vec![key("bob@x")]))],
    };
    let cy = orm
        .update(
            "User",
            &key("cy@x"),
            connect,
            &Query {
                include: include("manager", Query::default()),
                ..Query::default()
            },
        )
        .unwrap();
    assert!(matches!(&cy["manager"], Node::One(Some(m)) if get(m, "name") == &text("Bob")));
    let disconnect = Write {
        values: vec![],
        nested: vec![("manager".into(), Nested::Disconnect(vec![]))],
    };
    let cy = orm
        .update("User", &key("cy@x"), disconnect, &Query::default())
        .unwrap();
    assert_eq!(get(&cy, "managerId"), &Value::Null);
    // A required relation cannot be disconnected, and someone else's post cannot be deleted through Bob.
    let required = Write {
        values: vec![],
        nested: vec![("author".into(), Nested::Disconnect(vec![]))],
    };
    assert!(matches!(
        orm.update("Post", &post(1), required, &Query::default()),
        Err(OrmError::Invalid(_))
    ));
    let foreign = Write {
        values: vec![],
        nested: vec![("posts".into(), Nested::Delete(vec![post(1)]))],
    };
    assert!(matches!(
        orm.update("User", &key("bob@x"), foreign, &Query::default()),
        Err(OrmError::NotFound)
    ));
    assert_eq!(
        orm.count("Post", None).unwrap(),
        3,
        "the failed update changed nothing"
    );

    // Bulk changes through a relation filter.
    let by_admin = relation(
        "author",
        Quantifier::Is,
        Some(Filter::eq("role", text("ADMIN"))),
    );
    assert_eq!(
        orm.update_many(
            "Post",
            Some(&by_admin),
            values(&[("published", Value::Bool(true))])
        )
        .unwrap(),
        3
    );
    assert_eq!(
        orm.count("Post", Some(&Filter::eq("published", Value::Bool(true))))
            .unwrap(),
        3
    );
    assert_eq!(orm.delete_many("Post", Some(&by_admin)).unwrap(), 3);
    assert_eq!(
        orm.count("Like", None).unwrap(),
        0,
        "the core cascaded the delete"
    );

    // Upsert takes the update branch when the key exists, the create branch otherwise.
    let create = write(&[("email", text("dee@x")), ("name", text("Dee"))]);
    let rename = write(&[("name", text("Dee II"))]);
    let dee = orm
        .upsert(
            "User",
            &key("dee@x"),
            create.clone(),
            rename.clone(),
            &Query::default(),
        )
        .unwrap();
    assert_eq!(get(&dee, "name"), &text("Dee"));
    let dee = orm
        .upsert("User", &key("dee@x"), create, rename, &Query::default())
        .unwrap();
    assert_eq!(get(&dee, "name"), &text("Dee II"));
    let gone = orm
        .delete("User", &key("dee@x"), &Query::default())
        .unwrap();
    assert_eq!(get(&gone, "name"), &text("Dee II"));
    assert!(matches!(
        orm.delete("User", &key("dee@x"), &Query::default()),
        Err(OrmError::NotFound)
    ));
    assert!(matches!(
        orm.find_unique("User", &values(&[("name", text("Ann"))]), &Query::default()),
        Err(OrmError::Invalid(_))
    ));
}

#[test]
fn a_failed_nested_write_leaves_nothing_behind() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    let before = (
        orm.count("User", None).unwrap(),
        orm.count("Post", None).unwrap(),
    );
    // The second nested post collides with an existing primary key.
    let eve = Write {
        values: values(&[("email", text("eve@x")), ("name", text("Eve"))]),
        nested: vec![(
            "posts".into(),
            Nested::Create(vec![
                write(&[("id", Value::Int(50)), ("title", text("fine"))]),
                write(&[("id", Value::Int(1)), ("title", text("collides"))]),
            ]),
        )],
    };
    assert!(matches!(
        orm.create("User", eve, &Query::default()),
        Err(OrmError::Client(ClientError::Database(Error::Constraint)))
    ));
    assert_eq!(
        (
            orm.count("User", None).unwrap(),
            orm.count("Post", None).unwrap()
        ),
        before
    );
    assert!(matches!(
        orm.create(
            "User",
            write(&[("name", text("No email"))]),
            &Query::default()
        ),
        Err(OrmError::Invalid(_))
    ));

    // A caller-driven transaction rolls back as a whole, and a nested call joins it.
    let result: Result<()> = orm.transaction(|orm| {
        orm.create(
            "User",
            write(&[("email", text("fay@x")), ("name", text("Fay"))]),
            &Query::default(),
        )?;
        assert_eq!(
            orm.count("User", None)?,
            before.0 + 1,
            "reads see the transaction's own writes"
        );
        Err(OrmError::Invalid("caller changed its mind".into()))
    });
    assert!(result.is_err());
    assert_eq!(orm.count("User", None).unwrap(), before.0);
}

#[test]
fn paging_and_aggregates() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    for id in 10..15 {
        let author = orm.find_first("User", &Query::default()).unwrap().unwrap();
        orm.create(
            "Post",
            write(&[
                ("id", Value::Int(id)),
                ("authorId", get(&author, "id").clone()),
                ("title", text("more")),
                ("views", Value::Int(id)),
            ]),
            &Query::default(),
        )
        .unwrap();
    }
    let ids = |orm: &mut Orm<Embedded>, query: Query| -> Vec<i64> {
        orm.find_many("Post", &query)
            .unwrap()
            .iter()
            .map(|p| match get(p, "id") {
                Value::Int(id) => *id,
                other => panic!("{other:?}"),
            })
            .collect()
    };
    assert_eq!(
        ids(
            &mut orm,
            Query {
                take: Some(3),
                skip: Some(2),
                ..Query::default()
            }
        ),
        [3, 10, 11]
    );
    let cursor = Some(values(&[("id", Value::Int(11))]));
    assert_eq!(
        ids(
            &mut orm,
            Query {
                cursor: cursor.clone(),
                take: Some(2),
                ..Query::default()
            }
        ),
        [11, 12]
    );
    let back = Query {
        cursor: cursor.clone(),
        order: vec![("id".into(), true)],
        skip: Some(1),
        take: Some(2),
        ..Query::default()
    };
    assert_eq!(ids(&mut orm, back), [10, 3]);
    let unordered = Query {
        cursor,
        order: vec![("title".into(), false)],
        ..Query::default()
    };
    assert!(matches!(
        orm.find_many("Post", &unordered),
        Err(OrmError::Invalid(_))
    ));
    // A composite key pages lexicographically.
    let likes = orm.find_many("Like", &Query::default()).unwrap();
    let second: Key = ["userId", "postId"]
        .iter()
        .map(|f| (f.to_string(), get(&likes[1], f).clone()))
        .collect();
    let rest = orm
        .find_many(
            "Like",
            &Query {
                cursor: Some(second),
                ..Query::default()
            },
        )
        .unwrap();
    assert_eq!(rest, likes[1..]);

    let stats = orm
        .aggregate(
            "Post",
            None,
            &[
                Aggregate::Count,
                Aggregate::Sum("views".into()),
                Aggregate::Max("views".into()),
                Aggregate::Min("title".into()),
            ],
        )
        .unwrap();
    assert_eq!(
        stats,
        [
            Value::Int(8),
            Value::Int(70),
            Value::Int(14),
            text("Bob writes")
        ]
    );
    let groups = orm
        .group_by("Post", &["published".into()], None, &[Aggregate::Count])
        .unwrap();
    assert_eq!(
        groups,
        [
            (vec![Value::Bool(false)], vec![Value::Int(7)]),
            (vec![Value::Bool(true)], vec![Value::Int(1)])
        ]
    );
}

/// The runtime adds no authority: a default-deny session is refused exactly as raw SQL is.
#[test]
fn authorization_is_the_cores() {
    let (_directory, mut orm) = shop();
    seed(&mut orm);
    orm.executor().session = orm.executor().db.session("guest", "tenant");
    let denied = |result: Result<Vec<Record>>| {
        matches!(
            result,
            Err(OrmError::Client(ClientError::Database(Error::Denied)))
        )
    };
    assert!(denied(orm.find_many("User", &Query::default())));
    assert!(denied(orm.find_many(
        "User",
        &Query {
            include: include("posts", Query::default()),
            ..Query::default()
        }
    )));
    assert!(matches!(
        orm.query_raw("SELECT \"id\" FROM \"User\"", vec![]),
        Err(OrmError::Client(ClientError::Database(Error::Denied)))
    ));
    let create = orm.create(
        "User",
        write(&[("email", text("g@x")), ("name", text("G"))]),
        &Query::default(),
    );
    assert!(matches!(
        create,
        Err(OrmError::Client(ClientError::Database(Error::Denied)))
    ));
}

/// The checked-in clients are exactly what the generators emit for the test schema, so the
/// workspace build compiles generator output. Set `UPDATE_GENERATED=1` to refresh it.
#[test]
fn the_checked_in_client_is_current_generator_output() {
    let generated = db_schema::generate::rust(&db_schema::parse(SHOP).unwrap()).unwrap();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/generated_shop.rs");
    if std::env::var_os("UPDATE_GENERATED").is_some() {
        std::fs::write(path, &generated).unwrap();
    }
    assert!(
        std::fs::read_to_string(path).unwrap() == generated,
        "run with UPDATE_GENERATED=1"
    );
    let generated =
        db_schema::generate::typescript_at(&db_schema::parse(SHOP).unwrap(), "../runtime").unwrap();
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../clients/typescript/test/unified_db.ts"
    );
    if std::env::var_os("UPDATE_GENERATED").is_some() {
        std::fs::write(path, &generated).unwrap();
    }
    assert!(
        std::fs::read_to_string(path).unwrap() == generated,
        "run with UPDATE_GENERATED=1"
    );
    // The pgvector test's client, over the same runtime.
    let docs = include_str!("../../../clients/typescript/test/vector/docs.udb");
    let generated =
        db_schema::generate::typescript_at(&db_schema::parse(docs).unwrap(), "../../runtime")
            .unwrap();
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../clients/typescript/test/vector/unified_db.ts"
    );
    if std::env::var_os("UPDATE_GENERATED").is_some() {
        std::fs::write(path, &generated).unwrap();
    }
    assert!(
        std::fs::read_to_string(path).unwrap() == generated,
        "run with UPDATE_GENERATED=1"
    );
}

/// A schema of two datasources generates one TypeScript client each, a key-value one for
/// redis, and a file that opens both; the checked-in copies are what the tests compile.
#[test]
fn the_checked_in_clients_of_two_datasources_are_current_generator_output() {
    let source = include_str!("../../../clients/typescript/test/kv/cache.udb");
    let schema = db_schema::parse(source).unwrap();
    let parts: Vec<db_schema::Schema> = schema
        .datasources
        .iter()
        .map(|d| schema.narrow(&d.name))
        .collect();
    let files = db_schema::generate::typescript_files(&parts, "../../runtime").unwrap();
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["unified_db_main.ts", "unified_db_cache.ts", "unified_db.ts"]
    );
    for (name, generated) in &files {
        let path = format!(
            "{}/../../clients/typescript/test/kv/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        if std::env::var_os("UPDATE_GENERATED").is_some() {
            std::fs::write(&path, generated).unwrap();
        }
        assert!(
            std::fs::read_to_string(&path).unwrap() == *generated,
            "run with UPDATE_GENERATED=1"
        );
    }
    // Each client holds its own datasource's models and nothing of the other's.
    let (main, cache) = (&files[0].1, &files[1].1);
    assert!(main.contains("rt.Delegate<CustomerTypes>") && !main.contains("Session"));
    assert!(
        cache.contains("kv.Store<Session, SessionCreate, string>") && !cache.contains("Customer")
    );
    assert!(!cache.contains("orm.ts") && !cache.contains("postgres.ts"));
    // The whole schema is refused: a client embeds one datasource.
    assert!(db_schema::generate::typescript(&schema).is_err());
}

/// The generated client end to end: typed inputs, filters, includes and transactions.
#[test]
fn the_generated_client_reads_and_writes_typed_records() {
    use crate::generated_shop::{Role, UnifiedDb, like, post, profile, user};
    use crate::typed::{Where, find};
    let (_directory, orm) = shop();
    let mut db = UnifiedDb { orm };

    let ann = db
        .user()
        .create(
            user::Create::new("ann@x".into(), "Ann".into())
                .role(Role::Admin)
                .age(Some(40))
                .create_posts(vec![
                    post::Create::new(1, "Hello".into()).views(10),
                    post::Create::new(2, "Second".into()).published(true),
                ])
                .create_profile(vec![profile::Create::new(1, "writes".into())]),
        )
        .unwrap();
    assert_eq!(
        (ann.role, ann.age, ann.posts.is_none()),
        (Role::Admin, Some(40), true)
    );
    // The owning side can create or connect its parent instead of naming the key.
    let bob = db
        .user()
        .create(
            user::Create::new("bob@x".into(), "Bob".into())
                .connect_manager(user::Unique::Email("ann@x".into())),
        )
        .unwrap();
    assert_eq!((bob.role, bob.manager_id), (Role::Member, Some(ann.id)));
    let third = db
        .post()
        .create(
            post::Create::new(3, "By Cy".into())
                .create_author(user::Create::new("cy@x".into(), "Cy".into())),
        )
        .unwrap();
    db.like()
        .create(like::Create::new(4).user_id(bob.id).post_id(1))
        .unwrap();
    db.like()
        .create_many(vec![
            like::Create::new(5)
                .connect_user(user::Unique::Id(ann.id))
                .connect_post(post::Unique::Id(3)),
        ])
        .unwrap();

    let authors = db
        .user()
        .find_many(
            find()
                .filter(user::posts().some(post::views().gte(0)))
                .filter(
                    user::email()
                        .ends_with("@x")
                        .and(user::age().is_null().or(user::age().gt(Some(18)))),
                )
                .order_by(user::name().desc())
                .include(
                    user::posts().include_with(
                        find()
                            .order_by(post::id().desc())
                            .include(post::likes().include()),
                    ),
                )
                .include(user::manager().include())
                .include(user::profile().include()),
        )
        .unwrap();
    assert_eq!(
        authors.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["Cy", "Ann"]
    );
    let posts = authors[1].posts.as_ref().unwrap();
    assert_eq!(posts.iter().map(|p| p.id).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(posts[1].likes.as_ref().unwrap()[0].stars, 4);
    assert_eq!(authors[1].profile.as_ref().unwrap().bio, "writes");
    assert!(authors[1].manager.is_none());
    assert_eq!(authors[0].id, third.author_id);

    let updated = db
        .user()
        .update(
            user::Unique::Email("bob@x".into()),
            user::Update::new()
                .name("Robert".into())
                .disconnect_manager()
                .connect_posts(vec![post::Unique::Id(3)]),
        )
        .unwrap();
    assert_eq!(
        (updated.name.as_str(), updated.manager_id),
        ("Robert", None)
    );
    let with_posts = db
        .user()
        .find_unique_with(user::Unique::Id(bob.id), vec![user::posts().include()])
        .unwrap()
        .unwrap();
    assert_eq!(with_posts.posts.unwrap()[0].title, "By Cy");
    let like = db
        .like()
        .find_unique(like::Unique::UserIdPostId(ann.id, 3))
        .unwrap()
        .unwrap();
    assert_eq!(like.stars, 5);

    assert_eq!(
        db.post()
            .count(Some(post::author().is(user::role().eq(Role::Admin))))
            .unwrap(),
        2
    );
    assert_eq!(
        db.post()
            .update_many(
                Some(post::published().eq(false)),
                post::Update::new().views(7)
            )
            .unwrap(),
        2
    );
    let totals = db
        .post()
        .aggregate(None, &[post::views().sum(), post::views().max()])
        .unwrap();
    assert_eq!(totals, [Value::Int(14), Value::Int(7)]);
    assert_eq!(
        db.user()
            .delete_many(Some(Where::any(vec![user::name().eq("Cy".into())])))
            .unwrap(),
        1
    );
    let saved = db
        .post()
        .upsert(
            post::Unique::Id(9),
            post::Create::new(9, "Nine".into()).author_id(ann.id),
            post::Update::new(),
        )
        .unwrap();
    assert_eq!((saved.views, saved.published), (0, false));
    assert_eq!(db.post().delete(post::Unique::Id(9)).unwrap().title, "Nine");

    // One transaction across models; the error undoes all of it.
    let failed: Result<()> = db.transaction(|db| {
        db.user()
            .create(user::Create::new("dee@x".into(), "Dee".into()))?;
        db.post()
            .create(post::Create::new(1, "duplicate key".into()).author_id(ann.id))?;
        Ok(())
    });
    assert!(matches!(
        failed,
        Err(OrmError::Client(ClientError::Database(Error::Constraint)))
    ));
    assert!(
        db.user()
            .find_unique(user::Unique::Email("dee@x".into()))
            .unwrap()
            .is_none()
    );
}

/// Graph, text and JSON access go through the core's native operations, typed by the schema.
#[test]
fn the_other_data_models_are_reachable_from_the_same_client() {
    use crate::generated_shop::{Post, UnifiedDb, User, follows, post, user};
    use crate::typed::Json;
    let (_directory, orm) = shop();
    let mut db = UnifiedDb { orm };
    let mut person = |name: &str| {
        db.user()
            .create(user::Create::new(format!("{name}@x"), name.into()))
            .unwrap()
    };
    let (ann, bob, cy) = (person("ann"), person("bob"), person("cy"));
    db.follows()
        .create_many(vec![
            follows::Create::new(ann.id, bob.id),
            follows::Create::new(bob.id, cy.id),
        ])
        .unwrap();
    let names = |users: Vec<User>| {
        let mut names: Vec<String> = users.into_iter().map(|u| u.name).collect();
        names.sort();
        names
    };
    let reached: Vec<User> = db
        .follows()
        .traverse(user::Unique::Id(ann.id), 2, false)
        .unwrap();
    assert_eq!(names(reached), ["bob", "cy"]);
    let followers: Vec<User> = db
        .follows()
        .traverse(user::Unique::Id(cy.id), 1, true)
        .unwrap();
    assert_eq!(names(followers), ["bob"]);
    assert!(matches!(
        db.post()
            .traverse::<_, User>(user::Unique::Id(ann.id), 1, false),
        Err(OrmError::Invalid(_))
    ));

    db.post()
        .create_many(vec![
            post::Create::new(1, "rust database internals".into()).author_id(ann.id),
            post::Create::new(2, "gardening notes".into()).author_id(bob.id),
        ])
        .unwrap();
    let hits: Vec<(Post, f64)> = db.post().search("post_text", "database", 10).unwrap();
    assert_eq!(hits.iter().map(|(p, _)| p.id).collect::<Vec<_>>(), [1]);
    assert!(hits[0].1 > 0.0);
    assert!(matches!(
        db.post().search("missing", "x", 1),
        Err(OrmError::Invalid(_))
    ));

    let meta = Json(serde_json::json!({"theme": "dark", "tags": ["a"]}));
    db.user()
        .update(
            user::Unique::Id(ann.id),
            user::Update::new().meta(Some(meta)),
        )
        .unwrap();
    db.user()
        .patch_json(
            user::Unique::Email("ann@x".into()),
            user::meta(),
            "$.theme",
            Some(Value::Json(serde_json::json!("light"))),
        )
        .unwrap();
    let ann = db
        .user()
        .find_unique(user::Unique::Id(ann.id))
        .unwrap()
        .unwrap();
    assert_eq!(
        ann.meta,
        Some(Json(serde_json::json!({"theme": "light", "tags": ["a"]})))
    );
}

/// A field of a declared type is a struct in the generated client. The database, not the
/// client, is what refuses a value of the wrong shape.
#[test]
fn declared_types_are_structs_in_the_generated_client() {
    use crate::generated_shop::{Contact, Geo, Role, UnifiedDb, profile, user};
    use crate::typed::{Json, JsonMember, JsonOf, find};
    let (_directory, orm) = shop();
    let mut db = UnifiedDb { orm };
    let contact = Contact {
        phone: None,
        tags: vec!["home".into()],
        role: Some(Role::Admin),
        spots: vec![Geo {
            lat: 1.5,
            lon: -2.0,
        }],
        visits: 9_007_199_254_740_993,
        extra: Some(Json(serde_json::json!({"any": [1, "x"]}))),
        home: Some(Geo {
            lat: 48.5,
            lon: 2.25,
        }),
        vip: Some(true),
    };
    let places = vec![Geo { lat: 0.0, lon: 3.0 }];
    db.user()
        .create(
            user::Create::new("ann@x".into(), "Ann".into()).create_profile(vec![
                profile::Create::new(1, "bio".into())
                    .contact(Some(contact.clone().into()))
                    .places(Some(places.clone().into())),
            ]),
        )
        .unwrap();
    let read = db
        .profile()
        .find_unique(profile::Unique::Id(1))
        .unwrap()
        .unwrap();
    assert_eq!(read.contact, Some(JsonOf(contact.clone())));
    assert_eq!(read.places, Some(JsonOf(places)));
    // Through the wrapper the struct reads as itself.
    assert_eq!(read.contact.as_ref().unwrap().spots[0].lat, 1.5);

    // An update replaces the whole value; null clears a nullable field.
    let moved = Contact {
        phone: Some("555".into()),
        role: None,
        spots: Vec::new(),
        ..contact.clone()
    };
    let updated = db
        .profile()
        .update(
            profile::Unique::Id(1),
            profile::Update::new()
                .contact(Some(moved.clone().into()))
                .places(None),
        )
        .unwrap();
    assert_eq!(
        (updated.contact, updated.places),
        (Some(JsonOf(moved)), None)
    );
    assert_eq!(
        db.profile()
            .find_many(find().filter(profile::places().is_null()))
            .unwrap()
            .len(),
        1
    );

    // What the struct cannot express, the database still refuses: a member missing from a
    // value written by other means, and a wrong member read back as a decode error.
    let raw = |json: serde_json::Value| write(&[("contact", Value::Json(json))]);
    let key = values(&[("id", Value::Int(1))]);
    let missing = serde_json::json!({"tags": [], "spots": []});
    assert!(matches!(
        db.orm
            .update("Profile", &key, raw(missing), &Query::default()),
        Err(OrmError::Client(ClientError::Database(Error::Validation(
            _
        ))))
    ));
    assert!(
        Contact::from_json(serde_json::json!({"tags": [], "spots": [], "visits": "9"})).is_err()
    );
    assert!(Contact::from_json(serde_json::json!([])).is_err());
    // Absent and null both read as `None`.
    let sparse = serde_json::json!({"tags": [], "spots": [], "visits": 1, "phone": null});
    let sparse = Contact::from_json(sparse).unwrap();
    assert_eq!(
        (sparse.phone, sparse.role, sparse.extra),
        (None, None, None)
    );
}

/// Members of a declared type are filtered in the database, typed by the schema, and a path
/// the schema does not declare never reaches the statement.
#[test]
fn members_of_a_declared_type_are_filterable() {
    use crate::generated_shop::{Contact, Geo, Role, UnifiedDb, profile, user};
    use crate::typed::find;
    let (_directory, orm) = shop();
    let mut db = UnifiedDb { orm };
    let contact = |phone: Option<&str>, role, visits, home, vip| Contact {
        phone: phone.map(str::to_string),
        tags: Vec::new(),
        role: Some(role),
        spots: Vec::new(),
        visits,
        extra: None,
        home,
        vip,
    };
    let home = Geo {
        lat: 48.5,
        lon: 2.25,
    };
    let rows = [
        (
            1,
            Some(contact(Some("555"), Role::Admin, 9, Some(home), Some(true))),
        ),
        (2, Some(contact(None, Role::Member, 2, None, Some(false)))),
        (3, None),
    ];
    for (id, value) in rows {
        let email = format!("u{id}@x");
        db.user()
            .create(user::Create::new(email, "U".into()).create_profile(vec![
                profile::Create::new(id, "bio".into()).contact(value.map(Into::into)),
            ]))
            .unwrap();
    }
    let mut ids = |filter| -> Vec<i64> {
        let found = db
            .profile()
            .find_many(find().filter(filter).order_by(profile::id().asc()))
            .unwrap();
        found.into_iter().map(|p| p.id).collect()
    };
    let c = profile::contact;
    assert_eq!(ids(Contact::phone(c()).eq("555".into())), [1]);
    assert_eq!(ids(Contact::phone(c()).is_null()), [2, 3]);
    assert_eq!(ids(Contact::role(c()).eq(Role::Member)), [2]);
    assert_eq!(ids(Contact::visits(c()).gt(2)), [1]);
    assert_eq!(ids(Contact::vip(c()).eq(false)), [2]);
    let lat = || Geo::lat(Contact::home(c()));
    assert_eq!(ids(lat().gte(48.5)), [1]);
    assert_eq!(ids(lat().lt(48.5)), Vec::<i64>::new());
    assert_eq!(ids(lat().is_null().and(Contact::visits(c()).lte(2))), [2]);

    let bogus = Filter::Json {
        field: "contact".into(),
        path: vec!["nope' OR 1=1 --".into()],
        kind: crate::JsonKind::Text,
        op: Op::Eq,
        value: text("x"),
    };
    let query = Query {
        filter: Some(bogus),
        ..Query::default()
    };
    assert!(matches!(
        db.orm.find_many("Profile", &query),
        Err(OrmError::Invalid(_))
    ));
}
