use crate::*;
use db_core::{Database, ReferentialAction, StoragePolicy};

pub(crate) const BLOG: &str = r#"
// A schema that touches every construct.
enum Role {
  ADMIN
  MEMBER
}

model User {
  id        Uuid      @id @default(uuid())
  email     Varchar(120) @unique
  name      Text
  role      Role      @default(MEMBER)
  profile   Json?
  score     Decimal(10, 2)?
  tags      Text[]
  createdAt Timestamp @default(now()) @map("created_at")
  managerId Uuid?
  manager   User?     @relation("management", fields: [managerId], references: [id], onDelete: SetNull)
  reports   User[]    @relation("management")
  posts     Post[]
  following User[]    @edge(Follows.followee)
  followers User[]    @edge(Follows.follower)

  @@map("users")
  @@index([role, createdAt])
  @@index([name], name: "users_by_name", unique: true)
  @@jsonIndex(profile, "$.city", type: Text, name: "users_city")
  @@search(name: "users_text", fields: [name: 2.0], stopWords: ["the"])
}

model Post {
  id       Int  @id
  authorId Uuid
  title    Text @default("untitled")
  views    Int  @default(0)
  draft    Bool @default(true)
  author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)

  @@namespace("blog")
  @@unique([authorId, title])
}

model Follows {
  followerId Uuid
  followeeId Uuid
  since      Timestamp
  follower User @edge(from, fields: [followerId], references: [id], onDelete: Cascade)
  followee User @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)

  @@id([followerId, followeeId])
}

model Session {
  token Text @id
  seen  Timestamp(3) @default(now())
  slot  Time(0)?

  @@storage(MemoryOnly)
}
"#;

#[test]
fn printing_then_parsing_returns_the_same_schema() {
    let schema = parse(BLOG).unwrap();
    let text = print(&schema);
    assert_eq!(parse(&text).unwrap(), schema, "{text}");
    assert_eq!(print(&parse(&text).unwrap()), text, "printing is canonical");
    // The model survives its JSON form, which is what other generators consume.
    let json = serde_json::to_string(&schema).unwrap();
    assert_eq!(serde_json::from_str::<Schema>(&json).unwrap(), schema);
}

#[test]
fn attributes_reach_the_model() {
    let schema = parse(BLOG).unwrap();
    let user = schema.model("User").unwrap();
    assert_eq!(
        (user.table.as_str(), user.canonical().as_str()),
        ("users", "users")
    );
    assert_eq!(user.scalar("createdAt").unwrap().column, "created_at");
    assert_eq!(user.scalar("email").unwrap().ty, Type::Varchar(120));
    assert_eq!(user.indexes[0].name, "users_role_created_at_idx");
    let post = schema.model("Post").unwrap();
    assert_eq!(post.canonical(), "blog.Post");
    let (_, author) = post.relations().next().unwrap();
    assert_eq!(author.on_delete, ReferentialAction::Cascade);
    let (_, posts) = user.relations().find(|(n, _)| *n == "posts").unwrap();
    assert_eq!(schema.owner(user, posts).unwrap().0, "author");
    assert_eq!(
        schema.model("Session").unwrap().storage,
        StoragePolicy::MemoryOnly
    );
}

#[test]
fn unsupported_constructs_are_rejected_with_a_position() {
    for (source, expected) in [
        ("model A { id Int }", "primary key"),
        ("model A { id Int @id @nope }", "unknown field attribute"),
        (
            "model A { id Int @id @@nope(1) }",
            "unknown model attribute",
        ),
        ("model A { id Int @id(1) }", "unexpected argument"),
        ("model A { id Int? @id }", "primary key"),
        ("model A { id Money @id }", "unknown type"),
        ("model A { id Int @id x Decimal(40, 2) }", "precision"),
        ("model A { id Int @id x Timestamp(6) }", "0 to 5"),
        ("model A { id Int @id x Time(1, 2) }", "Time(digits)"),
        ("model A { id Int @id x Date(1) }", "takes no arguments"),
        (
            "model A { id Int @id @default(uuid()) }",
            "@default does not fit",
        ),
        (
            "model A { id Int @id b B[] } model B { id Int @id }",
            "exactly one matching",
        ),
        (
            "model A { id Int @id } model B { id Int @id aId Text a A @relation(fields: [aId], references: [id]) }",
            "differ in type",
        ),
        (
            "model A { id Int @id } model B { id Int @id aId Int a A? @relation(fields: [aId], references: [id]) }",
            "optional exactly when",
        ),
        (
            "model A { id Int @id @@storage(MemoryOnly) } model B { id Int @id aId Int a A @relation(fields: [aId], references: [id]) }",
            "same storage",
        ),
        (
            "model A { id Int @id } model A { id Int @id }",
            "declared twice",
        ),
        ("model Int { id Int @id }", "not a usable type name"),
        (
            "table A { }",
            "expected `model`, `type`, `enum`, `function`",
        ),
        ("model A { id Int @id @map(\"a\\n\") }", "string escapes"),
        (
            "model A { id Int @id name Text @@search(name: \"s\", fields: [id]) }",
            "search index",
        ),
    ] {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
    assert!(parse(&"x".repeat(MAX_SOURCE_BYTES + 1)).is_err());
}

/// Lowered tables are accepted by the real engine in declaration order when parents come
/// first, and the catalog introspects back to tables that lower identically.
#[test]
fn the_engine_accepts_lowered_tables_and_introspection_inverts_lowering() {
    let schema = parse(BLOG).unwrap();
    let mut tables = lower(&schema).unwrap();
    let db = Database::memory().unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    tx.create_namespace("blog").unwrap();
    // The self-reference cannot exist before its own table does.
    let deferred = std::mem::take(&mut tables[0].foreign_keys);
    assert_eq!(deferred.len(), 1);
    for table in &tables {
        tx.create_table(table.clone()).unwrap();
    }
    let catalog = tx.admin_catalog().unwrap();
    let (pulled, notes) = introspect(&catalog).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(parse(&print(&pulled)).unwrap(), pulled);
    let again = lower(&pulled).unwrap();
    let normal = |mut tables: Vec<db_core::Table>| {
        for t in &mut tables {
            (t.id, t.version) = (0, 0);
            t.unique.sort();
        }
        tables.sort_by(|a, b| a.name.cmp(&b.name));
        tables
    };
    let mut expected = normal(tables);
    // The engine records a unique index in the unique list as well.
    for t in &mut expected {
        let from_indexes: Vec<_> = t
            .indexes
            .iter()
            .filter(|i| i.unique)
            .map(|i| i.columns.clone())
            .collect();
        t.unique.retain(|u| !from_indexes.contains(u));
    }
    assert_eq!(normal(again), expected);
    assert_eq!(pulled.enums[0].values, ["ADMIN", "MEMBER"]);
    // A precision is the domain SQL's TIMESTAMP(p) makes, and reads back as written.
    let session = schema.models.iter().find(|m| m.name == "Session").unwrap();
    assert_eq!(session.scalar("seen").unwrap().ty, Type::TimestampP(3));
    let pulled_session = pulled.models.iter().find(|m| m.name == "Session").unwrap();
    assert_eq!(pulled_session.scalar("slot").unwrap().ty, Type::TimeP(0));
    let stored = catalog.tables.iter().find(|t| t.name == "Session").unwrap();
    assert!(stored.columns.iter().any(|c| matches!(
        &c.data_type,
        db_core::DataType::Domain { name, round: Some(3), .. } if name == "timestamp_3"
    )));
}

const TYPED: &str = r#"
enum Kind {
  HOME
  WORK
}

type Geo {
  lat Float
  lon Float
}

type Address {
  street Text
  kind   Kind?
  geo    Geo?
  lines  Text[] @minItems(1) @maxItems(4)
  extra  Json
  floor  Int?   @min(-2) @max(40)
  score  Float  @min(0.5)
}

model Person {
  id      Int       @id
  name    Text
  joined  Timestamp
  address Address
  history Address[]

  @@search(name: "person_text", fields: [name: 1.0], facets: [name, joined: 86400000000], sort: [joined: Desc], rank: [name: Asc], ranking: [Attribute, Score], typo: true, prefix: All, distinct: name, limit: 10, highlight: [name], attributeOrder: [name], snippets: [name: 12])
}
"#;

#[test]
fn types_and_search_settings_print_and_parse_back() {
    let schema = parse(TYPED).unwrap();
    assert_eq!(print(&schema).trim(), TYPED.trim(), "printing is canonical");
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let json = serde_json::to_string(&schema).unwrap();
    assert_eq!(serde_json::from_str::<Schema>(&json).unwrap(), schema);
    // A schema model written before types existed still loads.
    let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
    old.as_object_mut().unwrap().remove("types");
    assert!(
        serde_json::from_value::<Schema>(old)
            .unwrap()
            .types
            .is_empty()
    );

    let tables = lower(&schema).unwrap();
    let column = |name: &str| {
        let column = tables[0].columns.iter().find(|c| c.name == name).unwrap();
        match &column.data_type {
            db_core::DataType::Json { schema } => schema.clone().unwrap(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        column("address"),
        serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["extra", "lines", "score", "street"],
            "properties": {
                "street": { "type": "string" },
                "kind": { "enum": ["HOME", "WORK", null] },
                "geo": {
                    "type": ["object", "null"],
                    "additionalProperties": false,
                    "required": ["lat", "lon"],
                    "properties": { "lat": { "type": "number" }, "lon": { "type": "number" } },
                },
                "lines": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 4 },
                "floor": { "type": ["integer", "null"], "minimum": -2, "maximum": 40 },
                "score": { "type": "number", "minimum": 0.5 },
                "extra": true,
            },
        })
    );
    assert_eq!(column("history")["type"], "array");
    assert_eq!(column("history")["items"], column("address"));

    for (source, expected) in [
        (
            "type A { a A } model M { id Int @id }",
            "refer to themselves",
        ),
        (
            "type A { id Uuid } model M { id Int @id }",
            "cannot be checked inside JSON",
        ),
        (
            "type A { } model M { id Int @id }",
            "needs a field or a `[key] Type` line",
        ),
        (
            "type A { a Int @id } model M { id Int @id }",
            "takes only @min",
        ),
        (
            "type A { a Int @@map(\"x\") } model M { id Int @id }",
            "fields only",
        ),
        ("type A { a Int a Int } model M { id Int @id }", "repeated"),
        (
            "type A { a Text @min(1) } model M { id Int @id }",
            "bound an Int or Float",
        ),
        (
            "type A { a Int @min(1.5) } model M { id Int @id }",
            "whole for Int",
        ),
        (
            "type A { a Int @min(3) @max(2) } model M { id Int @id }",
            "min <= max",
        ),
        (
            "type A { a Int @maxItems(2) } model M { id Int @id }",
            "bound a list member",
        ),
        (
            "type A { a Int @min() } model M { id Int @id }",
            "needs `value`",
        ),
        ("type A { a Int } model A { id Int @id }", "declared twice"),
        (
            "type A { a Int } model M { id Int @id a A @default(1) }",
            "@default does not fit",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], facets: [nope]) }",
            "facets",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], facets: [t: 5]) }",
            "facets",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], sort: [id, t]) }",
            "sort names one field",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], highlight: [id]) }",
            "name its `fields`",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], ranking: [Best]) }",
            "ranking rules",
        ),
        (
            "model M { id Int @id t Text @@search(name: \"s\", fields: [t], prefix: Some) }",
            "prefix is",
        ),
    ] {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

mod planning {
    use crate::{
        diff::{Options, Plan, plan},
        parse,
    };
    use db_core::{Database, Error, Row, Transaction, Value, wire::Operation};

    /// Runs a plan the way a client would, through the same engine entry points.
    fn run(tx: &mut Transaction, plan: &Plan) -> db_core::Result<()> {
        for operation in plan.operations.clone() {
            match operation {
                Operation::NamespaceCreate { name } => tx.create_namespace(&name)?,
                Operation::DropIndex { table, name } => tx.drop_index(&table, &name)?,
                Operation::CreateTable(table) => tx.create_table(table)?,
                Operation::ApplyMigration(migration) => drop(tx.apply_migration(&migration)?),
                Operation::CreateIndex { table, index } => tx.create_index(&table, index)?,
                Operation::CreateJsonIndex { table, index } => {
                    tx.create_json_index(&table, index)?
                }
                Operation::CreateSearchIndex { table, index } => {
                    tx.create_search_index(&table, index)?
                }
                Operation::UpdateSearchSettings {
                    table,
                    index,
                    settings,
                } => tx.update_search_settings(&table, &index, settings)?,
                other => panic!("unplanned operation {other:?}"),
            }
        }
        Ok(())
    }
    fn push(db: &Database, source: &str, options: Options) -> Plan {
        let schema = parse(source).unwrap();
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        let planned = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        run(&mut tx, &planned).unwrap_or_else(|e| panic!("{e:?}\n{:#?}", planned.summary));
        if !planned.is_empty() {
            tx.commit(format!("push-{}", source.len())).unwrap();
        }
        let tx = db.begin(&session).unwrap();
        let again = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        assert!(
            again.is_empty(),
            "a pushed schema plans nothing: {:#?}",
            again.summary
        );
        planned
    }
    fn database() -> (tempfile::TempDir, Database) {
        let directory = tempfile::tempdir().unwrap();
        let db = Database::open(directory.path(), [7; 32]).unwrap();
        (directory, db)
    }
    fn row(fields: &[(&str, Value)]) -> Row {
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }
    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    #[test]
    fn pushing_a_schema_to_an_empty_database_converges() {
        let (_directory, db) = database();
        let planned = push(&db, super::BLOG, Options::default());
        assert!(planned.destructive.is_empty());
        assert!(planned.summary.iter().any(|s| s == "create namespace blog"));
        // Self-references, cross-namespace keys and graph endpoints all arrived.
        let session = db.admin_session("tenant");
        let catalog = db.begin(&session).unwrap().admin_catalog().unwrap();
        let table = |name: &str| catalog.tables.iter().find(|t| t.name == name).unwrap();
        assert_eq!(table("users").foreign_keys[0].parent_table, "users");
        assert_eq!(table("blog.Post").foreign_keys[0].parent_table, "users");
        assert!(table("Follows").edge.is_some());
    }

    const V1: &str = r#"
        enum Status { OPEN CLOSED }
        model Customer {
          id    Int  @id
          email Text
          nick  Text?
          old   Text?
          @@index([email])
        }
        model Ticket {
          id     Int    @id
          owner  Int
          status Status
          customer Customer @relation(fields: [owner], references: [id])
        }
    "#;
    const V2: &str = r#"
        enum Status { OPEN CLOSED ARCHIVED }
        model Account {
          id       Int  @id
          email    Text @unique
          nickname Text @was("nick")
          plan     Text @default("free")
          joined   Timestamp @default(now())
          tickets  Ticket[]
          notes    Note[]
          @@was("Customer")
          @@index([nickname], name: "by_nick")
        }
        model Ticket {
          id      Int    @id
          ownerId Int    @was("owner")
          status  Status
          account Account @relation(fields: [ownerId], references: [id], onDelete: Cascade)
        }
        model Note {
          id      Int @id
          account Int
          body    Text
          of      Account @relation(fields: [account], references: [id])
          @@search(name: "note_text", fields: [body])
        }
    "#;

    const SHOP: &str = r#"
        enum Tier { FREE PRO }
        type Geo { lat Float lon Float }
        type Address {
          street Text
          zip    Text?
          geo    Geo?
          tags   Text[]
          tier   Tier?
        }
        model Customer {
          id       Int @id
          name     Text
          bio      Text
          age      Int
          address  Address
          previous Address[]
          extra    Address?
          @@jsonIndex(address, "$.street", type: Text, name: "customer_street")
          @@search(name: "customer_text", fields: [name: 2.0, bio], facets: [name, age: 10],
                   sort: [age: Desc], rank: [age: Desc, name], ranking: [Typo, Score],
                   typo: true, prefix: Last, distinct: name, limit: 20, highlight: [name],
                   attributeOrder: [name, bio], snippets: [bio: 30])
        }
    "#;

    fn json(text: &str) -> Value {
        Value::Json(serde_json::from_str(text).unwrap())
    }
    fn customer(id: i64, address: &str, previous: &str) -> Row {
        row(&[
            ("id", Value::Int(id)),
            ("name", text("ann")),
            ("bio", text("likes tea")),
            ("age", Value::Int(30)),
            ("address", json(address)),
            ("previous", json(previous)),
            ("extra", Value::Null),
        ])
    }

    /// A field of a declared type is a JSON column whose shape the database enforces.
    #[test]
    fn declared_types_bind_json_columns_to_their_shape() {
        let (_directory, db) = database();
        push(&db, SHOP, Options::default());
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        let home = r#"{"street":"1 Main","tags":["a"],"geo":{"lat":1.5,"lon":2},"tier":"PRO"}"#;
        // Nullable members may be absent or null.
        tx.insert("Customer", customer(1, home, "[]")).unwrap();
        let sparse = r#"{"street":"2 Side","tags":[],"zip":null,"geo":null,"tier":null}"#;
        tx.insert("Customer", customer(2, sparse, &format!("[{home}]")))
            .unwrap();
        tx.commit("rows").unwrap();
        for (address, previous) in [
            (r#"{"tags":[]}"#, "[]"),                        // required member missing
            (r#"{"street":1,"tags":[]}"#, "[]"),             // wrong scalar
            (r#"{"street":"x","tags":[],"floor":3}"#, "[]"), // undeclared member
            (r#"{"street":"x","tags":[1]}"#, "[]"),          // wrong array element
            (r#"{"street":"x","tags":[],"geo":{"lat":1}}"#, "[]"), // nested member missing
            (r#"{"street":"x","tags":[],"tier":"GOLD"}"#, "[]"), // not an enum value
            (r#"{"street":"x","tags":[]}"#, "{}"),           // list field holds an object
            (r#"{"street":"x","tags":[]}"#, r#"[{"tags":[]}]"#), // bad list element
            ("null", "[]"),                                  // required field holds null
        ] {
            let mut tx = db.begin(&session).unwrap();
            let outcome = tx.insert("Customer", customer(9, address, previous));
            assert!(
                matches!(outcome, Err(Error::Validation(_))),
                "{address} {previous} {outcome:?}"
            );
        }

        // A new required member does not fit the stored rows, so the push is refused whole.
        let stricter = SHOP.replace("street Text", "street Text\n country Text");
        let mut tx = db.begin(&session).unwrap();
        let planned = plan(
            &parse(&stricter).unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        assert_eq!(
            planned.summary[..3],
            [
                "alter Customer.address",
                "alter Customer.previous",
                "alter Customer.extra"
            ]
        );
        assert!(run(&mut tx, &planned).is_err());
        drop(tx);
        // An optional one does, and from then on it is checked.
        let wider = SHOP.replace("street Text", "street Text\n country Text?");
        push(&db, &wider, Options::default());
        let mut tx = db.begin(&session).unwrap();
        let abroad = r#"{"street":"3 Far","tags":[],"country":"NZ"}"#;
        tx.insert("Customer", customer(3, abroad, "[]")).unwrap();
        let wrong = r#"{"street":"3 Far","tags":[],"country":7}"#;
        tx.commit("abroad").unwrap();
        let mut tx = db.begin(&session).unwrap();
        assert!(tx.insert("Customer", customer(4, wrong, "[]")).is_err());
        drop(tx);

        // Bounds are part of the shape.
        let bounded = wider.replace(
            "tags   Text[]",
            "tags   Text[] @maxItems(2)\n lat Float? @min(-90) @max(90)",
        );
        push(&db, &bounded, Options::default());
        for (address, fits) in [
            (r#"{"street":"x","tags":["a","b"],"lat":90}"#, true),
            (r#"{"street":"x","tags":["a","b","c"]}"#, false),
            (r#"{"street":"x","tags":[],"lat":90.5}"#, false),
        ] {
            let mut tx = db.begin(&session).unwrap();
            let outcome = tx.insert("Customer", customer(5, address, "[]"));
            assert_eq!(outcome.is_ok(), fits, "{address} {outcome:?}");
        }

        // The catalog reads back as type blocks that describe the same database.
        let tx = db.begin(&session).unwrap();
        let catalog = tx.admin_catalog().unwrap();
        let (pulled, _) = crate::introspect(&catalog).unwrap();
        let text = crate::print(&pulled);
        // Columns are padded, so compare with single spaces.
        let dense = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            dense.contains("type CustomerAddress {")
                && dense.contains("tags Text[] @maxItems(2)")
                && dense.contains("lat Float? @min(-90.0) @max(90.0)")
                && dense.contains("geo CustomerAddressGeo?")
                && dense.contains("previous CustomerAddress[]")
                && !dense.contains("Unsupported"),
            "{text}"
        );
        let again = plan(&parse(&text).unwrap(), &catalog, Options::default()).unwrap();
        assert!(again.is_empty(), "{:#?}", again.summary);
    }

    /// Search settings change in place, and what the language does not state is kept.
    #[test]
    fn search_settings_update_without_rebuilding_the_index() {
        let (_directory, db) = database();
        push(&db, SHOP, Options::default());
        let session = db.admin_session("tenant");
        let settings = |db: &Database| {
            let catalog = db.begin(&session).unwrap().admin_catalog().unwrap();
            catalog.tables[0].search[0].settings.clone()
        };
        let pushed = settings(&db);
        assert_eq!(pushed.facets.len(), 2);
        assert_eq!(pushed.default_limit, Some(20));
        assert!(pushed.typo.enabled);

        // Set outside the schema file: a facet size and a typo word length.
        let mut outside = pushed.clone();
        outside.facets[0].size = 25;
        outside.typo.min_len_one = 5;
        let mut tx = db.begin(&session).unwrap();
        tx.update_search_settings("Customer", "customer_text", outside)
            .unwrap();
        tx.commit("outside").unwrap();
        let tx = db.begin(&session).unwrap();
        let unchanged = plan(
            &parse(SHOP).unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        assert!(unchanged.is_empty(), "{:#?}", unchanged.summary);
        drop(tx);

        let changed = SHOP
            .replace("limit: 20", "limit: 5")
            .replace("typo: true, ", "");
        let planned = push(&db, &changed, Options::default());
        assert_eq!(
            planned.summary,
            ["set search settings of customer_text on Customer"]
        );
        let now = settings(&db);
        assert_eq!(now.default_limit, Some(5));
        assert!(!now.typo.enabled);
        assert_eq!((now.facets[0].size, now.typo.min_len_one), (25, 5));

        // The catalog reads back as the same search declaration.
        let tx = db.begin(&session).unwrap();
        let (pulled, _) = crate::introspect(&tx.admin_catalog().unwrap()).unwrap();
        assert_eq!(
            pulled.models[0].search,
            parse(&changed).unwrap().models[0].search
        );
    }

    #[test]
    fn evolving_a_populated_schema_keeps_rows_and_converges() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let mut tx = db.begin(&session).unwrap();
        tx.insert(
            "Customer",
            row(&[
                ("id", Value::Int(1)),
                ("email", text("a@x")),
                ("nick", text("ann")),
                ("old", Value::Null),
            ]),
        )
        .unwrap();
        tx.insert(
            "Ticket",
            row(&[
                ("id", Value::Int(7)),
                ("owner", Value::Int(1)),
                ("status", text("OPEN")),
            ]),
        )
        .unwrap();
        tx.commit("rows").unwrap();

        let schema = parse(V2).unwrap();
        let tx = db.begin(&session).unwrap();
        let options = Options {
            prune: false,
            now_micros: 42,
        };
        let planned = plan(&schema, &tx.admin_catalog().unwrap(), options).unwrap();
        assert_eq!(planned.destructive, ["drop Account.old and its values"]);
        assert!(
            planned
                .summary
                .contains(&"rename collection Customer to Account".to_string())
        );
        drop(tx);
        push(&db, V2, options);

        let mut tx = db.begin(&session).unwrap();
        let account = tx.get("Account", &vec![Value::Int(1)]).unwrap().unwrap();
        let account = account.values();
        assert_eq!(account["nickname"], text("ann"));
        assert_eq!(account["plan"], text("free"));
        assert_eq!(account["joined"], Value::Timestamp(42));
        assert!(!account.contains_key("old"));
        let ticket = tx.get("Ticket", &vec![Value::Int(7)]).unwrap().unwrap();
        assert_eq!(ticket.values()["ownerId"], Value::Int(1));
        // The widened enum accepts its new value and the new unique set is enforced.
        tx.insert(
            "Ticket",
            row(&[
                ("id", Value::Int(8)),
                ("ownerId", Value::Int(1)),
                ("status", text("ARCHIVED")),
            ]),
        )
        .unwrap();
        let duplicate = row(&[
            ("id", Value::Int(2)),
            ("email", text("a@x")),
            ("nickname", text("bob")),
            ("plan", text("free")),
            ("joined", Value::Timestamp(1)),
        ]);
        assert_eq!(
            tx.insert("Account", duplicate).unwrap_err(),
            Error::Constraint
        );
    }

    #[test]
    fn changes_the_engine_cannot_make_safely_are_refused() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let catalog = db.begin(&session).unwrap().admin_catalog().unwrap();
        let planning = |source: &str| plan(&parse(source).unwrap(), &catalog, Options::default());

        let required = planning(
            "model Customer { id Int @id email Text nick Text? old Text? must Uuid @default(uuid()) @@index([email]) }",
        );
        assert!(
            required
                .unwrap_err()
                .message
                .contains("needs a literal or now() @default")
        );
        let storage = planning(
            "model Customer { id Int @id email Text nick Text? old Text? @@index([email]) @@storage(MemoryOnly) }",
        );
        assert!(storage.unwrap_err().message.contains("storage policy"));

        // Undeclared collections survive unless pruning was asked for, and pruning is destructive.
        let only_customer =
            "model Customer { id Int @id email Text nick Text? old Text? @@index([email]) }";
        let kept = planning(only_customer).unwrap();
        assert!(kept.is_empty() && kept.notes[0].contains("Ticket"));
        let pruned = plan(
            &parse(only_customer).unwrap(),
            &catalog,
            Options {
                prune: true,
                now_micros: 0,
            },
        )
        .unwrap();
        assert_eq!(pruned.destructive, ["drop collection Ticket and its rows"]);

        // A text value that is not an integer fails validation instead of being coerced.
        let mut tx = db.begin(&session).unwrap();
        tx.insert(
            "Customer",
            row(&[
                ("id", Value::Int(1)),
                ("email", text("a@x")),
                ("nick", Value::Null),
                ("old", Value::Null),
            ]),
        )
        .unwrap();
        let retype = plan(
            &parse("model Customer { id Int @id email Int nick Text? old Text? }").unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        assert!(
            retype
                .notes
                .iter()
                .any(|n| n.contains("without converting"))
        );
        assert!(run(&mut tx, &retype).is_err());
    }

    #[test]
    fn a_plan_made_against_an_older_catalog_conflicts() {
        let (_directory, db) = database();
        push(&db, V1, Options::default());
        let session = db.admin_session("tenant");
        let stale = db.begin(&session).unwrap().admin_catalog().unwrap();
        let mut other = db.begin(&session).unwrap();
        other.create_namespace("elsewhere").unwrap();
        other.commit("other").unwrap();
        let planned = plan(&parse(V2).unwrap(), &stale, Options::default()).unwrap();
        let mut tx = db.begin(&session).unwrap();
        assert_eq!(run(&mut tx, &planned).unwrap_err(), Error::Conflict);
    }
}

/// Deterministic mutation smoke test: no input panics, and whatever still parses keeps the
/// print/parse identity and lowers. Not a substitute for the coverage-guided `schema` target.
#[test]
fn mutated_schema_sources_never_panic_and_accepted_ones_round_trip() {
    let seeds = [
        BLOG,
        "model A { id Int @id }",
        "enum E { A B } model M { id Uuid @id e E[] }",
    ];
    let alphabet: Vec<char> = "{}()[],:?@\" \n_0aZ-.eE/\\".chars().collect();
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound.max(1) as u64) as usize
    };
    let (mut accepted, mut rejected) = (0, 0);
    for round in 0..4000 {
        let mut chars: Vec<char> = seeds[round % seeds.len()].chars().collect();
        for _ in 0..=next(4) {
            let at = next(chars.len());
            match next(4) {
                0 if !chars.is_empty() => drop(chars.remove(at)),
                1 => chars.insert(at, alphabet[next(alphabet.len())]),
                2 if !chars.is_empty() => chars[at] = alphabet[next(alphabet.len())],
                _ => {
                    let end = (at + next(40)).min(chars.len());
                    let copy: Vec<char> = chars[at..end].to_vec();
                    let to = next(chars.len());
                    chars.splice(to..to, copy);
                }
            }
        }
        let source: String = chars.into_iter().collect();
        match parse(&source) {
            Ok(schema) => {
                accepted += 1;
                let printed = print(&schema);
                assert_eq!(
                    parse(&printed).as_ref(),
                    Ok(&schema),
                    "{source}\n---\n{printed}"
                );
                assert_eq!(lower(&schema).unwrap().len(), schema.models.len());
                let _ = crate::generate::rust(&schema);
                let _ = crate::generate::typescript(&schema);
            }
            Err(error) => {
                rejected += 1;
                assert!(!error.message.is_empty());
            }
        }
    }
    assert!(
        accepted > 100 && rejected > 100,
        "accepted {accepted}, rejected {rejected}"
    );
}

/// Declared checks are enforced by the core, replaced when the file changes them, and left
/// alone by a schema that declares none.
#[test]
fn declared_checks_are_enforced_and_replaced() {
    use crate::diff::{Options, plan};
    use db_core::{Row, Value};
    let source = r#"
model Person {
  id       Int   @id
  age      Int
  nickName Text? @map("nick")

  @@check("age >= 0 AND age < 150")
  @@check("nick IS NULL OR LENGTH(nick) > 1")
}
"#;
    let schema = parse(source).unwrap();
    assert_eq!(print(&schema).trim(), source.trim());
    for (bad, expected) in [
        ("@@check(\"nope > 1\")", "@@check `nope > 1`"),
        ("@@check(\"age >\")", "@@check `age >`"),
    ] {
        let error = parse(&source.replace("@@check(\"age >= 0 AND age < 150\")", bad)).unwrap_err();
        assert!(error.message.contains(expected), "{error}");
        assert!(error.line >= 1);
    }

    let directory = tempfile::tempdir().unwrap();
    let db = Database::open(directory.path(), [7; 32]).unwrap();
    let session = db.admin_session("tenant");
    let pushes = std::cell::Cell::new(0);
    let push = |text: &str| {
        pushes.set(pushes.get() + 1);
        let mut tx = db.begin(&session).unwrap();
        let planned = plan(
            &parse(text).unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        planned.apply(&mut tx).unwrap();
        if !planned.is_empty() {
            tx.commit(format!("check-push-{}", pushes.get())).unwrap();
        }
        let tx = db.begin(&session).unwrap();
        let again = plan(
            &parse(text).unwrap(),
            &tx.admin_catalog().unwrap(),
            Options::default(),
        )
        .unwrap();
        assert!(again.is_empty(), "{:#?}", again.summary);
        planned.summary
    };
    let insert = |id: i64, age: i64, nick: Value| {
        let mut tx = db.begin(&session).unwrap();
        let row: Row = [
            ("id", Value::Int(id)),
            ("age", Value::Int(age)),
            ("nick", nick),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        tx.insert("Person", row)
            .and_then(|()| tx.commit(format!("row-{id}")).map(drop))
    };
    push(source);
    insert(1, 30, Value::Null).unwrap();
    assert!(insert(2, -1, Value::Null).is_err());
    assert!(insert(3, 30, Value::Text("x".into())).is_err());

    // Loosening one check is a constraint change, and the new bound applies.
    let looser = source.replace("age < 150", "age < 200");
    assert_eq!(push(&looser), ["set keys and relations of Person"]);
    insert(4, 170, Value::Null).unwrap();
    // A tighter check that stored rows break is refused.
    let tighter = source.replace("age < 150", "age < 100");
    let mut tx = db.begin(&session).unwrap();
    let planned = plan(
        &parse(&tighter).unwrap(),
        &tx.admin_catalog().unwrap(),
        Options::default(),
    )
    .unwrap();
    let outcome = planned
        .apply(&mut tx)
        .and_then(|_| tx.commit("tighter").map(drop));
    assert!(
        outcome.is_err(),
        "a tightened check must not be accepted over rows that break it"
    );
    // A file without checks keeps the ones the database has.
    let silent: String = looser
        .lines()
        .filter(|l| !l.contains("@@check"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(push(&silent).is_empty());
    assert!(insert(5, 250, Value::Null).is_err());
}

#[test]
fn vector_fields_round_trip_and_are_refused_by_the_native_engine() {
    let source = "model Doc {\n  id Int @id\n  embedding Vector(3)?\n  @@vectorIndex(embedding, metric: l2, name: \"doc_embedding\")\n}\n";
    let schema = parse(source).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let index = &schema.models[0].vector_indexes[0];
    assert_eq!(
        (index.field.as_str(), index.metric.as_str()),
        ("embedding", "l2")
    );
    assert!(lower(&schema).unwrap_err().message.contains("PostgreSQL"));

    for wrong in [
        source.replace("Vector(3)", "Vector(0)"),
        source.replace("metric: l2", "metric: manhattan"),
        source.replace("@@vectorIndex(embedding", "@@vectorIndex(id"),
    ] {
        assert!(parse(&wrong).is_err(), "{wrong}");
    }
    // A schema without vector indexes serializes as before, so embedded schemas do not change.
    let plain = parse("model T {\n  id Int @id\n}\n").unwrap();
    assert!(!serde_json::to_string(&plain).unwrap().contains("vector"));
}

mod logic {
    use crate::{logic::*, *};

    const MODELS: &str = "enum Status {
  pending
  paid
}
model Product {
  id Int @id
  name Text
  stock Int
  updatedAt Timestamp
}
model StockEvent {
  id Uuid @id @default(uuid())
  productId Int
  delta Int
}
model Order {
  id Int @id
  status Status @default(pending)
  total Int @default(0)
}
model OrderItem {
  orderId Int
  productId Int
  qty Int
  unitPrice Int
  @@id([orderId, productId])
}
";
    const ROUTINES: &str = "function orderTotal(orderId: Int): Int {
  // The sum is null when the order has no items.
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise \"amount must be positive\"
  }
  update Product set { stock: stock + amount } where id == productId
}

procedure settle(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null || order.status == \"paid\") {
    return;
  }
  let paid: Int = 0
  for (item in OrderItem where OrderItem.orderId == orderId) {
    paid = paid + item.qty * item.unitPrice
    restock(item.productId, -1 * item.qty)
  }
  update Order set { status: \"paid\", total: paid } where id == orderId
  delete StockEvent where delta == 0 && !exists(Product where Product.id == 0 - 1)
}

trigger touchProduct before insert, update on Product {
  new.updatedAt = now()
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}
";

    fn source(routines: &str) -> String {
        format!("{MODELS}\n{routines}")
    }

    #[test]
    fn routines_parse_to_a_tree_that_prints_and_parses_back_the_same() {
        let schema = parse(&source(ROUTINES)).unwrap();
        let names: Vec<&str> = schema.routines.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "orderTotal",
                "restock",
                "settle",
                "touchProduct",
                "auditStock"
            ]
        );
        assert_eq!(parse(&print(&schema)).unwrap(), schema);

        // A bare field of the queried model and `Model.field` are the same column; a
        // parameter of the same name is the parameter.
        let Stmt::Let { ty, value, .. } = &schema.routines[0].body[0] else {
            panic!("expected a let");
        };
        assert_eq!(*ty, Type::Int);
        let Expr::Query {
            filter: Some(filter),
            ..
        } = value
        else {
            panic!("expected a query");
        };
        let expected = Expr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(Expr::Column {
                model: "OrderItem".into(),
                field: "orderId".into(),
            }),
            right: Box::new(Expr::Var("orderId".into())),
        };
        assert_eq!(**filter, expected);
        // `a - b * c` keeps its grouping, and `(a - b) * c` keeps its parentheses.
        for (text, printed) in [
            ("1 - 2 * 3", "1 - 2 * 3"),
            ("(1 - 2) * 3", "(1 - 2) * 3"),
            ("1 - (2 - 3)", "1 - (2 - 3)"),
            ("1 -2", "1 - 2"),
        ] {
            let routine = format!("function f(): Int {{\n  return {text}\n}}");
            let schema = parse(&source(&routine)).unwrap();
            assert!(
                print(&schema).contains(&format!("return {printed}\n")),
                "{}",
                print(&schema)
            );
        }
    }

    #[test]
    fn every_mistake_is_an_error_at_its_place() {
        // The routine starts on line 28 of the source, after the models.
        let cases: [(&str, &str, usize); 26] = [
            (
                "function f(): Int {\n  return missing\n}",
                "unknown name `missing`",
                2,
            ),
            (
                "function f(): Int {\n  return count(Nothing)\n}",
                "unknown model `Nothing`",
                2,
            ),
            (
                "function f(): Int {\n  return count(Product where Product.price > 1)\n}",
                "`Product` has no field `price`",
                2,
            ),
            (
                "function f(): Int {\n  return nope(1)\n}",
                "unknown function `nope`",
                2,
            ),
            (
                "function f(a: Int): Int {\n  return f(1, 2)\n}",
                "takes 1 argument(s), found 2",
                2,
            ),
            (
                "function f(a: Int): Int {\n  return f(\"x\")\n}",
                "the parameter is Int, but the value is Text",
                2,
            ),
            (
                "function f(): Int {\n  return \"text\"\n}",
                "the function's result is Int, but the value is Text",
                2,
            ),
            (
                "function f(): Int {\n  let x: Int = 1\n  x = true\n  return x\n}",
                "`x` is Int, but the value is Bool",
                3,
            ),
            (
                "function f(): Bool {\n  return 1 == \"one\"\n}",
                "two values of one comparable type",
                2,
            ),
            (
                "function f(): Int {\n  if (1) {\n    return 1\n  }\n  return 2\n}",
                "a condition is Bool, found Int",
                2,
            ),
            (
                "procedure p() {\n  insert StockEvent { productId: 1 }\n}",
                "`StockEvent.delta` is required and has no default",
                2,
            ),
            (
                "procedure p() {\n  insert StockEvent { productId: 1, delta: 2, extra: 3 }\n}",
                "`StockEvent` has no field `extra`",
                2,
            ),
            (
                "function f(a: Int): Int {\n  if (a > 0) {\n    return 1\n  }\n}",
                "can end without returning a value",
                1,
            ),
            (
                "function f(): Int {\n  return;\n}",
                "`return` needs a value in a function",
                2,
            ),
            (
                "procedure p() {\n  return 1\n}",
                "only a function returns a value",
                2,
            ),
            (
                "trigger t after delete on Product {\n  insert StockEvent { productId: new.id, delta: 0 }\n}",
                "no `new` row in a trigger that runs only on delete",
                2,
            ),
            (
                "trigger t after insert on Product {\n  insert StockEvent { productId: old.id, delta: 0 }\n}",
                "no `old` row in a trigger that runs only on insert",
                2,
            ),
            (
                "trigger t after update on Product {\n  new.stock = 1\n}",
                "`new` can be changed only in a `before` trigger",
                2,
            ),
            (
                "trigger t before update on Product {\n  old.stock = 1\n}",
                "`old` cannot be changed",
                2,
            ),
            (
                "procedure p(id: Int) {\n  delete Product where id == id\n}",
                "the condition uses no field of `Product`",
                2,
            ),
            ("procedure p() {\n  let x = 1\n}", "`x` is never used", 2),
            (
                "procedure p(a: Int) {\n  let a = 1\n}",
                "`a` is declared twice",
                2,
            ),
            (
                "procedure p() {\n  update Order set { status: \"shipped\" } where id == 1\n}",
                "`shipped` is not a value of `Status`",
                2,
            ),
            (
                "function f(): Int {\n  return 1 < 2 < 3\n}",
                "comparisons cannot be chained",
                2,
            ),
            ("procedure p() {\n  let x = null\n}", "`x` needs a type", 2),
            (
                "trigger t after insert, update on Product when (old.stock > 0) {\n  restock(new.id, 1)\n}",
                "`when` may use `old` only without insert",
                1,
            ),
        ];
        let first = MODELS.lines().count() + 1;
        for (routine, message, line) in cases {
            let helper = "procedure restock(productId: Int, amount: Int) {\n  update Product set { stock: stock + amount } where id == productId\n}";
            let error = parse(&format!("{MODELS}\n{routine}\n{helper}")).expect_err(routine);
            assert!(error.message.contains(message), "{routine}\n-> {error}");
            assert_eq!(error.line, first + line, "{routine}\n-> {error}");
        }
        // Two routines cannot share a name, and a keyword cannot be a variable.
        let twice = "procedure p() {\n  return;\n}\nfunction p(): Int {\n  return 1\n}";
        assert!(
            parse(&source(twice))
                .unwrap_err()
                .message
                .contains("declared twice")
        );
        // PostgreSQL cannot run a query in a trigger's WHEN, so the checker refuses it first.
        let when = "trigger t after update on Product when (exists(Product where Product.id == new.id)) {\n  new.stock = 1\n}";
        assert!(
            parse(&source(when))
                .unwrap_err()
                .message
                .contains("cannot query")
        );
        let keyword = "procedure p() {\n  let where = 1\n}";
        assert!(
            parse(&source(keyword))
                .unwrap_err()
                .message
                .contains("keyword")
        );
    }

    #[test]
    fn routines_and_generators_format_print_and_stay_out_of_the_engine_and_the_embedded_model() {
        let generators = "generator typescript {\noutput   \"./ts\"\n}\ngenerator   backend { provider \"go\"\n output \"./go/store\"\n  package \"store\" }\n";
        let text = format!("{}\n{generators}", source(ROUTINES));
        let schema = parse(&text).unwrap();
        assert_eq!(schema.generators.len(), 2);
        let backend = &schema.generators[1];
        assert_eq!(
            (
                backend.name.as_str(),
                backend.provider.as_str(),
                backend.output.as_str()
            ),
            ("backend", "go", "./go/store")
        );
        assert_eq!(backend.options["package"], "store");
        assert_eq!(schema.generators[0].provider, "typescript");
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
        for wrong in [
            "generator go {\n}",
            "generator go {\n  output \"a\"\n  output \"b\"\n}",
        ] {
            assert!(parse(&format!("{MODELS}\n{wrong}")).is_err(), "{wrong}");
        }

        // Formatting keeps a routine's text, comment included, lays out the rest, and is stable.
        let formatted = format(&text).unwrap();
        assert!(formatted.contains(ROUTINES.trim_end()), "{formatted}");
        assert!(formatted.contains("generator backend {\n  provider \"go\"\n  output   \"./go/store\"\n  package  \"store\"\n}"), "{formatted}");
        assert_eq!(format(&formatted).unwrap(), formatted);
        assert_eq!(parse(&formatted).unwrap(), schema);

        assert!(lower(&schema).unwrap_err().message.contains("PostgreSQL"));
        let json = serde_json::to_string(&schema).unwrap();
        assert!(
            !json.contains("routines")
                && !json.contains("generators")
                && !json.contains("orderTotal")
        );
    }
}

#[test]
fn a_key_line_lets_a_type_take_other_keys_of_one_type() {
    let source = "type Labels {\n  env Text\n  owner Text?\n  [key] Text\n}\ntype Scores {\n  [player] Int? @min(0)\n}\nmodel Server {\n  id Int @id\n  labels Labels\n  scores Scores?\n}\n";
    let schema = parse(source).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    let extra = schema.types[0].extra.as_ref().unwrap();
    assert_eq!(
        (extra.name.as_str(), &extra.ty, extra.nullable),
        ("key", &Type::Text, false)
    );
    assert!(
        schema.types[1].fields.is_empty()
            && schema.types[1].extra.as_ref().unwrap().min == Some(0.0)
    );

    // JSON Schema: the other keys' schema in place of `false`, on both engines.
    let labels = lower::json_schema(&schema, &Type::Composite("Labels".into()), false).unwrap();
    assert_eq!(
        labels["additionalProperties"],
        serde_json::json!({"type": "string"})
    );
    let scores = lower::json_schema(&schema, &Type::Composite("Scores".into()), false).unwrap();
    assert_eq!(
        scores["additionalProperties"],
        serde_json::json!({"type": ["integer", "null"], "minimum": 0})
    );
    let plain = parse("type P {\n  a Text\n}\nmodel M {\n  id Int @id\n  p P\n}\n").unwrap();
    let plain = lower::json_schema(&plain, &Type::Composite("P".into()), false).unwrap();
    assert_eq!(plain["additionalProperties"], serde_json::json!(false));
    let db = db_core::Database::memory().unwrap();
    let session = db.admin_session("tenant");
    let mut tx = db.begin(&session).unwrap();
    for table in lower(&schema).unwrap() {
        tx.create_table(table).unwrap();
    }
    let ok = serde_json::json!({"env": "prod", "region": "eu"});
    let bad = serde_json::json!({"env": "prod", "region": 5});
    let row = |labels: serde_json::Value| {
        db_core::Row::from([
            ("id".to_string(), db_core::Value::Int(1)),
            ("labels".to_string(), db_core::Value::Json(labels)),
            ("scores".to_string(), db_core::Value::Null),
        ])
    };
    // A failed write fails the whole transaction, so the accepted row goes first.
    tx.put("Server", row(ok)).unwrap();
    assert!(
        tx.put("Server", row(bad)).is_err(),
        "an other key of the wrong type is refused"
    );

    // Formatting lays the line out like a field, and is stable.
    let messy = "type Labels { env  Text\n[ key ]   Text }\nmodel Server {\n  id Int @id\n  labels Labels\n}\n";
    let formatted = format(messy).unwrap();
    assert!(formatted.contains("\n  [key] Text\n"), "{formatted}");
    assert_eq!(format(&formatted).unwrap(), formatted);

    // TypeScript: an index signature every declared member fits.
    let ts = generate::typescript(&schema).unwrap();
    assert!(
        ts.contains("  [key: string]: string | null | undefined;"),
        "{ts}"
    );

    for (wrong, message) in [
        (
            "model M {\n  id Int @id\n  [key] Text\n}",
            "only a `type` takes other keys",
        ),
        (
            "type T {\n  [a] Text\n  [b] Int\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "one `[key] Type` line",
        ),
        (
            "type T {\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "needs a field or a `[key] Type` line",
        ),
        // A type reached again through its own `[key]` line would never end.
        (
            "type T {\n  [k] T\n}\nmodel M {\n  id Int @id\n  t T\n}",
            "refer to themselves",
        ),
        (
            "type A {\n  [k] B[]\n}\ntype B {\n  a A?\n}\nmodel M {\n  id Int @id\n  t A\n}",
            "refer to themselves",
        ),
    ] {
        let error = parse(wrong).unwrap_err();
        assert!(error.message.contains(message), "{wrong}: {error}");
    }
}

mod imports {
    use crate::*;
    use std::fs;

    fn write(dir: &std::path::Path, files: &[(&str, &str)]) {
        for (name, text) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    const BILLING: &str = "enum Currency {\n  EUR\n  USD\n}\ntype Money {\n  amount Int\n  currency Currency\n}\nmodel Account {\n  id Int @id\n  balance Money\n}\nmodel Secret {\n  id Int @id\n}\ngenerator go {\n  output \"./ignored\"\n}\nfunction cents(amount: Int): Int {\n  return amount * 100\n}\nfunction priceOf(amount: Int): Int {\n  return cents(amount) + 1\n}\n";

    #[test]
    fn named_declarations_join_the_schema_and_routines_bring_what_they_call() {
        let dir = tempfile::tempdir().unwrap();
        let main = "import { Currency, Money, Account, priceOf } from \"./lib/billing.udb\"\n\nmodel Order {\n  id Int @id\n  total Money\n  currency Currency\n  accountId Int\n  account Account @relation(fields: [accountId], references: [id], onDelete: Restrict)\n}\n\nfunction charge(amount: Int): Int {\n  return priceOf(amount) * 2\n}\n";
        write(
            dir.path(),
            &[("lib/billing.udb", BILLING), ("main.udb", main)],
        );
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        let names = |items: Vec<&str>| items.join(",");
        assert_eq!(
            names(schema.models.iter().map(|m| m.name.as_str()).collect()),
            "Account,Order"
        );
        assert_eq!(
            names(schema.types.iter().map(|t| t.name.as_str()).collect()),
            "Money"
        );
        assert_eq!(
            names(schema.enums.iter().map(|e| e.name.as_str()).collect()),
            "Currency"
        );
        // `cents` comes with `priceOf`, which calls it; only the importing file's generators count.
        let mut routines: Vec<&str> = schema.routines.iter().map(|r| r.name.as_str()).collect();
        routines.sort_unstable();
        assert_eq!(routines, ["cents", "charge", "priceOf"]);
        assert!(schema.generators.is_empty());

        // The same file read as text has no location to find the import from.
        assert!(
            parse(main)
                .unwrap_err()
                .message
                .contains("without a file location")
        );
        // Formatting keeps the import as written and is stable.
        let formatted = format_at(main, &dir.path().join("main.udb")).unwrap();
        assert!(
            formatted.starts_with(
                "import { Currency, Money, Account, priceOf } from \"./lib/billing.udb\"\n"
            ),
            "{formatted}"
        );
        // Consecutive imports stay together, with a blank line after them, and it is stable.
        let two = format!("import {{ cents }} from \"./lib/billing.udb\"\n{main}");
        let formatted = format_at(&two, &dir.path().join("main.udb")).unwrap();
        assert!(
            formatted.starts_with("import { cents } from \"./lib/billing.udb\"\nimport { Currency"),
            "{formatted}"
        );
        assert!(
            formatted.contains("priceOf } from \"./lib/billing.udb\"\n\nmodel Order {"),
            "{formatted}"
        );
        assert_eq!(
            format_at(&formatted, &dir.path().join("main.udb")).unwrap(),
            formatted
        );
    }

    #[test]
    fn import_mistakes_are_errors_at_the_import() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            &[
                ("billing.udb", BILLING),
                ("broken.udb", "model A {\n  id Int @id\n  b Nope\n}\n"),
                (
                    "a.udb",
                    "import { B } from \"./b.udb\"\nmodel A {\n  id Int @id\n}\n",
                ),
                (
                    "b.udb",
                    "import { A } from \"./a.udb\"\nmodel B {\n  id Int @id\n}\n",
                ),
            ],
        );
        let cases = [
            (
                "import { Missing } from \"./billing.udb\"\n",
                "`Missing` is not declared in \"./billing.udb\"",
                1,
                10,
            ),
            (
                "import { Account } from \"./nowhere.udb\"\n",
                "\"./nowhere.udb\"",
                1,
                1,
            ),
            (
                "\nimport { A } from \"./broken.udb\"\n",
                "in \"./broken.udb\": 3:3: unknown type `Nope`",
                2,
                1,
            ),
            ("import { A } from \"./a.udb\"\n", "import cycle", 1, 1),
            (
                "import { Account } from \"./billing.udb\"\nmodel Account {\n  id Int @id\n}\n",
                "`Account` is declared twice",
                1,
                10,
            ),
            (
                "import { Account, Account } from \"./billing.udb\"\n",
                "`Account` is declared twice",
                1,
                19,
            ),
            (
                "import { cents } from \"udb:nothing\"\n",
                "no built-in plugin",
                1,
                1,
            ),
            (
                "import {} from \"./billing.udb\"\n",
                "name what to import",
                1,
                1,
            ),
        ];
        for (main, message, line, column) in cases {
            fs::write(dir.path().join("main.udb"), main).unwrap();
            let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
            assert!(error.message.contains(message), "{main}-> {error}");
            assert_eq!(
                (error.line, error.column),
                (line, column),
                "{main}-> {error}"
            );
        }
        // A model brought along by an import clashes with one declared here.
        let orders = "model Customer {\n  id Int @id\n  orders Order[]\n}\nmodel Order {\n  id Int @id\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)\n}\n";
        let clash = "import { Order } from \"./orders.udb\"\nmodel Customer {\n  id Int @id\n}\n";
        write(dir.path(), &[("orders.udb", orders), ("main.udb", clash)]);
        let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
        assert_eq!(
            (error.line, error.column, error.message.as_str()),
            (
                1,
                1,
                "`Customer` comes with this import and is declared here too"
            )
        );
    }

    /// Importing a model brings what it needs to be valid: its types and enums, the models it
    /// reaches, the roles and `auth` its rules use, and the functions its defaults call, even
    /// ones its file imported. The same declaration reached twice is taken once.
    #[test]
    fn imported_models_bring_what_they_need() {
        let dir = tempfile::tempdir().unwrap();
        let types =
            "enum Tier {\n  basic\n  gold\n}\ntype Address {\n  city Text\n  tier Tier\n}\n";
        let access = "role reader\nrole admin inherits reader\nauth {\n  userId Int\n}\n";
        let models = "import { Address } from \"./types.udb\"\nimport { admin } from \"./access.udb\"\nimport { auth } from \"./access.udb\"\nimport { objectId } from \"udb:crypto\"\n\nmodel Customer {\n  id Int @id\n  address Address\n  orders Order[]\n  following Customer[] @edge(Follows.followee)\n\n  @@allow(read, admin, where: id == auth.userId)\n}\nmodel Order {\n  id Int @id\n  ref Text @default(objectId())\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id], onDelete: Cascade)\n}\nmodel Follows {\n  followerId Int\n  followeeId Int\n  follower Customer @edge(from, fields: [followerId], references: [id], onDelete: Cascade)\n  followee Customer @edge(to, fields: [followeeId], references: [id], onDelete: Cascade)\n\n  @@id([followerId, followeeId])\n}\n";
        let main = "import { Order } from \"./models.udb\"\nimport { Tier } from \"./types.udb\"\n";
        write(
            dir.path(),
            &[
                ("types.udb", types),
                ("access.udb", access),
                ("models.udb", models),
                ("main.udb", main),
            ],
        );
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        let mut names: Vec<&str> = schema.models.iter().map(|m| m.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Customer", "Follows", "Order"]);
        assert_eq!(schema.types.len(), 1);
        // `Tier` reached through `Address` and named directly is one enum.
        assert_eq!(schema.enums.len(), 1);
        let mut roles: Vec<&str> = schema.roles.iter().map(|r| r.name.as_str()).collect();
        roles.sort_unstable();
        assert_eq!(roles, ["admin", "reader"]);
        assert_eq!(schema.auth.len(), 1);
        assert!(schema.routines.iter().any(|r| r.name == "objectId"));
        // The schema joined from three files equals the same declarations in one.
        let one = parse(&format!(
            "import {{ objectId }} from \"udb:crypto\"\n{}{access}{}",
            types,
            models.lines().skip(4).collect::<Vec<_>>().join("\n")
        ))
        .unwrap();
        let sorted = |s: &Schema| {
            let mut m = s.models.clone();
            m.sort_by(|a, b| a.name.cmp(&b.name));
            m
        };
        assert_eq!(sorted(&schema), sorted(&one));

        // `auth` may be named; one declared here must be the same.
        let cases = [
            (
                "import { auth } from \"./access.udb\"\nauth {\n  userId Int\n}\n",
                None,
            ),
            (
                "import { auth } from \"./access.udb\"\nauth {\n  userId Text\n}\n",
                Some("the imported `auth` differs from the one declared here"),
            ),
            (
                "import { auth } from \"./types.udb\"\n",
                Some("`auth` is not declared in \"./types.udb\""),
            ),
            (
                "import { Customer } from \"./models.udb\"\nrole reader\n",
                Some("`reader` comes with this import and is declared here too"),
            ),
        ];
        for (main, expected) in cases {
            fs::write(dir.path().join("main.udb"), main).unwrap();
            match (parse_file(&dir.path().join("main.udb")), expected) {
                (Ok(_), None) => {}
                (Err(e), Some(message)) => assert_eq!(e.message, message, "{main}"),
                (result, _) => panic!("{main} -> {result:?}"),
            }
        }
    }
}

mod import_limits {
    use crate::*;
    use std::fs;

    #[test]
    fn shared_imports_are_read_once_and_reads_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        // Each level imports both files of the next: a ladder of diamonds, 2^24 paths deep.
        let levels = 24;
        for level in 0..levels {
            for side in ["a", "b"] {
                let text = match level + 1 == levels {
                    true => format!("model M{level}{side} {{\n  id Int @id\n}}\n"),
                    false => {
                        let next = level + 1;
                        format!(
                            "import {{ M{next}a }} from \"./{next}a.udb\"\nimport {{ M{next}b }} from \"./{next}b.udb\"\nmodel M{level}{side} {{\n  id Int @id\n}}\n"
                        )
                    }
                };
                fs::write(dir.path().join(format!("{level}{side}.udb")), text).unwrap();
            }
        }
        fs::write(
            dir.path().join("main.udb"),
            "import { M0a } from \"./0a.udb\"\n",
        )
        .unwrap();
        let started = std::time::Instant::now();
        let schema = parse_file(&dir.path().join("main.udb")).unwrap();
        assert_eq!(schema.models.len(), 1);
        assert!(
            started.elapsed().as_secs() < 5,
            "imports were parsed more than once"
        );

        fs::create_dir(dir.path().join("folder")).unwrap();
        fs::write(dir.path().join("big.udb"), "x".repeat(MAX_SOURCE_BYTES + 1)).unwrap();
        for (import, message) in [
            ("./folder", "not a regular file"),
            ("./big.udb", "larger than 1 MiB"),
        ] {
            fs::write(
                dir.path().join("main.udb"),
                format!("import {{ X }} from \"{import}\"\n"),
            )
            .unwrap();
            let error = parse_file(&dir.path().join("main.udb")).unwrap_err();
            assert!(error.message.contains(message), "{import}: {error}");
        }
    }
}

#[test]
fn function_defaults_ranges_and_byte_builtins_are_checked() {
    let base = "function code(): Text {\n  let bytes = randomBytes(4)\n  let out = \"\"\n  for (i in 0..4) {\n    out = concat(out, padStart(toHex(byteAt(bytes, i)), 2, \"0\"))\n  }\n  return concat(substring(out, 0, 6), hex(randomBytes(1)), toHex(epochSeconds()))\n}\nprocedure touch() {\n  return;\n}\nfunction count2(n: Int): Int {\n  return n\n}\n";
    let ok = format!(
        "{base}model Item {{\n  id Text @id @default(code())\n  label Varchar(40) @default(code())\n}}\n"
    );
    let schema = parse(&ok).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert_eq!(
        schema.models[0].scalar("id").unwrap().default,
        Some(DefaultValue::Call("code".into()))
    );
    // The native engine runs no routines, so it refuses the schema.
    assert!(lower(&schema).is_err());
    for (field, message) in [
        ("id Text @id @default(nope())", "no function `nope`"),
        (
            "id Text @id @default(touch())",
            "needs a function without parameters",
        ),
        (
            "id Int @id @default(count2())",
            "needs a function without parameters",
        ),
        (
            "id Int @id @default(code())",
            "returns Text, not the field's Int",
        ),
    ] {
        let source = format!("{base}model Item {{\n  {field}\n}}\n");
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(message), "{field}: {error}");
    }
    for (body, message) in [
        (
            "for (i in 0..\"x\") {\n    touch()\n  }",
            "a range bound is Int",
        ),
        (
            "for (i in 0..3) {\n    i = 1\n  }",
            "`i` cannot be assigned",
        ),
        ("let b = byteAt(\"x\", 1)\n  touch()", "needs Bytes"),
        ("let t = substring(\"x\", \"0\", 1)\n  touch()", "needs Int"),
    ] {
        let source = format!("{base}procedure p() {{\n  {body}\n}}\n");
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(message), "{body}: {error}");
    }
}

/// An edge model names its two ends as fields; other models walk it through traversal fields.
/// Every way of getting either wrong is refused with a position.
#[test]
fn edge_ends_and_traversals_are_checked() {
    let base = "model U { id Int @id\n following U[] @edge(F.b) followers U[] @edge(F.a) }\n";
    let edge = |ends: &str| format!("{base}model F {{ x Int y Int {ends} @@id([x, y]) }}");
    let good = edge(
        "a U @edge(from, fields: [x], references: [id]) b U @edge(to, fields: [y], references: [id])",
    );
    let schema = parse(&good).unwrap();
    let e = schema.model("F").unwrap().edge.clone().unwrap();
    assert_eq!((e.from_name.as_str(), e.to_name.as_str()), ("a", "b"));
    let following = &schema.model("U").unwrap().traversals[0];
    assert!(!following.inbound(&e) && schema.model("U").unwrap().traversals[1].inbound(&e));
    assert_eq!(parse(&print(&schema)).unwrap(), schema);

    let cases = [
        (good.replace("references: [id])", "references: [x])"), "primary key"),
        (good.replace("@edge(to,", "@edge(from,"), "one `@edge(from, …)` field"),
        (good.replace(" b U @edge(to, fields: [y], references: [id])", ""), "one `@edge(from, …)` field"),
        (good.replace("@edge(to, fields: [y], references: [id])", "@edge(to, fields: [y], references: [id], onDelete: Cascade)"), "same onDelete"),
        (good.replace("@edge(from,", "@edge(out,"), "`from` or `to`"),
        (good.replace("a U @edge", "a U? @edge"), "an edge end is `Model`"),
        (good.replace("following U[]", "following U"), "a traversal is `Model[]`"),
        (good.replace("@edge(F.b)", "@edge(F.c)"), "has ends `a` and `b`"),
        (good.replace("@edge(F.b)", "@edge(U.b)"), "not an edge model"),
        (good.replace("a U @edge(from, fields: [x], references: [id])", "a U @edge(from, fields: [x], references: [id]) @unique"), "only attribute"),
        (format!("{good}\nmodel V {{ id Int @id us U[] @edge(F.b) }}"), "declare it on `U`"),
        (good.replace("followers U[]", "following U[]"), "repeated"),
        ("model U { id Int @id } model F { x Int y Int @@id([x, y]) @@edge(from: U, fromFields: [x], to: U, toFields: [y]) }".to_string(), "ends are fields"),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

/// `@@partition` round-trips, and every rule PostgreSQL would enforce at push time is refused
/// here with a position. A schema without it serializes exactly as before.
#[test]
fn partitions_are_checked_before_they_reach_postgresql() {
    let good = "enum R { eu us }\n\
        model E { id Int at Timestamp @@id([id, at]) @@partition(range: at, every: month, ahead: 2, keep: 12) }\n\
        model S { id Int r R @@id([id, r]) @@partition(list: r, values: [europe: [\"eu\"], america: [\"us\"]]) }\n\
        model H { id Int @id @@partition(hash: id, count: 4) }";
    let schema = parse(good).unwrap();
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(matches!(
        schema.model("E").unwrap().partition.as_ref().unwrap().by,
        PartitionBy::Range {
            every: Period::Month,
            ahead: 2,
            keep: Some(12)
        }
    ));
    assert!(
        !serde_json::to_string(&parse("model A { id Int @id }").unwrap())
            .unwrap()
            .contains("partition")
    );
    let native = crate::lower::lower(&schema).unwrap_err();
    assert!(native.message.contains("needs PostgreSQL"), "{native}");

    let range = |rest: &str| format!("model E {{ id Int at Timestamp {rest} }}");
    let cases = [
        (
            range("@@id([id]) @@partition(range: at, every: month)"),
            "primary key must include `at`",
        ),
        (
            range("@@id([id, at]) @@unique([id]) @@partition(range: at, every: month)"),
            "unique [id] must include `at`",
        ),
        (
            range(
                "@@id([id, at]) @@index([id], unique: true) @@partition(range: at, every: month)",
            ),
            "unique [id] must include `at`",
        ),
        (
            range("@@id([id, at]) @@partition(range: at)"),
            "needs every",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: week)"),
            "day, month or year",
        ),
        (
            range("@@id([id, at]) @@partition(range: id, every: month)"),
            "Timestamp or Date",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: month, ahead: 500)"),
            "ahead is 0 to 120",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, every: month, keep: 0)"),
            "keep is 1 to 10000",
        ),
        (
            range("@@id([id, at]) @@partition(range: at, hash: id, every: month)"),
            "takes one of",
        ),
        (
            range("@@id([id, at]) @@partition(range: nope, every: month)"),
            "not a scalar field",
        ),
        (
            range("@@id([id, at]) @@storage(MemoryOnly) @@partition(range: at, every: month)"),
            "MemoryOnly",
        ),
        (
            "model E { id Int at Timestamp? @@id([id]) @@partition(range: at, every: month) }"
                .into(),
            "must not be optional",
        ),
        (
            "model H { id Int @id @@partition(hash: id, count: 1) }".into(),
            "count: 2 to 256",
        ),
        (
            "model H { id Int @id @@partition(hash: id) }".into(),
            "needs count",
        ),
        (
            "model S { r Text @id @@partition(list: r, values: [a: [\"x\"], b: [\"x\"]]) }".into(),
            "no other group has",
        ),
        (
            "model S { r Text @id @@partition(list: r, values: [default: [\"x\"]]) }".into(),
            "invalid or repeated",
        ),
        (
            "model S { r Int @id @@partition(list: r, values: [a: [\"1\"]]) }".into(),
            "Text, Varchar or enum",
        ),
        (
            "enum R { eu } model S { r R @id @@partition(list: r, values: [a: [\"us\"]]) }".into(),
            "not a value of `R`",
        ),
        (
            "model S { r Text @id @@partition(list: r) }".into(),
            "needs values",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
        assert!(error.line >= 1, "{source}: {error}");
    }
}

/// `@@tenant` round-trips, and every way a shared table could reach into one tenant's table
/// is refused, as are names that would make a tenant table resolve to a shared one.
#[test]
fn tenant_models_stay_out_of_shared_tables() {
    let good = "model Plan { id Int @id orders Order[] }\n\
        model Order { id Int @id planId Int plan Plan @relation(fields: [planId], references: [id]) @@tenant }";
    let schema = parse(good).unwrap();
    assert!(schema.model("Order").unwrap().tenant && !schema.model("Plan").unwrap().tenant);
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(
        !serde_json::to_string(schema.model("Plan").unwrap())
            .unwrap()
            .contains("tenant")
    );
    assert!(
        crate::lower::lower(&schema)
            .unwrap_err()
            .message
            .contains("@@tenant needs PostgreSQL")
    );
    let cases = [
        (
            "model A { id Int @id @@tenant @@namespace(\"x\") }",
            "remove @@namespace",
        ),
        (
            "model A { id Int @id @@namespace(\"t_acme\") }",
            "reserved for tenant schemas",
        ),
        ("model A { id Int @id @@tenant(1) }", "unexpected argument"),
        (
            "model A { id Int @id } model B { id Int @id @@map(\"A\") @@tenant }",
            "has the name of shared model `A`",
        ),
        (
            "model T { id Int @id s S[] @@tenant } model S { id Int @id tId Int t T @relation(fields: [tId], references: [id]) }",
            "cannot hold a key into tenant model `T`",
        ),
        (
            "model T { id Int @id @@tenant } model U { id Int @id } model E { a Int b Int x T @edge(from, fields: [a], references: [id]) y U @edge(to, fields: [b], references: [id]) @@id([a, b]) }",
            "shared edge cannot end at tenant model `T`",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
    }
}

#[test]
fn sharded_models_join_on_their_shard_key() {
    let good = "model Country { code Text @id @@shard(reference) }\n\
        model Customer { id Int @id orders Order[] @@shard(key: id) }\n\
        model Order { customerId Int id Int country Text\n\
          customer Customer @relation(fields: [customerId], references: [id])\n\
          land Country @relation(fields: [country], references: [code])\n\
          @@id([customerId, id]) @@shard(key: customerId) }\n\
        model Likes { a Int b Text x Customer @edge(from, fields: [a], references: [id])\n\
          y Country @edge(to, fields: [b], references: [code]) @@id([a, b]) @@shard(key: a) }";
    let schema = parse(good).unwrap();
    assert_eq!(
        schema.model("Order").unwrap().shard,
        Some(Shard::Key("customerId".into()))
    );
    assert_eq!(
        schema.model("Country").unwrap().shard,
        Some(Shard::Reference)
    );
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(
        crate::lower::lower(&schema)
            .unwrap_err()
            .message
            .contains("@@shard needs PostgreSQL with Citus")
    );
    let customer = "model Customer { id Int @id @@shard(key: id) }\n";
    let cases = [
        (
            "model A { id Int @id @@shard(key: nope) }",
            "not a scalar field",
        ),
        (
            "model A { id Int @id @@shard(everywhere) }",
            "key: field or reference",
        ),
        (
            "model A { id Int @id n Int? @@unique([n]) @@shard(key: n) }",
            "must not be optional",
        ),
        ("model A { id Float @id @@shard(key: id) }", "needs an Int"),
        (
            "model A { id Int @id t Int @@shard(key: t) }",
            "unique [id] must include `t`",
        ),
        (
            "model A { id Int @id @@shard(key: id) @@tenant }",
            "use one",
        ),
        (
            "model A { id Int @id @@shard(key: id) @@storage(MemoryOnly) }",
            "MemoryOnly",
        ),
        (
            "model A { id Int @id n Int @@shard(key: id) } trigger t after update on A { }",
            "Citus does not run triggers",
        ),
        // Unsharded to sharded, either way round.
        (
            "model O { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) }",
            "`Customer` is sharded, so this model must be too",
        ),
        (
            "model P { id Int @id } model O { id Int @id pId Int p P @relation(fields: [pId], references: [id]) @@shard(key: id) }",
            "`P` is not sharded",
        ),
        (
            "model R { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) @@shard(reference) }",
            "reference table cannot hold a key into distributed `Customer`",
        ),
        // Distributed to distributed must join key to key.
        (
            "model O { id Int @id cId Int c Customer @relation(fields: [cId], references: [id]) @@shard(key: id) }",
            "must join `id` to `Customer.id`",
        ),
        (
            "model E { a Int b Int x Customer @edge(from, fields: [a], references: [id]) y Customer @edge(to, fields: [b], references: [id]) @@id([a, b]) @@shard(key: b) }",
            "`x`: a key between distributed tables",
        ),
    ];
    for (source, expected) in cases {
        let source = if source.contains("Customer") {
            format!("{customer}{source}")
        } else {
            source.to_string()
        };
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{source}: {error}");
    }
}

const ACCESS: &str = r#"
role customer
role staff
role admin inherits staff

auth {
  userId Int
  region Text?
}

model Customer {
  id    Int  @id
  email Text @deny(read, customer)
  @@allow(read, customer, where: id == auth.userId)
  @@allow(all, staff)
}

model Order {
  id         Int  @id
  customerId Int
  total      Int
  note       Text @deny([read, update], [customer, staff])
  @@allow(read, customer, where: customerId == auth.userId && exists(Customer where Customer.id == Order.customerId))
  @@allow(create, customer, check: customerId == auth.userId && total > 0)
  @@allow(all, staff)
}

policy bigOrders on Order {
  roles customer, staff
  allow read, update
  where total >= 100
  check total >= 100
}
"#;

#[test]
fn roles_auth_and_rules_round_trip_in_both_forms() {
    let schema = parse(ACCESS).unwrap();
    assert_eq!(schema.roles.len(), 3);
    assert_eq!(schema.roles[2].parents, ["staff"]);
    assert_eq!(schema.auth[1].ty, Type::Text);
    let order = schema.model("Order").unwrap();
    assert_eq!(order.rules.len(), 4);
    assert_eq!(order.rules[2].ops, Op::ALL);
    assert_eq!(order.rules[3].name.as_deref(), Some("bigOrders"));
    assert_eq!(
        order.scalar("note").unwrap().deny[0].ops,
        [Op::Read, Op::Update]
    );
    let printed = print(&schema);
    assert_eq!(parse(&printed).unwrap(), schema, "{printed}");
    // Each form prints as written.
    assert!(printed.contains("@@allow(read, customer, where: customerId == auth.userId && exists(Customer where Customer.id == Order.customerId))"), "{printed}");
    assert!(printed.contains("policy bigOrders on Order {"), "{printed}");
    // A schema without access serializes as before: nothing new reaches the clients.
    let json = serde_json::to_string(&parse("model A { id Int @id }").unwrap()).unwrap();
    assert!(!json.contains("roles") && !json.contains("auth") && !json.contains("rules"));
    let refused = crate::lower::lower(&schema).unwrap_err();
    assert!(refused.message.contains("need PostgreSQL"), "{refused}");
}

#[test]
fn access_rules_are_checked_with_a_position() {
    let cases = [
        (
            ACCESS.replace("role admin inherits staff", "role admin inherits boss"),
            "unknown role `boss`",
            (0, 0),
        ),
        (
            ACCESS.replace("role staff", "role staff inherits admin"),
            "inherits itself",
            (0, 0),
        ),
        (
            ACCESS.replace("role customer", "role customer\nrole postgres"),
            "reserved",
            (0, 0),
        ),
        (
            ACCESS.replace(
                "@@allow(all, staff)\n}\n\nmodel Order",
                "@@allow(all, staf)\n}\n\nmodel Order",
            ),
            "unknown role `staf`",
            (15, 16),
        ),
        (
            ACCESS.replace(
                "@@allow(create, customer, check:",
                "@@allow(create, customer, where:",
            ),
            "`create` has no existing row",
            (24, 5),
        ),
        (
            ACCESS.replace("where total >= 100", "where total"),
            "a condition is Bool",
            (31, 9),
        ),
        (
            ACCESS.replace("allow read, update", "allow read, delete"),
            "`check` limits rows written",
            (28, 8),
        ),
        (
            ACCESS.replace("auth.userId && total", "auth.user && total"),
            "`auth` has no value `user`",
            (24, 55),
        ),
        (
            ACCESS.replace("where: id == auth.userId", "where: idd == auth.userId"),
            "unknown name `idd`",
            (14, 34),
        ),
        (
            ACCESS.replace(
                "@@allow(read, customer, where: id",
                "@@allow(write, customer, where: id",
            ),
            "an operation is",
            (14, 11),
        ),
        (
            ACCESS.replace(
                "id    Int  @id\n  email",
                "id    Int  @id @deny(read, customer)\n  email",
            ),
            "part of the primary key",
            (12, 19),
        ),
        (
            ACCESS.replace("@deny(read, customer)", "@deny(create, customer)"),
            "`@deny` takes read and update",
            (13, 15),
        ),
        (
            ACCESS.replace("auth {\n  userId Int\n  region Text?\n}\n", ""),
            "declare `auth",
            (10, 40),
        ),
        (
            ACCESS.replace("region Text?", "userid Text?"),
            "repeated",
            (8, 3),
        ),
        (
            ACCESS.replace("roles customer, staff\n", ""),
            "needs `roles` and `allow`",
            (28, 8),
        ),
        (
            format!("{ACCESS}\npolicy bigOrders on Order {{ roles staff allow read }}"),
            "declared twice",
            (0, 0),
        ),
        (
            ACCESS.replace("total >= 100\n}", "total >= 100\n  where total > 1\n}"),
            "`where` is set twice",
            (33, 3),
        ),
    ];
    for (source, expected, (line, column)) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
        if line > 0 {
            assert_eq!(
                (error.line, error.column),
                (line, column),
                "{expected}: {error}"
            );
        }
    }
}

const IDENTITY: &str = r#"
role member
role owner inherits member

enum Kind {
  member
  owner
}

auth from User {
  userId = id
  orgId  = orgId
  role   = kind
}

model User {
  id    Int  @id
  orgId Int?
  kind  Kind
  @@allow(read, member, where: id == auth.userId || orgId == auth.orgId)
}
"#;

/// `auth from Model`: the values take their columns' types, the primary key's value is the
/// key a client passes, and the form survives printing.
#[test]
fn auth_from_a_model_reads_values_and_the_role_from_its_row() {
    let schema = parse(IDENTITY).unwrap();
    let id = schema.identity.as_ref().unwrap();
    assert_eq!(
        (id.model.as_str(), id.key.as_str(), id.role.as_deref()),
        ("User", "userId", Some("kind"))
    );
    let values: Vec<(&str, &Type, bool)> = schema
        .auth
        .iter()
        .map(|a| (a.name.as_str(), &a.ty, a.nullable))
        .collect();
    assert_eq!(
        values,
        [("userId", &Type::Int, false), ("orgId", &Type::Int, true)]
    );
    assert_eq!(parse(&print(&schema)).unwrap(), schema);
    assert!(
        print(&schema)
            .contains("auth from User {\n  userId = id\n  orgId  = orgId\n  role   = kind\n}")
    );
    // The client-supplied form has no identity.
    assert!(parse(ACCESS).unwrap().identity.is_none());

    let cases = [
        (
            IDENTITY.replace("userId = id", "userId = orgId"),
            "read the primary key into one value, such as `userId = id`",
        ),
        (
            IDENTITY.replace("orgId  = orgId", "orgId  = org"),
            "`org` is not a column of `User`",
        ),
        (
            IDENTITY.replace("auth from User", "auth from Person"),
            "auth from `Person`: no such model",
        ),
        (
            IDENTITY.replace("  owner\n}", "  owner\n  guest\n}"),
            "`kind` may hold `guest`, which is not a declared role",
        ),
        (
            IDENTITY.replace("  kind  Kind", "  kind  Int"),
            "`kind` holds the role: an enum of role names or Text",
        ),
        (
            IDENTITY.replace("  orgId  = orgId\n", "  orgId  = orgId\n  orgId  = id\n"),
            "`orgId` is set twice",
        ),
        (
            IDENTITY.replace("userId = id", "userId id"),
            "expected `userId = field` of `User`",
        ),
        (
            ACCESS.replace("  region Text?", "  role Text"),
            "`role` names the role a request runs as",
        ),
        // A role that may update the role column could promote itself.
        (
            IDENTITY.replace("  @@allow(read", "  @@allow(all, member)\n  @@allow(read"),
            "role `member` may update `User`.`kind` and so change its own role: add `@deny(update, member)` to `kind`",
        ),
    ];
    for (source, expected) in cases {
        let error = parse(&source).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // Denied that column, the role may update the rest of the row.
    assert!(
        parse(
            &IDENTITY
                .replace("  @@allow(read", "  @@allow(all, member)\n  @@allow(read")
                .replace("  kind  Kind", "  kind  Kind @deny(update, member)")
        )
        .is_ok()
    );
    // A `Text` role column is accepted; the client refuses a value that is no role.
    assert!(parse(&IDENTITY.replace("  kind  Kind", "  kind  Text")).is_ok());
}

/// Importing `auth from Model` brings the model and every role its role column may hold, even
/// a role no rule names.
#[test]
fn imported_identity_brings_its_model_and_roles() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("id.udb"), IDENTITY).unwrap();
    std::fs::write(
        dir.path().join("main.udb"),
        "import { auth } from \"./id.udb\"\n",
    )
    .unwrap();
    let schema = parse_file(&dir.path().join("main.udb")).unwrap();
    assert!(schema.model("User").is_some());
    let mut roles: Vec<&str> = schema.roles.iter().map(|r| r.name.as_str()).collect();
    roles.sort_unstable();
    assert_eq!(roles, ["member", "owner"]);
    assert_eq!(schema.identity, parse(IDENTITY).unwrap().identity);
}

/// A datasource names the database, the major versions a schema may be applied to and the
/// variable holding the URL; it survives printing, and a model written without `in` does not
/// bring its file's datasource along.
#[test]
fn a_datasource_names_the_database_its_versions_and_url_variable() {
    let source = "datasource db {\n  provider \"postgresql\"\n  version  \"17, 19\"\n  url      env(\"STORE_DB\")\n}\n\nmodel A {\n  id Int @id\n}\n";
    let schema = parse(source).unwrap();
    let d = schema.datasource().unwrap();
    assert_eq!(
        (
            d.provider.as_str(),
            d.versions.as_slice(),
            d.url_env.as_deref()
        ),
        ("postgresql", &[17, 19][..], Some("STORE_DB"))
    );
    assert_eq!(d.rules, RulesAt::Database);
    for (written, rules) in [("client", RulesAt::Client), ("both", RulesAt::Both)] {
        let text = source.replace(
            "}\n\nmodel",
            &format!("  rules    \"{written}\"\n}}\n\nmodel"),
        );
        let parsed = parse(&text).unwrap();
        assert_eq!(parsed.datasource().unwrap().rules, rules);
        assert_eq!(parse(&print(&parsed)).unwrap(), parsed);
    }
    let printed = print(&schema);
    assert!(printed.starts_with("datasource db {\n  provider \"postgresql\"\n  version  \"17, 19\"\n  url      env(\"STORE_DB\")\n}"), "{printed}");
    assert_eq!(parse(&printed).unwrap(), schema);
    // Clients see where rules are checked, never the URL variable.
    let json = serde_json::to_string(&schema).unwrap();
    assert!(
        json.contains("\"datasource\"") && !json.contains("STORE_DB"),
        "{json}"
    );

    let with = |line: &str| source.replace("  version  \"17, 19\"\n", &format!("{line}\n"));
    let cases = [
        (
            source.replace("\"postgresql\"", "\"mysql\""),
            "provider `mysql`: use \"postgresql\" or \"redis\"",
        ),
        (
            with("  version \"16\""),
            "version `16`: list PostgreSQL major versions, 17 or later",
        ),
        (with("  version \"seventeen\""), "version `seventeen`"),
        (
            source.replace("env(\"STORE_DB\")", "\"postgres://u:p@h/db\""),
            "write `url env(\"NAME\")`",
        ),
        (
            with("  rules \"everywhere\""),
            "rules `everywhere`: use \"database\", \"client\" or \"both\"",
        ),
        (
            with("  host \"x\""),
            "a datasource takes provider, version, url and rules, not `host`",
        ),
        (
            with("  version \"17\"\n  version \"19\""),
            "`version` is set twice",
        ),
        (
            source.replace("  provider \"postgresql\"\n", ""),
            "a datasource needs `provider \"postgresql\"`",
        ),
        (
            format!("{source}datasource other {{\n  provider \"postgresql\"\n}}\n"),
            "model `A`: the schema has several datasources; write `model A in NAME`",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.udb"), source).unwrap();
    std::fs::write(
        dir.path().join("main.udb"),
        "import { A } from \"./lib.udb\"\n",
    )
    .unwrap();
    assert!(
        parse_file(&dir.path().join("main.udb"))
            .unwrap()
            .datasource()
            .is_none()
    );
}

/// `kind` says what a generator makes; its provider must be one of that kind.
#[test]
fn a_generator_kind_must_match_its_provider() {
    let block = |kind: &str, provider: &str| {
        format!(
            "generator out {{\n  kind     \"{kind}\"\n  provider \"{provider}\"\n  output   \"./out\"\n}}\n"
        )
    };
    for (kind, provider) in [
        ("client", "typescript"),
        ("client", "go"),
        ("client", "rust"),
        ("diagram", "mermaid"),
        ("diagram", "drawio"),
    ] {
        let schema = parse(&block(kind, provider)).unwrap();
        assert_eq!(schema.generators[0].options["kind"], kind);
        assert_eq!(parse(&print(&schema)).unwrap(), schema);
    }
    let cases = [
        (
            block("client", "mermaid"),
            "a client generator's provider is typescript, go, rust; `mermaid` is not one",
        ),
        (
            block("diagram", "go"),
            "a diagram generator's provider is mermaid, drawio; `go` is not one",
        ),
        (
            block("library", "go"),
            "generator kind `library`: use \"client\" or \"diagram\"",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // Without `kind`, a block works as before.
    assert!(parse("generator go {\n  output \"./db\"\n}\n").is_ok());
}

#[test]
fn typescript_clients_get_as_and_an_auth_type_only_with_roles() {
    let with = crate::generate::typescript(&parse(ACCESS).unwrap()).unwrap();
    assert!(with.contains(
        "export type Auth = { role: \"customer\" | \"staff\" | \"admin\"; userId: rt.IntInput; region?: string | null };"
    ), "{with}");
    assert!(with.contains("as<T>(auth: Auth, work: (tx: UnifiedDb) => Promise<T>): Promise<T> {"));
    let without =
        crate::generate::typescript(&parse("model A {\n  id Int @id\n}\n").unwrap()).unwrap();
    assert!(!without.contains("as<T>") && !without.contains("type Auth"));
}

const TWO_SOURCES: &str = "datasource main {\n  provider \"postgresql\"\n  version \"17\"\n  url env(\"MAIN_DB\")\n}\n\ndatasource cache {\n  provider \"redis\"\n  url env(\"CACHE_URL\")\n}\n\nenum Tier {\n  standard\n  gold\n}\n\nmodel Customer in main {\n  id Int @id\n  tier Tier\n  orders Order[]\n}\n\nmodel Order in main {\n  id Int @id\n  customerId Int\n  customer Customer @relation(fields: [customerId], references: [id])\n}\n\nmodel Session in cache {\n  token Text @id\n  customerId Int\n  tier Tier\n\n  @@ttl(3600)\n}\n";

/// A schema may declare several datasources. Each model says which one holds it with `in`,
/// that survives printing, and `narrow` gives one datasource its models with the enums and
/// types all of them share.
#[test]
fn models_are_placed_in_one_of_several_datasources() {
    let schema = parse(TWO_SOURCES).unwrap();
    assert_eq!(schema.datasources.len(), 2);
    assert!(schema.datasource().is_none());
    let of = |model: &str| {
        let m = schema.model(model).unwrap();
        schema.datasource_of(m).unwrap().name.as_str()
    };
    assert_eq!(
        (of("Customer"), of("Order"), of("Session")),
        ("main", "main", "cache")
    );
    assert_eq!(schema.model("Session").unwrap().ttl, Some(3600));
    assert_eq!(parse(&print(&schema)).unwrap(), schema);

    let names = |s: &Schema| s.models.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
    let (main, cache) = (schema.narrow("main"), schema.narrow("cache"));
    assert_eq!(names(&main), ["Customer", "Order"]);
    assert_eq!(names(&cache), ["Session"]);
    assert_eq!(main.datasource().unwrap().provider, "postgresql");
    assert_eq!(cache.datasource().unwrap().provider, "redis");
    assert_eq!((main.enums.len(), cache.enums.len()), (1, 1));
    main.validate().unwrap();
    cache.validate().unwrap();
    // A narrowed schema embeds its one datasource; the whole one embeds none.
    assert!(
        serde_json::to_string(&cache)
            .unwrap()
            .contains("\"provider\":\"redis\"")
    );
    assert!(
        !serde_json::to_string(&schema)
            .unwrap()
            .contains("\"datasource\"")
    );

    // With one datasource a model need not name it, as before.
    let one = parse("datasource db {\n  provider \"postgresql\"\n}\nmodel A {\n  id Int @id\n}\n")
        .unwrap();
    assert_eq!(one.datasource_of(&one.models[0]).unwrap().name, "db");
    assert_eq!(one.narrow("db"), one);
}

/// A model must be in a declared datasource, and what it refers to must be in the same one:
/// no statement or transaction spans two databases.
#[test]
fn a_model_and_what_it_reaches_stay_in_one_datasource() {
    let cases = [
        (
            TWO_SOURCES.replace("model Order in main", "model Order"),
            "model `Order`: the schema has several datasources; write `model Order in NAME`",
        ),
        (
            TWO_SOURCES.replace("model Order in main", "model Order in archive"),
            "model `Order`: datasource `archive` is not declared",
        ),
        (
            TWO_SOURCES
                .replace(
                    "datasource cache {\n  provider \"redis\"",
                    "datasource cache {\n  provider \"postgresql\"",
                )
                .replace(
                    "  @@ttl(3600)\n",
                    "  customer Customer @relation(fields: [customerId], references: [id])\n",
                )
                .replace(
                    "  orders Order[]\n",
                    "  orders Order[]\n  sessions Session[]\n",
                ),
            "`Session` is in datasource `cache`; a relation, edge or rule stays inside one datasource, and this model is in `main`",
        ),
        (
            format!("{TWO_SOURCES}type Note in main {{\n  text Text\n}}\n"),
            "a type is in no datasource",
        ),
        (
            TWO_SOURCES.replace(
                "provider \"redis\"",
                "provider \"redis\"\n  rules \"client\"",
            ),
            "a redis datasource has no access rules, so it takes no `rules`",
        ),
        (
            TWO_SOURCES.replace("provider \"redis\"", "provider \"redis\"\n  version \"6\""),
            "version `6`: list Redis major versions, 7 or later",
        ),
        (
            TWO_SOURCES.replace("datasource cache", "datasource main"),
            "`main` is declared twice",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(expected), "{expected}: {error}");
    }
    // The refusal points at the model.
    let error = parse(&TWO_SOURCES.replace("model Order in main", "model Order")).unwrap_err();
    assert_eq!(error.line, 23, "{error}");
}

/// A model asks only for what its datasource can do: a redis model is one hash found by its
/// key, with an optional expiry, and `@@ttl` is refused anywhere else.
#[test]
fn a_model_uses_only_what_its_datasource_supports() {
    let session =
        |line: &str| TWO_SOURCES.replace("  @@ttl(3600)\n", &format!("  @@ttl(3600)\n{line}\n"));
    let field = |line: &str| {
        TWO_SOURCES.replace("  token Text @id\n", &format!("  token Text @id\n{line}\n"))
    };
    let on_cache = |what: &str| {
        format!("model `Session`: {what} is not supported on datasource `cache` (redis)")
    };
    let cases = [
        (session("  @@index([customerId])"), on_cache("@@index")),
        (session("  @@unique([customerId, tier])"), on_cache("@unique")),
        (session("  @@check(\"token IS NOT NULL\")"), on_cache("@@check")),
        (session("  @@tenant"), on_cache("@@tenant")),
        (
            // A row is stored at `prefix:key`: a prefix without `:` ends at the first one,
            // so no key of one redis model can be read as another model's.
            session("  @@map(\"session:live\")"),
            "model `Session`: collection and namespace names are ASCII identifiers".to_string(),
        ),
        (session("  @@storage(MemoryOnly)"), on_cache("@@storage(MemoryOnly)")),
        (session("  @@namespace(\"web\")"), on_cache("@@namespace")),
        (session("  @@id([token, customerId])").replace("token Text @id", "token Text"), on_cache("a primary key of several fields")),
        (field("  seen Timestamp @default(now())"), on_cache("@default")),
        (field("  embedding Vector(3)"), on_cache("a Vector, File or Unsupported column")),
        (
            TWO_SOURCES.replace("model Order in main {\n  id Int @id\n", "model Order in main {\n  id Int @id\n\n  @@ttl(60)\n"),
            "model `Order`: @@ttl is not supported on datasource `main` (postgresql)".to_string(),
        ),
        (
            "model A {\n  id Int @id\n\n  @@ttl(60)\n}\n".to_string(),
            "model `A`: @@ttl needs a redis datasource".to_string(),
        ),
        (
            "model A {\n  id Int @id\n\n  @@ttl(0)\n}\n".to_string(),
            "@@ttl takes whole seconds, 1 or more".to_string(),
        ),
        (
            format!("{TWO_SOURCES}trigger stamp before insert on Session {{\n  new.customerId = 1\n}}\n"),
            "routine `stamp`: functions, procedures and triggers are not supported on datasource `cache` (redis)".to_string(),
        ),
        (
            format!("{TWO_SOURCES}function both(): Int {{\n  return count(Order) + count(Session)\n}}\n"),
            "routine `both`: uses models of datasources `cache` and `main`; a routine runs inside one database".to_string(),
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).unwrap_err();
        assert!(error.message.contains(&expected), "{expected}: {error}");
    }
    // The native engine stores neither several datasources nor a redis one.
    let error = lower(&parse(TWO_SOURCES).unwrap()).unwrap_err();
    assert!(error.message.contains("at most one datasource"), "{error}");
}

/// Importing a model written `in source` brings that datasource; a datasource can be named in
/// an import too, and two different ones of one name are refused.
#[test]
fn an_imported_model_brings_the_datasource_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write(
        "sources.udb",
        "datasource main {\n  provider \"postgresql\"\n}\ndatasource cache {\n  provider \"redis\"\n}\n",
    );
    write(
        "cache.udb",
        "import { cache } from \"./sources.udb\"\nmodel Session in cache {\n  token Text @id\n}\n",
    );
    write(
        "main.udb",
        "import { Session } from \"./cache.udb\"\nimport { main } from \"./sources.udb\"\nmodel Customer in main {\n  id Int @id\n}\n",
    );
    let schema = parse_file(&dir.path().join("main.udb")).unwrap();
    let mut names: Vec<&str> = schema.datasources.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cache", "main"]);
    assert_eq!(schema.narrow("cache").models[0].name, "Session");

    write(
        "other.udb",
        "datasource cache {\n  provider \"redis\"\n  version \"8\"\n}\nmodel Token in cache {\n  id Text @id\n}\n",
    );
    write(
        "clash.udb",
        "import { Session } from \"./cache.udb\"\nimport { Token } from \"./other.udb\"\n",
    );
    let error = parse_file(&dir.path().join("clash.udb")).unwrap_err();
    assert!(
        error
            .message
            .contains("`cache` comes with this import and differs from one imported already"),
        "{error}"
    );
}
