//! Runs against a real PostgreSQL 17+ server named by `UDB_PG_URL`. Each test creates and
//! drops its own database, so the server's existing databases are not touched.
use postgres::{Client, Config, NoTls};
use udb_pg::{State, desired, diff, introspect};

fn database(name: &str) -> Option<(Client, impl FnOnce())> {
    let Ok(url) = std::env::var("UDB_PG_URL") else {
        eprintln!("UDB_PG_URL is not set: skipping the PostgreSQL test {name}");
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
        // The demos' memory-only caches are left out: PostgreSQL cannot honor them.
        let durable: Vec<&str> = source
            .split("\n}\n")
            .filter(|m| !m.contains("MemoryOnly"))
            .collect();
        let source = &durable.join("\n}\n");
        let Some((mut client, drop)) = database(name) else {
            return;
        };
        let plan = push(&mut client, &state(source));
        assert!(!plan.statements.is_empty() && plan.destructive.is_empty());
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
