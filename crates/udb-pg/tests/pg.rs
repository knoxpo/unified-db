//! Runs against a real PostgreSQL 17+ server named by `UDB_PG_URL`. Each test creates and
//! drops its own database, so the server's existing databases are not touched.
use postgres::{Client, Config, NoTls};
use udb_pg::{State, desired, diff, introspect};

fn database(name: &str) -> Option<(Client, impl FnOnce())> {
    database_at("UDB_PG_URL", name)
}

/// `variable` names the server: `UDB_PG_URL` for any PostgreSQL 17+, `UDB_PGVECTOR_URL` for
/// one that has the pgvector extension available.
fn database_at(variable: &str, name: &str) -> Option<(Client, impl FnOnce())> {
    let Ok(url) = std::env::var(variable) else {
        eprintln!("{variable} is not set: skipping the PostgreSQL test {name}");
        return None;
    };
    let config: Config = url.parse().unwrap();
    let database = format!("udb_test_{name}_{}", std::process::id());
    let mut admin = config.connect(NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .unwrap();
    let mut client = config.clone().dbname(&database).connect(NoTls).unwrap();
    introspect::caps(&mut client).unwrap();
    let drop = move || {
        admin
            .batch_execute(&format!("DROP DATABASE {database} WITH (FORCE)"))
            .unwrap()
    };
    Some((client, drop))
}

fn state(source: &str) -> State {
    desired(&db_schema::parse(source).unwrap()).unwrap()
}

/// Applies the plan in one transaction and asserts the database then matches exactly.
fn push(client: &mut Client, desired: &State) -> diff::Plan {
    let plan = diff::plan(desired, &introspect::state(client).unwrap(), true).unwrap();
    let mut transaction = client.transaction().unwrap();
    if let Err(error) = introspect::apply(&mut transaction, &plan) {
        panic!("{error:?}\n{}", plan.statements.join(";\n"));
    }
    transaction.commit().unwrap();
    let again = diff::plan(desired, &introspect::state(client).unwrap(), true).unwrap();
    assert_eq!(
        again.statements,
        Vec::<String>::new(),
        "a pushed schema plans no further change"
    );
    plan
}

#[test]
fn demo_schemas_push_and_then_plan_nothing() {
    for (name, source) in [
        (
            "shop",
            include_str!("../../db-admin/examples/demo/shop.udb"),
        ),
        (
            "auth",
            include_str!("../../db-admin/examples/demo/auth.udb"),
        ),
        (
            "social",
            include_str!("../../db-admin/examples/demo/social.udb"),
        ),
    ] {
        let Some((mut client, drop)) = database(name) else {
            return;
        };
        let plan = push(&mut client, &state(source));
        assert!(!plan.statements.is_empty() && plan.destructive.is_empty());
        // Every demo keeps a memory-only cache; it must arrive as an UNLOGGED table.
        let unlogged = "SELECT count(*) FROM pg_class WHERE relkind = 'r' AND relpersistence = 'u'";
        assert!(
            client.query_one(unlogged, &[]).unwrap().get::<_, i64>(0) > 0,
            "{name}"
        );
        std::mem::drop(client);
        drop();
    }
}

#[test]
fn schema_changes_keep_rows_and_report_data_loss() {
    let Some((mut client, drop)) = database("evolve") else {
        return;
    };
    let first = "enum Kind { a c }
type Info { weight Int }
model Item {
  id Int @id
  name Text
  kind Kind @default(\"a\")
  info Info
  @@map(\"items\")
  @@check(\"id > 0\")
  @@index([name], name: \"items_name\")
}";
    push(&mut client, &state(first));
    client
        .batch_execute("INSERT INTO items (id, name, info) VALUES (1, 'bolt', '{\"weight\": 7}')")
        .unwrap();

    let second = "enum Kind { a b c }
type Info { weight Int }
model Product {
  id Int @id
  title Text @map(\"title\") @was(\"name\")
  kind Kind @default(\"a\")
  info Info
  stock Int @default(0)
  createdAt Timestamp @default(now()) @map(\"created_at\")
  @@map(\"products\")
  @@was(\"items\")
  @@check(\"id > 0 AND stock >= 0\")
  @@index([title], name: \"items_name\")
  @@jsonIndex(info, \"$.weight\", type: Int, name: \"products_weight\")
  @@search(name: \"products_text\", fields: [title], analyzer: \"english_v1\")
}";
    let plan = push(&mut client, &state(second));
    assert_eq!(plan.destructive, Vec::<String>::new());
    let row = client
        .query_one("SELECT title, stock, kind::text FROM products", &[])
        .unwrap();
    assert_eq!(
        (
            row.get::<_, String>(0),
            row.get::<_, i64>(1),
            row.get::<_, String>(2)
        ),
        ("bolt".to_string(), 0, "a".to_string())
    );

    let third = second
        .replace("  stock Int @default(0)\n", "")
        .replace(" AND stock >= 0", "");
    let plan = push(&mut client, &state(&third));
    assert_eq!(plan.destructive, ["drop column products.stock"]);
    std::mem::drop(client);
    drop();
}

#[test]
fn a_planned_statement_cannot_carry_a_second_command() {
    let Some((mut client, drop)) = database("smuggle") else {
        return;
    };
    client
        .batch_execute("CREATE TABLE victim (id bigint)")
        .unwrap();
    let plan = diff::Plan {
        statements: vec![
            "ALTER TABLE victim ADD CONSTRAINT c CHECK (id > 0); DROP TABLE victim; --)".into(),
        ],
        ..diff::Plan::default()
    };
    let mut transaction = client.transaction().unwrap();
    assert!(introspect::apply(&mut transaction, &plan).is_err());
    std::mem::drop(transaction);
    client
        .query_one("SELECT count(*) FROM victim", &[])
        .unwrap();
    std::mem::drop(client);
    drop();
}

#[test]
fn the_database_refuses_json_that_lacks_the_declared_shape() {
    let Some((mut client, drop)) = database("shape") else {
        return;
    };
    let source = "enum Role { ADMIN MEMBER }
type Geo { lat Float lon Float }
type Contact {
  phone Text?
  tags Text[]
  role Role?
  spots Geo[]
  visits Int @min(0)
}
model Profile {
  id Int @id
  contact Contact?
  places Geo[]?
}";
    push(&mut client, &state(source));
    let mut insert = |id: i64, contact: &str| {
        client.execute(
            "INSERT INTO \"Profile\" (id, contact) VALUES ($1, $2::text::jsonb)",
            &[&id, &contact],
        )
    };
    let good =
        r#"{"tags": ["home"], "spots": [{"lat": 1.5, "lon": -2}], "visits": 3, "role": "ADMIN"}"#;
    insert(1, good).unwrap();
    insert(
        2,
        r#"{"tags": [], "spots": [], "visits": 0, "phone": null}"#,
    )
    .unwrap();
    let wrong = [
        r#"{"tags": []}"#,
        r#"{"tags": [], "spots": [], "visits": 0, "extra": 1}"#,
        r#"{"tags": [1], "spots": [], "visits": 0}"#,
        r#"{"tags": [], "spots": [{"lat": 1}], "visits": 0}"#,
        r#"{"tags": [], "spots": [{"lat": 1, "lon": "x"}], "visits": 0}"#,
        r#"{"tags": [], "spots": [], "visits": 1.5}"#,
        r#"{"tags": [], "spots": [], "visits": -1}"#,
        r#"{"tags": [], "spots": [], "visits": 0, "role": "OWNER"}"#,
        r#"{"tags": [], "spots": [], "visits": 0, "role": 5}"#,
        r#"{"tags": "home", "spots": [], "visits": 0}"#,
        r#"[]"#,
    ];
    for (at, contact) in wrong.iter().enumerate() {
        assert!(
            insert(10 + at as i64, contact).is_err(),
            "accepted {contact}"
        );
    }
    let places = "INSERT INTO \"Profile\" (id, places) VALUES ($1, $2::text::jsonb)";
    client
        .execute(places, &[&50i64, &r#"[{"lat": 0, "lon": 3}]"#])
        .unwrap();
    assert!(
        client
            .execute(places, &[&51i64, &r#"[{"lat": 0}]"#])
            .is_err()
    );
    std::mem::drop(client);
    drop();
}

const DOCS: &str = "model Doc {
  id Int @id
  topic Text
  embedding Vector(3)?
  @@map(\"docs\")
  @@vectorIndex(embedding, metric: cosine, name: \"docs_embedding\")
}";

#[test]
fn vector_fields_push_with_the_extension_and_answer_nearest_neighbor_queries() {
    let Some((mut client, drop)) = database_at("UDB_PGVECTOR_URL", "vector") else {
        return;
    };
    let plan = push(&mut client, &state(DOCS));
    assert_eq!(
        plan.statements[0],
        "CREATE EXTENSION IF NOT EXISTS \"vector\""
    );
    client
        .batch_execute(
            "INSERT INTO docs VALUES (1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]'), (3, 'c', '[0.9,0.1,0]')",
        )
        .unwrap();
    let nearest = client
        .query(
            "SELECT id FROM docs ORDER BY embedding <=> '[1,0,0]' LIMIT 2",
            &[],
        )
        .unwrap();
    let ids: Vec<i64> = nearest.iter().map(|row| row.get(0)).collect();
    assert_eq!(ids, [1, 3]);
    assert!(
        client
            .batch_execute("INSERT INTO docs VALUES (4, 'd', '[1,0]')")
            .is_err()
    );

    // Changing the metric rebuilds the index and nothing else.
    let l2 = push(&mut client, &state(&DOCS.replace("cosine", "l2")));
    assert_eq!(l2.statements.len(), 3, "{:?}", l2.statements);
    assert!(l2.destructive.is_empty());
    std::mem::drop(client);
    drop();
}

#[test]
fn a_server_without_the_vector_extension_refuses_the_push_and_keeps_nothing() {
    let Some((mut client, drop)) = database("novector") else {
        return;
    };
    if introspect::caps(&mut client).unwrap().vector {
        eprintln!("this server has the vector extension: skipping");
    } else {
        let plan =
            diff::plan(&state(DOCS), &introspect::state(&mut client).unwrap(), true).unwrap();
        let mut transaction = client.transaction().unwrap();
        let error = introspect::apply(&mut transaction, &plan).unwrap_err();
        assert!(format!("{error:?}").contains("vector"), "{error:?}");
        std::mem::drop(transaction);
        assert!(introspect::state(&mut client).unwrap().tables.is_empty());
    }
    std::mem::drop(client);
    drop();
}
