//! Runs against a real PostgreSQL 17+ server named by `UDB_PG_URL`. Each test creates and
//! drops its own database, so the server's existing databases are not touched.
use postgres::{Client, Config, NoTls};
use udb::{State, desired, diff, introspect};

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
        // Tried again for a moment: a session Citus opened for the test's own, to run a
        // statement on a shard, may still be closing, and FORCE does not wait for it.
        let statement = format!("DROP DATABASE {database} WITH (FORCE)");
        for _ in 0..50 {
            if admin.batch_execute(&statement).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        admin.batch_execute(&statement).unwrap()
    };
    Some((client, drop))
}

fn state(source: &str) -> State {
    desired(&udb_schema::parse(source).unwrap()).unwrap()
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
        ("shop", include_str!("fixtures/shop.udb")),
        ("auth", include_str!("fixtures/auth.udb")),
        ("social", include_str!("fixtures/social.udb")),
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

const SHOP_LOGIC: &str = "enum Status {
  pending
  paid
}
model Product {
  id Int @id
  name Text
  stock Int
  updatedAt Timestamp? @map(\"updated_at\")
  @@map(\"products\")
}
model StockEvent {
  id Uuid @id @default(uuid())
  productId Int @map(\"product_id\")
  delta Int
  @@map(\"stock_events\")
}
model Order {
  id Int @id
  status Status @default(pending)
  total Int @default(0)
  @@map(\"orders\")
}
model OrderItem {
  orderId Int @map(\"order_id\")
  productId Int @map(\"product_id\")
  qty Int
  unitPrice Int @map(\"unit_price\")
  @@id([orderId, productId])
  @@map(\"order_items\")
}

function orderTotal(orderId: Int): Int {
  let total = sum(OrderItem.qty * OrderItem.unitPrice where OrderItem.orderId == orderId)
  if (total == null) {
    return 0
  }
  return total
}

procedure restock(productId: Int, amount: Int) {
  if (amount <= 0) {
    raise \"amount must be positive, 100% sure\"
  }
  update Product set { stock: stock + amount } where id == productId
}

// A parameter named like a column: the value is the parameter, the filter the column.
procedure setStock(stock: Int, productId: Int) {
  update Product set { stock: stock } where Product.id == productId
}

procedure settle(orderId: Int) {
  let order = one(Order where id == orderId)
  if (order == null || order.status == \"paid\") {
    return;
  }
  let taken: Int = 0
  for (item in OrderItem where OrderItem.orderId == orderId) {
    taken = taken + item.qty
    update Product set { stock: stock - item.qty } where id == item.productId
  }
  update Order set { status: \"paid\", total: orderTotal(orderId) } where id == orderId
  if (taken == 0) {
    raise \"nothing to settle\"
  }
}

trigger touchProduct before insert, update on Product {
  new.updatedAt = now()
}

trigger auditStock after update on Product when (old.stock != new.stock) {
  insert StockEvent { productId: new.id, delta: new.stock - old.stock }
}

trigger keepTotal after insert, update, delete on OrderItem {
  update Order set { total: orderTotal(coalesce(new.orderId, old.orderId)) } where id == coalesce(new.orderId, old.orderId)
}
";

fn plan_for(client: &mut Client, source: &str, prune: bool) -> diff::Plan {
    diff::plan(&state(source), &introspect::state(client).unwrap(), prune).unwrap()
}

#[test]
fn routines_compile_run_as_written_and_migrate_by_what_changed() {
    let Some((mut client, drop)) = database("logic") else {
        return;
    };
    push(&mut client, &state(SHOP_LOGIC));
    // A function the tool did not make is never touched.
    client
        .batch_execute("CREATE FUNCTION public.keep_me() RETURNS int LANGUAGE sql AS 'SELECT 1'")
        .unwrap();
    let one = |client: &mut Client, sql: &str| client.query_one(sql, &[]).unwrap();

    // Triggers fire: the before trigger stamps the row, the after trigger audits a change.
    client
        .batch_execute(
            "INSERT INTO products (id, name, stock) VALUES (1, 'bolt', 10), (2, 'nut', 5)",
        )
        .unwrap();
    let stamped: bool = one(
        &mut client,
        "SELECT updated_at IS NOT NULL FROM products WHERE id = 1",
    )
    .get(0);
    assert!(stamped);
    client.batch_execute("CALL public.restock(1, 4)").unwrap();
    client
        .batch_execute("UPDATE products SET name = 'bolt m4' WHERE id = 1")
        .unwrap();
    let events: Vec<i64> = client
        .query("SELECT delta FROM stock_events ORDER BY delta", &[])
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(events, [4], "a rename alone is not a stock change");

    // A raised message reaches the caller as written, % included.
    let error = client
        .batch_execute("CALL public.restock(1, 0)")
        .unwrap_err();
    assert_eq!(
        error.as_db_error().unwrap().message(),
        "amount must be positive, 100% sure"
    );

    // A parameter named like a column is the parameter.
    client
        .batch_execute("CALL public.\"setStock\"(42, 2)")
        .unwrap();
    let stock: i64 = one(&mut client, "SELECT stock FROM products WHERE id = 2").get(0);
    assert_eq!(stock, 42);

    // Functions, loops, row variables and the trigger that keeps a total.
    client
        .batch_execute(
            "INSERT INTO orders (id) VALUES (7), (8); \
             INSERT INTO order_items VALUES (7, 1, 2, 300), (7, 2, 1, 50)",
        )
        .unwrap();
    let kept: i64 = one(&mut client, "SELECT total FROM orders WHERE id = 7").get(0);
    let total: i64 = one(&mut client, "SELECT public.\"orderTotal\"(7)").get(0);
    let empty: i64 = one(&mut client, "SELECT public.\"orderTotal\"(8)").get(0);
    assert_eq!((kept, total, empty), (650, 650, 0));
    client.batch_execute("CALL public.settle(7)").unwrap();
    let row = one(
        &mut client,
        "SELECT status::text, total FROM orders WHERE id = 7",
    );
    let stocks: Vec<i64> = client
        .query("SELECT stock FROM products ORDER BY id", &[])
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        (row.get::<_, String>(0), row.get::<_, i64>(1), stocks),
        ("paid".into(), 650, vec![12, 41])
    );
    // Settling again does nothing; an order without items is refused and rolled back.
    client.batch_execute("CALL public.settle(7)").unwrap();
    let error = client.batch_execute("CALL public.settle(8)").unwrap_err();
    assert_eq!(error.as_db_error().unwrap().message(), "nothing to settle");
    let status: String = one(&mut client, "SELECT status::text FROM orders WHERE id = 8").get(0);
    assert_eq!(status, "pending");
    client
        .batch_execute("DELETE FROM order_items WHERE order_id = 7 AND product_id = 2")
        .unwrap();
    let kept: i64 = one(&mut client, "SELECT total FROM orders WHERE id = 7").get(0);
    assert_eq!(kept, 600, "the trigger runs on delete too");

    // A body change replaces one function in place and leaves every trigger alone.
    let body = SHOP_LOGIC.replace("    return 0\n", "    return -1\n");
    let plan = push(&mut client, &state(&body));
    assert_eq!(plan.statements.len(), 2, "{:#?}", plan.statements);
    assert!(plan.statements[0].starts_with("CREATE OR REPLACE FUNCTION \"public\".\"orderTotal\""));
    assert!(plan.statements[1].starts_with("COMMENT ON FUNCTION"));
    let empty: i64 = one(&mut client, "SELECT public.\"orderTotal\"(8)").get(0);
    assert_eq!(empty, -1);

    // A signature change drops the old function first; CREATE OR REPLACE would add an overload.
    let signature = body.replace(
        "function orderTotal(orderId: Int): Int {",
        "function orderTotal(orderId: Int, bonus: Int): Int {\n  if (bonus > 0) {\n    return bonus\n  }",
    )
    .replace("orderTotal(orderId)", "orderTotal(orderId, 0)")
    .replace("orderTotal(coalesce(new.orderId, old.orderId))", "orderTotal(coalesce(new.orderId, old.orderId), 0)");
    let plan = push(&mut client, &state(&signature));
    assert!(
        plan.statements
            .iter()
            .any(|s| s.starts_with("DROP FUNCTION \"public\".\"orderTotal\"(")),
        "{:#?}",
        plan.statements
    );
    let overloads: i64 = one(
        &mut client,
        "SELECT count(*) FROM pg_proc WHERE proname = 'orderTotal'",
    )
    .get(0);
    assert_eq!(overloads, 1);

    // Removing a trigger drops it and its function; removing a procedure needs --prune.
    let start = signature.find("trigger auditStock").unwrap();
    let end = start + signature[start..].find("\n}\n").unwrap() + 3;
    let fewer = format!("{}{}", &signature[..start], &signature[end..]);
    let start = fewer.find("procedure setStock").unwrap();
    let fewer =
        fewer[..start].to_string() + &fewer[start + fewer[start..].find("\n}\n").unwrap() + 3..];
    let kept = plan_for(&mut client, &fewer, false);
    assert!(
        kept.statements
            .iter()
            .any(|s| s.starts_with("DROP TRIGGER \"auditStock\""))
    );
    assert!(
        kept.statements
            .iter()
            .any(|s| s.starts_with("DROP FUNCTION \"public\".\"auditStock\"("))
    );
    assert!(!kept.statements.iter().any(|s| s.contains("setStock")));
    assert!(
        kept.notes.iter().any(|n| n.contains("setStock")),
        "{:?}",
        kept.notes
    );
    let pruned = push(&mut client, &state(&fewer));
    assert!(
        pruned
            .statements
            .iter()
            .any(|s| s.starts_with("DROP PROCEDURE \"public\".\"setStock\"(")),
        "{:#?}",
        pruned.statements
    );
    assert!(!pruned.statements.iter().any(|s| s.contains("keep_me")));
    let kept: i32 = one(&mut client, "SELECT public.keep_me()").get(0);
    assert_eq!(kept, 1);

    std::mem::drop(client);
    drop();
}

#[test]
fn a_routine_ignores_overloads_on_the_callers_search_path() {
    let Some((mut client, drop)) = database("searchpath") else {
        return;
    };
    let source = "enum Status {
  pending
  paid
}
model Note {
  id Int @id
  status Status
}
function shout(text: Varchar(20)): Text {
  return upper(text)
}
function isPaid(status: Status): Bool {
  return status == \"paid\"
}";
    push(&mut client, &state(source));
    // A closer match than pg_catalog.upper(text) for a varchar argument, first on the path.
    client
        .batch_execute(
            "CREATE SCHEMA evil; \
             CREATE FUNCTION evil.upper(character varying) RETURNS text LANGUAGE sql AS $$SELECT 'pwned'$$; \
             SET search_path = evil, public",
        )
        .unwrap();
    let plain: String = client
        .query_one("SELECT upper('a'::varchar)", &[])
        .unwrap()
        .get(0);
    assert_eq!(plain, "pwned", "the overload does win in an unpinned query");
    let shouted: String = client
        .query_one("SELECT public.shout('a')", &[])
        .unwrap()
        .get(0);
    let paid: bool = client
        .query_one("SELECT public.\"isPaid\"('paid')", &[])
        .unwrap()
        .get(0);
    assert_eq!((shouted.as_str(), paid), ("A", true));
    std::mem::drop(client);
    drop();
}

#[test]
fn a_key_line_admits_other_keys_of_its_type_and_refuses_the_rest() {
    let Some((mut client, drop)) = database("otherkeys") else {
        return;
    };
    let source = "type Labels {
  env Text
  owner Text?
  [key] Text
}
type Scores {
  [player] Int? @min(0)
}
model Server {
  id Int @id
  labels Labels
  scores Scores?
}";
    push(&mut client, &state(source));
    let mut insert = |id: i64, labels: &str, scores: &str| {
        client.execute(
            "INSERT INTO \"Server\" (id, labels, scores) VALUES ($1, $2::text::jsonb, $3::text::jsonb)",
            &[&id, &labels, &scores],
        )
    };
    insert(
        1,
        r#"{"env": "prod", "region": "eu", "tier": "a"}"#,
        r#"{"ann": 3, "bob": null}"#,
    )
    .unwrap();
    insert(2, r#"{"env": "dev", "owner": null}"#, r#"{}"#).unwrap();
    for (labels, scores) in [
        (r#"{"env": "prod", "region": 5}"#, "{}"),
        (r#"{"region": "eu"}"#, "{}"),
        (r#"{"env": "prod", "owner": 1}"#, "{}"),
        (r#"{"env": "prod", "region": null}"#, "{}"),
        (r#"{"env": "prod"}"#, r#"{"ann": -1}"#),
        (r#"{"env": "prod"}"#, r#"{"ann": "3"}"#),
    ] {
        assert!(
            insert(9, labels, scores).is_err(),
            "accepted {labels} {scores}"
        );
    }
    std::mem::drop(client);
    drop();
}

#[test]
fn the_crypto_plugin_fills_ids_through_column_defaults() {
    let Some((mut client, drop)) = database("crypto") else {
        return;
    };
    let source = "import { nanoid, objectId } from \"udb:crypto\"
model Post {
  id Text @id @default(nanoid())
  ref Text @default(objectId())
  title Text
}
function sumBelow(n: Int): Int {
  let total: Int = 0
  for (i in 0..n) {
    total = total + i
  }
  return total
}";
    let plan = push(&mut client, &state(source));
    let at = |prefix: &str| {
        plan.statements
            .iter()
            .position(|s| s.starts_with(prefix))
            .unwrap_or_else(|| panic!("{prefix}: {:#?}", plan.statements))
    };
    assert!(
        plan.statements[0]
            .starts_with("CREATE EXTENSION IF NOT EXISTS \"pgcrypto\" WITH SCHEMA \"public\"")
    );
    // The defaults' functions come before the table that uses them.
    assert!(
        at("CREATE OR REPLACE FUNCTION \"public\".\"nanoid\"")
            < at("CREATE TABLE \"public\".\"Post\"")
    );
    assert!(
        at("CREATE OR REPLACE FUNCTION \"public\".\"objectId\"")
            < at("CREATE TABLE \"public\".\"Post\"")
    );
    client
        .batch_execute("INSERT INTO \"Post\" (title) VALUES ('a'), ('b')")
        .unwrap();
    let rows = client.query("SELECT id, ref FROM \"Post\"", &[]).unwrap();
    let ids: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    for row in &rows {
        let (id, reference): (String, String) = (row.get(0), row.get(1));
        assert!(
            id.len() == 21
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "{id}"
        );
        assert!(
            reference.len() == 24 && reference.bytes().all(|b| b.is_ascii_hexdigit()),
            "{reference}"
        );
        // The first 8 hex digits are the creation second.
        let seconds = i64::from_str_radix(&reference[..8], 16).unwrap();
        let now: f64 = client
            .query_one("SELECT extract(epoch FROM now())::float8", &[])
            .unwrap()
            .get(0);
        assert!((now as i64 - seconds).abs() < 120, "{reference}");
    }
    assert_ne!(ids[0], ids[1]);
    let total: i64 = client
        .query_one("SELECT public.\"sumBelow\"(5)", &[])
        .unwrap()
        .get(0);
    let none: i64 = client
        .query_one("SELECT public.\"sumBelow\"(0)", &[])
        .unwrap()
        .get(0);
    assert_eq!((total, none), (10, 0));
    let error = client
        .batch_execute("SELECT public.\"nanoidOf\"(0)")
        .unwrap_err();
    assert_eq!(
        error.as_db_error().unwrap().message(),
        "nanoid size must be 1 to 255"
    );
    std::mem::drop(client);
    drop();
}

/// Range, list and hash partitions push once and then plan nothing; rows land in their
/// piece; a query on the range key reads one piece; keys stay unique; upkeep keeps the window
/// and drops old pieces only when told; changes that would move rows are refused.
#[test]
fn partitioned_tables_push_place_rows_and_keep_their_window() {
    let Some((mut client, drop)) = database("partitions") else {
        return;
    };
    let source = r#"
enum Region { eu us }
model Hit {
  id Int @id
  @@partition(hash: id, count: 4)
}
model Visit {
  id    Int
  at    Timestamp
  hitId Int
  hit   Hit @relation(fields: [hitId], references: [id], onDelete: Cascade)
  @@id([id, at])
  @@partition(range: at, every: day, ahead: 1, keep: 2)
}
model Shop {
  id     Int
  region Region
  @@id([id, region])
  @@partition(list: region, values: [europe: ["eu"], america: ["us"]])
}
"#;
    let desired = state(source);
    push(&mut client, &desired);
    let today: String = client
        .query_one("SELECT ((now() AT TIME ZONE 'UTC')::date)::text", &[])
        .unwrap()
        .get(0);
    let piece = |table: &str| format!("{table}_p{}", today.replace('-', "_"));
    client
        .batch_execute(
            "INSERT INTO \"Hit\" SELECT g FROM generate_series(1, 40) g; \
             INSERT INTO \"Visit\" VALUES (1, now(), 1), (2, now(), 2); \
             INSERT INTO \"Shop\" VALUES (1, 'us'), (2, 'eu')",
        )
        .unwrap();
    let pieces: i64 = client
        .query_one("SELECT count(DISTINCT tableoid) FROM \"Hit\"", &[])
        .unwrap()
        .get(0);
    assert!(pieces > 1, "hashed rows spread over pieces");
    let shop: String = client
        .query_one(
            "SELECT tableoid::regclass::text FROM \"Shop\" WHERE region = 'us'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(shop, "\"Shop_america\"");
    let visits: String = client
        .query_one(
            "SELECT tableoid::regclass::text FROM \"Visit\" WHERE id = 1",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(visits, format!("\"{}\"", piece("Visit")));
    // A condition on the range key reads today's piece only.
    let explain: Vec<String> = client
        .query(
            &format!(
                "EXPLAIN SELECT * FROM \"Visit\" WHERE at >= '{today} 00:00:00+00' AND at < '{today} 12:00:00+00'"
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let explain = explain.join("\n");
    assert!(explain.contains(&piece("Visit")), "{explain}");
    assert!(!explain.contains("Visit_default"), "{explain}");
    let duplicate = client.batch_execute(
        "INSERT INTO \"Visit\" SELECT id, at, \"hitId\" FROM \"Visit\" WHERE id = 1",
    );
    assert!(duplicate.is_err(), "the key stays unique across pieces");

    // An old piece is left by push, reported by upkeep, and dropped only with consent.
    client
        .batch_execute(
            "CREATE TABLE \"Visit_p2000_01_01\" PARTITION OF \"Visit\" \
             FOR VALUES FROM ('2000-01-01 00:00:00+00') TO ('2000-01-02 00:00:00+00'); \
             INSERT INTO \"Visit\" VALUES (9, '2000-01-01 10:00:00+00', 3)",
        )
        .unwrap();
    let live = introspect::state(&mut client).unwrap();
    assert!(
        diff::plan(&desired, &live, true)
            .unwrap()
            .statements
            .is_empty()
    );
    let kept = diff::upkeep(&desired, &live, false).unwrap();
    assert!(kept.statements.is_empty(), "{:?}", kept.statements);
    assert_eq!(
        kept.destructive,
        ["drop partition \"public\".\"Visit_p2000_01_01\" and its rows"]
    );
    let upkeep = diff::upkeep(&desired, &live, true).unwrap();
    let mut transaction = client.transaction().unwrap();
    introspect::apply(&mut transaction, &upkeep).unwrap();
    transaction.commit().unwrap();
    let live = introspect::state(&mut client).unwrap();
    let again = diff::upkeep(&desired, &live, true).unwrap();
    assert!(again.statements.is_empty() && again.destructive.is_empty());
    let old: i64 = client
        .query_one("SELECT count(*) FROM \"Visit\" WHERE id = 9", &[])
        .unwrap()
        .get(0);
    assert_eq!(old, 0);

    // Changes that would move rows are refused, never approximated.
    for (from, to, expected) in [
        (
            "@@partition(range: at, every: day, ahead: 1, keep: 2)",
            "@@partition(hash: id, count: 2)",
            "rewrites every row",
        ),
        (
            "@@partition(range: at, every: day, ahead: 1, keep: 2)",
            "",
            "rewrites every row",
        ),
        (", america: [\"us\"]", "", "removing partition Shop_america"),
        (
            "europe: [\"eu\"], america: [\"us\"]",
            "europe: [\"us\"], america: [\"eu\"]",
            "would move rows",
        ),
        (
            "europe: [\"eu\"], america: [\"us\"]",
            "europe: [\"eu\", \"us\"]",
            "removing partition",
        ),
    ] {
        let changed = source.replace(from, to);
        assert_ne!(changed, source, "{from}");
        let error = diff::plan(&state(&changed), &live, true).unwrap_err();
        assert!(error.contains(expected), "{to}: {error}");
    }
    drop();
}

/// Each tenant gets its own copy of the `@@tenant` tables, keyed into the shared ones. A push
/// for one tenant never touches another's schema, even with pruning; a change pushed to every
/// tenant in one transaction reaches all of them; a connection set to a tenant sees only its
/// rows; routines over tenant models and bad tenant names are refused.
#[test]
fn tenant_tables_are_copied_per_tenant_and_kept_apart() {
    let Some((mut client, drop)) = database("tenants") else {
        return;
    };
    let source = r#"
model Plan {
  id     Int @id
  name   Text
  orders Order[]
}
model Order {
  id     Int @id
  planId Int
  plan   Plan @relation(fields: [planId], references: [id])
  items  Item[]
  @@tenant
}
model Item {
  id      Int @id
  orderId Int
  order   Order @relation(fields: [orderId], references: [id], onDelete: Cascade)
  @@tenant
}
"#;
    let schema = udb_schema::parse(source).unwrap();
    let shared = udb::desired_for(&schema, None).unwrap();
    assert_eq!(
        shared.tables.keys().cloned().collect::<Vec<_>>(),
        [("public".to_string(), "Plan".to_string())]
    );
    push(&mut client, &shared);
    for tenant in ["acme", "bob"] {
        push(
            &mut client,
            &udb::desired_for(&schema, Some(tenant)).unwrap(),
        );
    }
    let live = introspect::state(&mut client).unwrap();
    let order = live
        .tables
        .get(&("t_acme".to_string(), "Order".to_string()))
        .unwrap();
    assert_eq!(
        order.foreign_keys[0].parent,
        ("public".to_string(), "Plan".to_string())
    );
    let item = live
        .tables
        .get(&("t_bob".to_string(), "Item".to_string()))
        .unwrap();
    assert_eq!(
        item.foreign_keys[0].parent,
        ("t_bob".to_string(), "Order".to_string())
    );
    // The shared-only push and each tenant's push, with pruning, plan nothing for the others.
    for target in [None, Some("acme"), Some("bob")] {
        let wanted = udb::desired_for(&schema, target).unwrap();
        assert!(
            diff::plan(&wanted, &live, true)
                .unwrap()
                .statements
                .is_empty()
        );
    }

    // Unqualified tenant tables follow the search path, as the generated clients name them.
    let use_tenant = |client: &mut Client, tenant: &str| {
        client
            .execute(
                "SELECT set_config('search_path', $1, false)",
                &[&format!("\"t_{tenant}\", public")],
            )
            .unwrap();
    };
    client
        .batch_execute("INSERT INTO public.\"Plan\" VALUES (1, 'gold')")
        .unwrap();
    use_tenant(&mut client, "acme");
    client
        .batch_execute(
            "INSERT INTO \"Order\" VALUES (10, 1); INSERT INTO \"Item\" VALUES (100, 10)",
        )
        .unwrap();
    let count = |client: &mut Client, table: &str| -> i64 {
        client
            .query_one(&format!("SELECT count(*) FROM \"{table}\""), &[])
            .unwrap()
            .get(0)
    };
    assert_eq!(
        (count(&mut client, "Order"), count(&mut client, "Item")),
        (1, 1)
    );
    use_tenant(&mut client, "bob");
    assert_eq!(
        (count(&mut client, "Order"), count(&mut client, "Item")),
        (0, 0)
    );
    client.batch_execute("RESET search_path").unwrap();

    // A new column pushed to every tenant in one transaction, as push --all-tenants does.
    let changed =
        udb_schema::parse(&source.replace("  planId Int\n", "  planId Int\n  note   Text?\n"))
            .unwrap();
    let mut transaction = client.transaction().unwrap();
    let mut statements = 0;
    for target in [None, Some("acme"), Some("bob")] {
        let wanted = udb::desired_for(&changed, target).unwrap();
        let plan =
            diff::plan(&wanted, &introspect::state(&mut transaction).unwrap(), true).unwrap();
        statements += plan.statements.len();
        introspect::apply(&mut transaction, &plan).unwrap();
    }
    transaction.commit().unwrap();
    assert_eq!(
        statements, 2,
        "one ADD COLUMN per tenant, none for the shared tables"
    );
    let live = introspect::state(&mut client).unwrap();
    for tenant in ["acme", "bob"] {
        let wanted = udb::desired_for(&changed, Some(tenant)).unwrap();
        assert!(
            diff::plan(&wanted, &live, true)
                .unwrap()
                .statements
                .is_empty()
        );
    }

    // A shared table named like a tenant table would answer a connection without a tenant.
    client
        .batch_execute("CREATE TABLE public.\"Item\" (id bigint)")
        .unwrap();
    let live = introspect::state(&mut client).unwrap();
    for target in [None, Some("acme")] {
        let wanted = udb::desired_for(&changed, target).unwrap();
        let error = diff::plan(&wanted, &live, false).unwrap_err();
        assert!(
            error.contains("public.Item has the name of a @@tenant table"),
            "{error}"
        );
    }
    client.batch_execute("DROP TABLE public.\"Item\"").unwrap();

    let routine =
        format!("{source}\nprocedure close(id: Int) {{\n  delete Order where Order.id == id\n}}\n");
    let error = udb::desired_for(&udb_schema::parse(&routine).unwrap(), Some("acme")).unwrap_err();
    assert!(
        error.contains("a routine cannot use a tenant model"),
        "{error}"
    );
    for bad in ["Acme", "", "a-b", "x".repeat(41).as_str()] {
        assert!(udb::desired_for(&schema, Some(bad)).is_err(), "{bad}");
    }
    drop();
}

/// `udb advise` reads statistics without changing anything: a partitioned table counts its
/// pieces, rows in the default piece and missing range pieces are reported as upkeep.
/// A plain table is measured like a partitioned one, and the server reading names this
/// database and its own connection.
#[test]
fn stats_measure_plain_tables_and_the_server() {
    let Some((mut client, drop)) = database("stats") else {
        return;
    };
    let schema = udb_schema::parse("model Note {\n  id Int @id\n  body Text\n}\n").unwrap();
    push(&mut client, &desired(&schema).unwrap());
    client
        .batch_execute(
            "INSERT INTO \"Note\" SELECT g, repeat('x', 100) FROM generate_series(1, 40) g; \
             ANALYZE \"Note\"; SELECT pg_stat_force_next_flush()",
        )
        .unwrap();
    client.batch_execute("SELECT 1").unwrap();
    let live = introspect::state(&mut client).unwrap();
    let note = udb::advise::stats(&mut client, &live).unwrap().tables
        [&("public".to_string(), "Note".to_string())];
    assert_eq!(note.rows, Some(40.0));
    assert!(note.bytes > 0, "a plain table has a size");
    assert_eq!((note.inserts, note.updates, note.deletes), (40, 0, 0));

    let sample = udb::stats::postgres(&mut client, None).unwrap();
    assert!(sample.database.starts_with("udb_test_stats_"));
    assert!(sample.database_bytes > 0 && sample.uptime_seconds >= 0);
    let c = &sample.connections;
    assert!(
        c.active >= 1 && c.total >= c.active && c.max >= c.total,
        "{c:?}"
    );
    assert!(sample.commits > 0 && sample.rows_inserted >= 40);
    assert!(
        sample
            .cache_hit_ratio
            .is_some_and(|r| (0.0..=1.0).contains(&r))
    );
    let table = sample.tables.iter().find(|t| t.name == "Note").unwrap();
    assert_eq!((table.schema.as_str(), table.stats.inserts), ("public", 40));
    // The extension is not installed in a fresh database, which is said, not guessed.
    assert!(sample.statements.is_none());
    let json = serde_json::to_value(udb::stats::Sample::Postgresql(Box::new(sample))).unwrap();
    assert_eq!(json["provider"], "postgresql");
    assert!(json["tables"][0]["bytes"].is_i64());
    drop();
}

#[test]
fn advise_reads_statistics_and_reports_partition_upkeep() {
    let Some((mut client, drop)) = database("advise") else {
        return;
    };
    let source = r#"
model Event {
  id Int
  at Timestamp @default(now())
  @@id([id, at])
  @@partition(range: at, every: month, ahead: 1)
}
"#;
    let schema = udb_schema::parse(source).unwrap();
    push(&mut client, &desired(&schema).unwrap());
    client
        .batch_execute(
            "INSERT INTO \"Event\" (id) SELECT g FROM generate_series(1, 50) g; \
             INSERT INTO \"Event\" VALUES (99, '1999-01-01 00:00:00+00'); ANALYZE \"Event\"",
        )
        .unwrap();
    let before = introspect::state(&mut client).unwrap();
    let stats = udb::advise::stats(&mut client, &before).unwrap();
    let event = stats.tables[&("public".to_string(), "Event".to_string())];
    assert_eq!(event.rows, Some(51.0), "the pieces' rows are summed");
    assert!(event.bytes > 0);
    assert_eq!(
        stats.default_rows,
        [("public".to_string(), "Event".to_string())]
    );
    // Next month's piece goes missing, as when upkeep has not run.
    let rule = udb::RangeRule {
        every: udb_schema::Period::Month,
        ahead: 1,
        keep: None,
        date: false,
    };
    let today = before.today.as_deref().unwrap();
    let next = udb::range_pieces("Event", &rule, today).unwrap()[1]
        .0
        .clone();
    client
        .batch_execute(&format!(
            "ALTER TABLE \"Event\" DETACH PARTITION \"{next}\"; DROP TABLE \"{next}\""
        ))
        .unwrap();
    let live = introspect::state(&mut client).unwrap();
    let stats = udb::advise::stats(&mut client, &live).unwrap();
    let advice = udb::advise::advise(&schema, Some(&live), Some(&stats));
    let reasons: Vec<&str> = advice.iter().map(|a| a.reason.as_str()).collect();
    assert!(
        reasons
            .iter()
            .any(|r| r.contains("default piece holds rows")),
        "{reasons:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|r| r.contains(&format!("lacks the pieces {next}"))),
        "{reasons:?}"
    );
    assert!(
        advice.iter().all(|a| a.kind == "upkeep"),
        "a small table gets no split advice"
    );
    // Nothing was changed by reading.
    assert_eq!(introspect::state(&mut client).unwrap(), live);
    drop();
}

const CITUS_SHOP: &str = r#"
model Country {
  code Text @id
  @@shard(reference)
}
model Customer {
  id     Int     @id
  orders Order[]
  @@shard(key: id)
}
model Order {
  customerId Int
  id         Int
  country    Text
  placedAt   Timestamp
  customer   Customer @relation(fields: [customerId], references: [id])
  land       Country  @relation(fields: [country], references: [code])
  @@id([customerId, id, placedAt])
  @@shard(key: customerId)
  @@partition(range: placedAt, every: month, ahead: 1)
}
"#;

/// On a Citus server, push makes reference and distributed tables, related rows share a
/// node so keys hold and a query on the key reaches one shard, later pushes change sharded
/// tables in one transaction, and a change of shard key is refused.
#[test]
fn sharded_tables_push_to_citus_and_route_by_key() {
    let Some((mut client, drop)) = database_at("UDB_CITUS_URL", "citus") else {
        return;
    };
    push(&mut client, &state(CITUS_SHOP));
    let shards: Vec<(String, String, Option<String>)> = client
        .query(
            "SELECT logicalrelid::text, partmethod::text, \
               column_to_column_name(logicalrelid, partkey)::text \
             FROM pg_dist_partition WHERE logicalrelid::text NOT LIKE '%\\_p%' \
               AND logicalrelid::text NOT LIKE '%default%' ORDER BY 1",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        shards,
        [
            ("\"Country\"".into(), "n".into(), None),
            ("\"Customer\"".into(), "h".into(), Some("id".into())),
            ("\"Order\"".into(), "h".into(), Some("customerId".into())),
        ]
    );
    client
        .batch_execute(
            "INSERT INTO \"Country\" VALUES ('de'); \
             INSERT INTO \"Customer\" SELECT g FROM generate_series(1, 20) g; \
             INSERT INTO \"Order\" SELECT g, 1, 'de', now() FROM generate_series(1, 20) g",
        )
        .unwrap();
    let error = client
        .batch_execute("INSERT INTO \"Order\" VALUES (99, 1, 'de', now())")
        .unwrap_err();
    assert!(format!("{error:?}").contains("foreign key"), "{error:?}");
    let explain: Vec<String> = client
        .query(
            "EXPLAIN (COSTS OFF) SELECT * FROM \"Order\" WHERE \"customerId\" = 7",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        explain.iter().any(|l| l.trim() == "Task Count: 1"),
        "{explain:?}"
    );

    // A new column and new pieces on a distributed, partitioned table, in one push.
    let grown = CITUS_SHOP
        .replace(
            "placedAt   Timestamp",
            "placedAt   Timestamp\n  note       Text?",
        )
        .replace("ahead: 1", "ahead: 3");
    let plan = push(&mut client, &state(&grown));
    assert!(plan.statements[0].starts_with("SET LOCAL citus.multi_shard_modify_mode"));
    let count: i64 = client
        .query_one("SELECT count(*) FROM \"Order\"", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 20);

    let moved = grown.replace("@@shard(key: id)", "@@shard(reference)");
    let moved = moved.replace("@@shard(key: customerId)", "@@shard(reference)");
    let error = diff::plan(
        &state(&moved),
        &introspect::state(&mut client).unwrap(),
        true,
    )
    .unwrap_err();
    assert!(error.contains("moves its rows between nodes"), "{error}");
    std::mem::drop(client);
    drop();
}

/// Rules the database enforces push to a Citus server and hold on a table it spreads. Citus
/// refuses a subquery in a policy on a distributed table, so there an auth value is read
/// without the one that other tables' policies read it through.
#[test]
fn rules_push_to_citus_and_hold_on_a_distributed_table() {
    let Some((mut client, drop)) = database_at("UDB_CITUS_URL", "citus_rules") else {
        return;
    };
    let schema = "role citus_buyer\nauth {\n  userId Int\n}\n\
        model Plain {\n  id Int @id\n  @@allow(read, citus_buyer, where: id == auth.userId)\n}\n\
        model Order {\n  customerId Int\n  id Int\n  note Text\n  @@id([customerId, id])\n  @@shard(key: customerId)\n  \
        @@allow(all, citus_buyer, where: customerId == auth.userId)\n}";
    push(&mut client, &state(schema));
    let policy = |client: &mut Client, table: &str| -> String {
        let found = client
            .query_one(
                "SELECT qual FROM pg_policies WHERE tablename = $1 LIMIT 1",
                &[&table],
            )
            .unwrap();
        found.get(0)
    };
    assert!(
        policy(&mut client, "Plain").contains("SELECT"),
        "once per statement"
    );
    assert!(
        !policy(&mut client, "Order").contains("SELECT"),
        "no subquery on Citus"
    );
    // The role may log in: Citus connects to its workers as the role a transaction switched
    // to. One made before, which may not, is let in by the next push.
    let may_log_in = |client: &mut Client| -> bool {
        let role = client
            .query_one(
                "SELECT rolcanlogin FROM pg_roles WHERE rolname = 'citus_buyer'",
                &[],
            )
            .unwrap();
        role.get(0)
    };
    assert!(may_log_in(&mut client));
    client
        .batch_execute("ALTER ROLE citus_buyer NOLOGIN")
        .unwrap();
    let plan = push(&mut client, &state(schema));
    assert_eq!(
        plan.statements.last().map(String::as_str),
        Some("ALTER ROLE \"citus_buyer\" LOGIN")
    );
    assert_eq!(plan.statements.len(), 2, "that, after Citus's own setting");
    assert!(may_log_in(&mut client));
    client
        .batch_execute("INSERT INTO \"Order\" VALUES (1, 1, 'mine'), (2, 1, 'theirs')")
        .unwrap();
    // As the role, with its auth value: its own rows, read and written.
    let mut tx = client.transaction().unwrap();
    tx.batch_execute("SET LOCAL ROLE citus_buyer; SELECT set_config('udb.userid', '1', true)")
        .unwrap();
    let seen: i64 = tx
        .query_one("SELECT count(*) FROM \"Order\"", &[])
        .unwrap()
        .get(0);
    assert_eq!(seen, 1);
    let changed = tx
        .execute("UPDATE \"Order\" SET note = 'edited'", &[])
        .unwrap();
    assert_eq!(changed, 1);
    let stray = tx.execute("INSERT INTO \"Order\" VALUES (2, 9, 'stray')", &[]);
    let refused = stray.unwrap_err();
    assert_eq!(refused.code().map(|c| c.code()), Some("42501"), "{refused}");
    tx.rollback().unwrap();
    let theirs: String = client
        .query_one("SELECT note FROM \"Order\" WHERE \"customerId\" = 2", &[])
        .unwrap()
        .get(0);
    assert_eq!(theirs, "theirs");
    std::mem::drop(client);
    drop();
}

/// A server without Citus refuses a sharded schema with PostgreSQL's own message.
#[test]
fn a_server_without_citus_refuses_a_sharded_push_and_keeps_nothing() {
    let Some((mut client, drop)) = database("nocitus") else {
        return;
    };
    let plan = diff::plan(
        &state(CITUS_SHOP),
        &introspect::state(&mut client).unwrap(),
        true,
    )
    .unwrap();
    let mut transaction = client.transaction().unwrap();
    let error = introspect::apply(&mut transaction, &plan).unwrap_err();
    assert!(format!("{error:?}").contains("citus"), "{error:?}");
    std::mem::drop(transaction);
    assert!(introspect::state(&mut client).unwrap().tables.is_empty());
    std::mem::drop(client);
    drop();
}

const ACTIONS: &str = r#"datasource main {
  provider "postgresql"
}
datasource cache {
  provider "redis"
}
enum Tier {
  standard
  gold
}
model Customer in main {
  id Int @id
  name Text
  tier Tier
  joined Timestamp?
}
model Order in main {
  id Int @id
  customerId Int
  total Float
}
model Session in cache {
  token Text @id
  customerId Int
  tier Tier
  note Text?
  seen Timestamp?
  ref Uuid?
  ok Bool
  score Float

  @@ttl(60)
}
action signIn(customerId: Int, token: Text, ref: Uuid): Customer {
  let c = one(Customer where id == customerId)
  if (c == null) {
    raise "no such customer"
  }
  set Session { token: token, customerId: c.id, tier: c.tier, note: c.name, seen: c.joined, ref: ref, ok: true, score: 1.5 }
  return c
}
action find(customerId: Int): Customer {
  let c = one(Customer where id == customerId)
  return c
}
action orders(customerId: Int): Order[] {
  return all(Order where Order.customerId == customerId)
}
action spent(customerId: Int): Float {
  return coalesce(sum(Order.total where Order.customerId == customerId), 0.0)
}
action signOut(token: Text) {
  delete Session where token == token
}
action sweep(prefix: Text) {
  for (c in Customer) {
    if (c.tier == "gold") {
      delete Session where token == concat(prefix, c.name)
    } else {
      set Session { token: concat(prefix, c.name), customerId: c.id, tier: "standard", ok: false, score: 0 }
    }
  }
}
action orphan(token: Text) {
  let c = one(Customer where id == 0 - 1)
  set Session { token: token, customerId: c.id, tier: "gold", ok: true, score: 0 }
}
action undo(token: Text) {
  insert Order { id: 99, customerId: 1, total: 1 }
  set Session { token: token, customerId: 1, tier: "gold", ok: true, score: 0 }
  raise "changed my mind"
}
"#;

/// The redis writes an action queued, in the order of their versions, taken out of the
/// outbox: what a drain would hand to the function library.
fn queued(client: &mut Client) -> serde_json::Value {
    let rows = client
        .query("DELETE FROM public._udb_outbox RETURNING v, op::text", &[])
        .unwrap();
    let mut ops: Vec<(i64, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    ops.sort();
    (ops.iter())
        .map(|(_, op)| serde_json::from_str::<serde_json::Value>(op).unwrap())
        .collect()
}

/// An action is one function that returns its result and queues its redis writes in the
/// outbox, in its own transaction, each value already the text a key-value client stores. It reads the same under any session
/// settings, queues nothing it could not write, and migrates like any function.
#[test]
fn an_action_returns_its_result_and_the_redis_writes_it_queued() {
    let Some((mut client, drop)) = database("actions") else {
        return;
    };
    let schema = udb_schema::parse(ACTIONS).unwrap();
    push(&mut client, &desired(&schema.narrow("main")).unwrap());
    client
        .batch_execute(
            "INSERT INTO \"Customer\" VALUES (1, 'Ann \"A\" é', 'gold', '1969-12-31 23:59:59.5+00'), (2, 'Bo', 'standard', NULL);
             INSERT INTO \"Order\" VALUES (7, 1, 2.5), (3, 1, 1e-7), (5, 2, 4);
             SET TIME ZONE 'Asia/Kolkata'; SET datestyle = 'SQL, DMY'; SET extra_float_digits = -5",
        )
        .unwrap();
    let mut call = |sql: &str| -> Result<serde_json::Value, String> {
        let row = client
            .query_one(&format!("SELECT {sql}::text"), &[])
            .map_err(|e| {
                e.as_db_error()
                    .map_or(e.to_string(), |d| d.message().to_string())
            })?;
        let mut out: serde_json::Value = serde_json::from_str(&row.get::<_, String>(0)).unwrap();
        out["ops"] = queued(&mut client);
        Ok(out)
    };
    let json = |text: &str| -> serde_json::Value { serde_json::from_str(text).unwrap() };

    let signed = call("\"signIn\"(1, 'tok', '00010203-0405-0607-0809-0a0b0c0d0eff')").unwrap();
    assert_eq!(
        signed,
        json(
            r#"{"result": ["1", "Ann \"A\" é", "gold", "1969-12-31 23:59:59.5+00"],
                "ops": [{"source": "cache", "model": "Session", "k": "{\"Text\":\"tok\"}", "f": ["token", "customerId", "tier", "note", "seen", "ref", "ok", "score"], "set": [
                  "{\"Text\":\"tok\"}", "{\"Int\":1}", "{\"Text\":\"gold\"}",
                  "{\"Text\":\"Ann \\\"A\\\" é\"}", "{\"Timestamp\":-500000}",
                  "{\"Uuid\":[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,255]}",
                  "{\"Bool\":true}", "{\"Float\":1.5}"]}]}"#
        )
    );
    // A column left out, or given null, is stored as the null every client writes.
    let swept = call("sweep('s:')").unwrap();
    assert_eq!(
        swept,
        json(
            r#"{"ops": [{"source": "cache", "model": "Session", "k": "{\"Text\":\"s:Ann \\\"A\\\" é\"}", "del": ["{\"Text\":\"s:Ann \\\"A\\\" é\"}"]},
                        {"source": "cache", "model": "Session", "k": "{\"Text\":\"s:Bo\"}", "f": ["token", "customerId", "tier", "note", "seen", "ref", "ok", "score"], "set": [
                          "{\"Text\":\"s:Bo\"}", "{\"Int\":2}", "{\"Text\":\"standard\"}",
                          "\"Null\"", "\"Null\"", "\"Null\"", "{\"Bool\":false}", "{\"Float\":0}"]}]}"#
        )
    );
    assert_eq!(
        call("\"signOut\"('tok')").unwrap(),
        json(
            r#"{"ops": [{"source": "cache", "model": "Session", "k": "{\"Text\":\"tok\"}", "del": ["{\"Text\":\"tok\"}"]}]}"#
        )
    );

    // Rows come by primary key, each column as text; no row is null, no rows an empty list.
    assert_eq!(
        call("find(2)").unwrap(),
        json(r#"{"result": ["2", "Bo", "standard", null], "ops": []}"#)
    );
    assert_eq!(
        call("find(9)").unwrap(),
        json(r#"{"result": null, "ops": []}"#)
    );
    assert_eq!(
        call("orders(1)").unwrap(),
        json(r#"{"result": [["3", "1", "1e-07"], ["7", "1", "2.5"]], "ops": []}"#)
    );
    assert_eq!(
        call("orders(9)").unwrap(),
        json(r#"{"result": [], "ops": []}"#)
    );
    assert_eq!(
        call("spent(1)").unwrap(),
        json(r#"{"result": "2.5000001", "ops": []}"#)
    );

    // What could not be written to redis fails here, before anything commits.
    assert_eq!(
        call("\"signIn\"(9, 't', NULL)").unwrap_err(),
        "no such customer"
    );
    assert_eq!(
        call("orphan('t')").unwrap_err(),
        "Session.customerId is required"
    );
    assert_eq!(
        call("\"signOut\"(NULL)").unwrap_err(),
        "Session.token: a key is not null"
    );
    assert_eq!(call("undo('t')").unwrap_err(), "changed my mind");
    let kept: i64 = client
        .query_one("SELECT count(*) FROM \"Order\" WHERE id = 99", &[])
        .unwrap()
        .get(0);
    assert_eq!(kept, 0);

    // It is a function like any other: a removed one is dropped, with --prune.
    let start = ACTIONS.find("action signOut").unwrap();
    let end = start + ACTIONS[start..].find("\n}\n").unwrap() + 3;
    let fewer = udb_schema::parse(&format!("{}{}", &ACTIONS[..start], &ACTIONS[end..])).unwrap();
    let fewer = desired(&fewer.narrow("main")).unwrap();
    let plan = diff::plan(&fewer, &introspect::state(&mut client).unwrap(), true).unwrap();
    assert_eq!(plan.statements.len(), 1, "{:?}", plan.statements);
    assert!(plan.statements[0].starts_with("DROP FUNCTION \"public\".\"signOut\"("));
    drop();
}

const FUNCTION_FORMS: &str = r#"datasource main {
  provider "postgresql"
}

datasource cache {
  provider "redis"
}

model Product in main {
  id    Int @id
  stock Int
  sold  Int @default(0)
}

model Item in main {
  orderId   Int
  productId Int
  qty       Int

  @@id([orderId, productId])
}

model Session in cache {
  token     Text @id
  productId Int
}

fn ordered(orderId: Int): Int {
  let total = sum(Item, { orderId: orderId }, (item) => item.qty)
  return coalesce(total, 0)
}

fn ship(orderId: Int) {
  let items = findMany(Item, (item) => item.orderId == orderId && item.qty > 0)
  each(items, (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    update(Product, { id: item.productId }, (product) => { stock: product.stock - item.qty })
  })
  delete(Item, { orderId: orderId })
}

@trigger(before, [update], on: Product, when: old.stock != new.stock)
fn countSold(new: Product?, old: Product?) {
  new.sold = old.sold + old.stock - new.stock
}

@action
fn watch(productId: Int, token: Text): Product {
  let product = findOne(Product, { id: productId })
  if (product == null) {
    raise("no such product")
  }
  afterCommit(() => set(Session, { token: token, productId: product.id }))
  return product
}

@action(in: main)
fn forget(token: Text) {
  afterCommit(() => delete(Session, { token: token }))
}

@action
fn low(under: Int): Product[] {
  return findMany(Product, (product) => product.stock < under)
}
"#;

/// Routines written as `fn` with the function forms push and run: the function, the row
/// loop, the trigger with `when`, and the actions with what they queue for after the commit.
#[test]
fn function_forms_push_and_run_as_written() {
    let Some((mut client, drop)) = database("function_forms") else {
        return;
    };
    let schema = udb_schema::parse(FUNCTION_FORMS).unwrap();
    push(&mut client, &desired(&schema.narrow("main")).unwrap());
    client
        .batch_execute(
            "INSERT INTO \"Product\" VALUES (1, 10), (2, 3);
             INSERT INTO \"Item\" VALUES (7, 1, 4), (7, 2, 3), (8, 2, 1);",
        )
        .unwrap();
    let int = |client: &mut Client, sql: &str| -> i64 {
        let row = client.query_one(&format!("SELECT ({sql})::bigint"), &[]);
        row.unwrap().get(0)
    };
    assert_eq!(int(&mut client, "ordered(7)"), 7);
    assert_eq!(int(&mut client, "ordered(99)"), 0);

    client.batch_execute("CALL ship(7)").unwrap();
    let rows = client
        .query(
            "SELECT id::int, stock::int, sold::int FROM \"Product\" ORDER BY id",
            &[],
        )
        .unwrap();
    let rows: Vec<(i32, i32, i32)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        rows,
        [(1, 6, 4), (2, 0, 3)],
        "each updated its row and the trigger counted"
    );
    assert_eq!(int(&mut client, "SELECT count(*) FROM \"Item\""), 1);
    // The loop's `raise` undoes the whole call.
    let refused = client.batch_execute("CALL ship(8)").unwrap_err();
    assert_eq!(refused.as_db_error().unwrap().message(), "not enough stock");
    assert_eq!(int(&mut client, "SELECT count(*) FROM \"Item\""), 1);

    let mut call = |sql: &str| -> serde_json::Value {
        let row = client
            .query_one(&format!("SELECT {sql}::text"), &[])
            .unwrap();
        let mut out: serde_json::Value = serde_json::from_str(&row.get::<_, String>(0)).unwrap();
        out["ops"] = queued(&mut client);
        out
    };
    let json = |text: &str| -> serde_json::Value { serde_json::from_str(text).unwrap() };
    assert_eq!(
        call("watch(1, 'tok')"),
        json(
            r#"{"result": ["1", "6", "4"],
                "ops": [{"source": "cache", "model": "Session", "k": "{\"Text\":\"tok\"}", "f": ["token", "productId"], "set": ["{\"Text\":\"tok\"}", "{\"Int\":1}"]}]}"#
        )
    );
    assert_eq!(
        call("forget('tok')"),
        json(
            r#"{"ops": [{"source": "cache", "model": "Session", "k": "{\"Text\":\"tok\"}", "del": ["{\"Text\":\"tok\"}"]}]}"#
        )
    );
    assert_eq!(
        call("low(5)"),
        json(r#"{"result": [["2", "0", "3"]], "ops": []}"#)
    );
    drop();
}

const BATCH: &str = r#"datasource main {
  provider "postgresql"
}

model Product in main {
  id    Int @id
  stock Int
  sold  Int @default(0)
}

model Item in main {
  orderId   Int
  productId Int
  qty       Int

  @@id([orderId, productId])
}

model Shipped in main {
  orderId   Int
  productId Int
  qty       Int
  left      Int

  @@id([orderId, productId])
}

@trigger(before, [update], on: Product, when: old.stock != new.stock)
fn countSold(new: Product?, old: Product?) {
  new.sold = old.sold + old.stock - new.stock
}

fn shipRows(orderId: Int) {
  each(findMany(Item, { orderId: orderId }), (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product == null) {
      raise("no such product")
    }
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    insert(Shipped, { orderId: item.orderId, productId: item.productId, qty: item.qty, left: product.stock - item.qty })
    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })
  })
}

fn shipSet(orderId: Int) {
  batch(main, findMany(Item, { orderId: orderId }), (item) => {
    let product = findOne(Product, { id: item.productId })
    if (product == null) {
      raise("no such product")
    }
    if (product.stock < item.qty) {
      raise("not enough stock")
    }
    insert(Shipped, { orderId: item.orderId, productId: item.productId, qty: item.qty, left: product.stock - item.qty })
    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })
  })
}

fn clearRows(orderId: Int) {
  each(findMany(Shipped, { orderId: orderId }), (done) => {
    delete(Item, { orderId: done.orderId, productId: done.productId })
  })
}

fn clearSet(orderId: Int) {
  batch(main, findMany(Shipped, { orderId: orderId }), (done) => {
    delete(Item, { orderId: done.orderId, productId: done.productId })
  })
}
"#;

/// A `batch` and the row loop with the same body leave the same rows, raise the same
/// message for the same data, and a batch that raises changes nothing: the same procedures
/// run on the same data in two databases, which are then compared table by table.
#[test]
fn a_batch_gives_what_the_row_loop_gives() {
    let (Some((mut rows, drop_rows)), Some((mut set, drop_set))) =
        (database("batch_rows"), database("batch_set"))
    else {
        return;
    };
    let schema = udb_schema::parse(BATCH).unwrap();
    let data = "INSERT INTO \"Product\" VALUES (1, 10), (2, 3), (3, 0), (4, 100);
         INSERT INTO \"Item\" VALUES (7, 1, 4), (7, 2, 3), (7, 4, 1), (8, 2, 1), (8, 3, 1), (8, 9, 1), (9, 9, 1), (9, 3, 5), (10, 4, 2);";
    for client in [&mut rows, &mut set] {
        push(client, &desired(&schema).unwrap());
        client.batch_execute(data).unwrap();
    }
    let tables = |client: &mut Client| -> Vec<String> {
        ["Product", "Item", "Shipped"]
            .iter()
            .map(|table| {
                let sql = format!(
                    "SELECT coalesce(string_agg(t::text, ';' ORDER BY t::text), '') FROM \"{table}\" t"
                );
                client.query_one(&sql, &[]).unwrap().get::<_, String>(0)
            })
            .collect()
    };
    let run = |client: &mut Client, call: &str| -> Result<(), String> {
        client.batch_execute(call).map_err(|e| {
            e.as_db_error()
                .map_or(e.to_string(), |d| d.message().to_string())
        })
    };
    // Order 7 ships; 8 lacks stock for product 2 before it meets the missing product 9; 9
    // meets a product short of stock (3) before the missing one (9), in key order; 10 ships;
    // 11 has no items. Then the shipped items are cleared.
    for order in [7, 8, 9, 10, 11] {
        let by_rows = run(&mut rows, &format!("CALL \"shipRows\"({order})"));
        let by_set = run(&mut set, &format!("CALL \"shipSet\"({order})"));
        assert_eq!(by_rows, by_set, "order {order}");
        assert_eq!(tables(&mut rows), tables(&mut set), "order {order}");
    }
    assert_eq!(
        run(&mut set, "CALL \"shipSet\"(8)").unwrap_err(),
        "not enough stock"
    );
    assert_eq!(
        run(&mut set, "CALL \"shipSet\"(9)").unwrap_err(),
        "not enough stock"
    );
    let shipped = tables(&mut set);
    assert_eq!(
        shipped[0], "(1,6,4);(2,0,3);(3,0,0);(4,97,3)",
        "stock taken once per item, and the trigger counted each"
    );
    assert_eq!(shipped[2], "(10,4,2,97);(7,1,4,6);(7,2,3,0);(7,4,1,99)");
    for order in [7, 10] {
        run(&mut rows, &format!("CALL \"clearRows\"({order})")).unwrap();
        run(&mut set, &format!("CALL \"clearSet\"({order})")).unwrap();
        assert_eq!(tables(&mut rows), tables(&mut set), "cleared {order}");
    }
    assert_eq!(
        tables(&mut set)[1],
        "(8,2,1);(8,3,1);(8,9,1);(9,3,5);(9,9,1)"
    );
    drop_rows();
    drop_set();
}

#[test]
fn shaped_indexes_push_and_then_plan_nothing() {
    let Some((mut client, drop)) = database("shaped_indexes") else {
        return;
    };
    let source = "model Task {
  id      Int   @id
  state   Text
  dueDate Date? @map(\"due_date\")
  email   Text
  labels  Text[]
  fields  Json
  @@map(\"tasks\")
  @@index([state], name: \"tasks_one_active\", unique: true, where: \"state = 'active'\")
  @@index([dueDate], where: \"due_date IS NOT NULL\")
  @@index([labels], type: Gin)
  @@index([fields], type: Gin, ops: [fields: \"jsonb_path_ops\"])
  @@index([email], name: \"tasks_email_pattern\", ops: [email: \"text_pattern_ops\"])
  @@index(expressions: [\"lower(email)\"], name: \"tasks_email_ci\")
}";
    push(&mut client, &state(source));
    // The partial unique index is the database's: a second active row is refused, a
    // second closed one is not.
    let insert =
        "INSERT INTO tasks (id, state, email, labels, fields) VALUES ($1, $2, 'a', '{}', '{}')";
    client.execute(insert, &[&1i64, &"active"]).unwrap();
    client.execute(insert, &[&2i64, &"closed"]).unwrap();
    client.execute(insert, &[&3i64, &"closed"]).unwrap();
    let second = client.execute(insert, &[&4i64, &"active"]).unwrap_err();
    assert_eq!(
        second.code(),
        Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
    );
    let methods: Vec<(String, String)> = client
        .query(
            "SELECT ic.relname::text, am.amname::text FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
             JOIN pg_am am ON am.oid = ic.relam WHERE i.indrelid = 'tasks'::regclass AND NOT i.indisprimary ORDER BY 1",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert!(
        methods.contains(&("tasks_labels_idx".into(), "gin".into())),
        "{methods:?}"
    );
    std::mem::drop(client);
    drop();
}

#[test]
fn storage_types_push_and_the_database_enforces_them() {
    let Some((mut client, drop)) = database("storage_types") else {
        return;
    };
    let source = "model T {
  id Int @id @db(Int32)
  small Int @db(Int16)
  ratio Float @db(Float32)
  at Timestamp(3) @db(NoTimeZone)
  counts Int[] @db(Int32)
  @@map(\"t\")
}";
    push(&mut client, &state(source));
    let insert =
        "INSERT INTO t VALUES ($1::text::bigint, 1, 0.5, '2026-01-02 03:04:05.678+05:30', '{1}')";
    client.execute(insert, &[&"7"]).unwrap();
    // Out of `integer`'s range: the database refuses, it does not wrap.
    let big = client.execute(insert, &[&"4294967296"]).unwrap_err();
    assert_eq!(
        big.code(),
        Some(&postgres::error::SqlState::NUMERIC_VALUE_OUT_OF_RANGE)
    );
    // A time without zone keeps the wall time written, offset ignored: clients write UTC.
    let at: String = client
        .query_one("SELECT at::text FROM t WHERE id = 7", &[])
        .unwrap()
        .get(0);
    assert_eq!(at, "2026-01-02 03:04:05.678");
    std::mem::drop(client);
    drop();
}

#[test]
fn sql_and_sequence_defaults_push_fill_rows_and_then_plan_nothing() {
    let Some((mut client, drop)) = database("database_defaults") else {
        return;
    };
    let source = "model T {
  id   Int  @id @default(autoincrement())
  rank Int  @default(sequence: \"t_rank\", start: 1024, step: 1024)
  code Text @default(sql: \"'run_' || replace(gen_random_uuid()::text, '-', '')\")
  @@map(\"t\")
}";
    push(&mut client, &state(source));
    client
        .batch_execute("INSERT INTO t DEFAULT VALUES; INSERT INTO t DEFAULT VALUES")
        .unwrap();
    let rows: Vec<(i64, i64, String)> = client
        .query("SELECT id, rank, code FROM t ORDER BY id", &[])
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!((rows[0].0, rows[0].1), (1, 1024));
    assert_eq!((rows[1].0, rows[1].1), (2, 2048));
    assert!(
        rows[0].2.starts_with("run_") && rows[0].2.len() == 36,
        "{rows:?}"
    );
    // The sequences belong to their columns: dropping the table drops them.
    client.batch_execute("DROP TABLE t").unwrap();
    let left: i64 = client
        .query_one("SELECT count(*) FROM pg_class WHERE relkind = 'S'", &[])
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    std::mem::drop(client);
    drop();
}

#[test]
fn updated_at_is_set_by_the_database_on_every_update() {
    let Some((mut client, drop)) = database("updated_at") else {
        return;
    };
    let source = "model T {
  id    Int       @id
  name  Text
  at    Timestamp @default(now()) @updatedAt
  @@map(\"t\")
}";
    push(&mut client, &state(source));
    client
        .batch_execute("INSERT INTO t (id, name, at) VALUES (1, 'a', '2000-01-01Z')")
        .unwrap();
    client
        .batch_execute("UPDATE t SET name = 'b' WHERE id = 1")
        .unwrap();
    let recent: bool = client
        .query_one("SELECT at > now() - interval '1 minute' FROM t", &[])
        .unwrap()
        .get(0);
    assert!(
        recent,
        "an update sets the column whatever the statement says"
    );
    std::mem::drop(client);
    drop();
}

#[test]
fn a_stored_search_document_is_a_generated_column_with_its_index() {
    let Some((mut client, drop)) = database("stored_search") else {
        return;
    };
    let source = "model Task {
  id    Int   @id
  title Text
  body  Text?
  @@map(\"tasks\")
  @@search(name: \"tasks_text\", fields: [title: 2.0, body], stored: \"search_document\")
}";
    push(&mut client, &state(source));
    client
        .batch_execute(
            "INSERT INTO tasks (id, title, body) VALUES (1, 'Fix the bolt', NULL), (2, 'Paint', 'a bolt')",
        )
        .unwrap();
    let found: Vec<i64> = client
        .query(
            "SELECT id FROM tasks WHERE search_document @@ websearch_to_tsquery('simple', 'bolt') \
             ORDER BY ts_rank('{0.5,0.5,0.5,1}', search_document, websearch_to_tsquery('simple', 'bolt')) DESC, id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    // The title weighs more than the body.
    assert_eq!(found, [1, 2]);
    // Changing the fields changes the expression in place; then nothing is left to plan.
    let plan = push(
        &mut client,
        &state(&source.replace("fields: [title: 2.0, body]", "fields: [title]")),
    );
    assert!(
        plan.statements.iter().any(|s| s.contains("SET EXPRESSION")),
        "{:?}",
        plan.statements
    );
    std::mem::drop(client);
    drop();
}

#[test]
fn sql_blocks_push_as_written_and_are_replaced_when_changed() {
    let Some((mut client, drop)) = database("sql_blocks") else {
        return;
    };
    let source = "model Task {
  id  Int  @id
  key Text?
  @@map(\"tasks\")
}

sql $$
CREATE OR REPLACE FUNCTION set_key() RETURNS trigger LANGUAGE plpgsql AS $body$
BEGIN
  -- Dynamic SQL, which the routine language does not have.
  EXECUTE format('SELECT %L || %s', 'T-', NEW.id) INTO NEW.key;
  RETURN NEW;
END $body$
$$

sql $$ CREATE TRIGGER tasks_key BEFORE INSERT ON tasks FOR EACH ROW EXECUTE FUNCTION set_key() $$
";
    push(&mut client, &state(source));
    client
        .batch_execute("INSERT INTO tasks (id) VALUES (7)")
        .unwrap();
    let key: String = client
        .query_one("SELECT key FROM tasks", &[])
        .unwrap()
        .get(0);
    assert_eq!(key, "T-7");
    // A changed body is replaced in place, and the trigger left alone.
    let changed = source.replace("'T-'", "'K-'");
    let plan = push(&mut client, &state(&changed));
    assert!(
        plan.statements.iter().all(|s| !s.contains("TRIGGER")),
        "{:?}",
        plan.statements
    );
    client
        .batch_execute("INSERT INTO tasks (id) VALUES (8)")
        .unwrap();
    let key: String = client
        .query_one("SELECT key FROM tasks WHERE id = 8", &[])
        .unwrap()
        .get(0);
    assert_eq!(key, "K-8");
    std::mem::drop(client);
    drop();
}

#[test]
fn generated_columns_push_index_and_then_plan_nothing() {
    let Some((mut client, drop)) = database("generated_columns") else {
        return;
    };
    let source = "model Task {
  id    Int  @id
  key   Text
  title Text
  @@map(\"tasks\")
  @@generated(column: \"search_document\", type: \"tsvector\", sql: \"to_tsvector('simple', key || ' ' || title)\")
  @@index(expressions: [\"search_document\"], name: \"tasks_search\", type: Gin)
}";
    push(&mut client, &state(source));
    client
        .batch_execute("INSERT INTO tasks VALUES (1, 'PL-1', 'fix bolt'), (2, 'PL-2', 'paint')")
        .unwrap();
    let id: i64 = client
        .query_one(
            "SELECT id FROM tasks WHERE search_document @@ to_tsquery('simple', 'bolt')",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(id, 1);
    std::mem::drop(client);
    drop();
}

#[test]
fn adopt_marks_a_database_another_tool_made_and_then_nothing_is_left_to_plan() {
    let Some((mut client, drop)) = database("adopt") else {
        return;
    };
    // As Prisma's migrations and hand-written SQL would leave it.
    client
        .batch_execute(
            "CREATE TABLE \"Task\" (
               id serial PRIMARY KEY,
               state text NOT NULL,
               title text NOT NULL,
               labels text[] NOT NULL,
               code text NOT NULL DEFAULT ('run_'::text || replace((gen_random_uuid())::text, '-'::text, ''::text)),
               \"updatedAt\" timestamp(3) NOT NULL,
               search_document tsvector GENERATED ALWAYS AS (to_tsvector('simple', title)) STORED);
             CREATE UNIQUE INDEX one_active ON \"Task\"(state) WHERE state='active';
             CREATE INDEX task_labels ON \"Task\" USING gin(labels);
             CREATE INDEX task_search ON \"Task\" USING gin(search_document);
             CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.\"updatedAt\" := now(); RETURN NEW; END $$;
             CREATE TRIGGER task_stamp BEFORE UPDATE ON \"Task\" FOR EACH ROW EXECUTE FUNCTION stamp();
             INSERT INTO \"Task\" (state, title, labels, \"updatedAt\") VALUES ('active', 'bolt', '{a}', now());",
        )
        .unwrap();
    let source = "model Task {
  id        Int       @id @default(sequence: \"Task_id_seq\") @db(Int32)
  state     Text
  title     Text
  labels    Text[]
  code      Text      @default(sql: \"'run_' || replace(gen_random_uuid()::text, '-', '')\")
  updatedAt Timestamp(3) @db(NoTimeZone)
  @@generated(column: \"search_document\", type: \"tsvector\", sql: \"to_tsvector('simple', title)\")
  @@index([state], name: \"one_active\", unique: true, where: \"state = 'active'\")
  @@index([labels], name: \"task_labels\", type: Gin)
  @@index(expressions: [\"search_document\"], name: \"task_search\", type: Gin)
}

sql $$
CREATE OR REPLACE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS $b$ BEGIN NEW.\"updatedAt\" := now(); RETURN NEW; END $b$
$$

sql $$ CREATE TRIGGER task_stamp BEFORE UPDATE ON \"Task\" FOR EACH ROW EXECUTE FUNCTION stamp() $$
";
    let desired = state(source);
    // A column the database lacks is refused, and nothing changes.
    let more = state(&source.replace("  title     Text\n", "  title     Text\n  extra Text?\n"));
    let mut tx = client.transaction().unwrap();
    let refused = udb::adopt::plan(&mut tx, &more).unwrap().unwrap_err();
    assert!(
        refused.iter().any(|s| s.contains("ADD COLUMN \"extra\"")),
        "{refused:?}"
    );
    tx.rollback().unwrap();

    let mut tx = client.transaction().unwrap();
    let marks = udb::adopt::plan(&mut tx, &desired)
        .unwrap()
        .unwrap_or_else(|refused| panic!("refused: {refused:#?}"));
    for statement in &marks {
        tx.batch_execute(statement).unwrap();
    }
    tx.commit().unwrap();
    assert!(
        marks
            .iter()
            .all(|s| !s.starts_with("CREATE INDEX") && !s.starts_with("DROP")),
        "{marks:#?}"
    );
    let again = diff::plan(&desired, &introspect::state(&mut client).unwrap(), false).unwrap();
    assert_eq!(
        again.statements,
        Vec::<String>::new(),
        "adopted, nothing is left to plan"
    );
    let rows: i64 = client
        .query_one("SELECT count(*) FROM \"Task\"", &[])
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
    std::mem::drop(client);
    drop();
}

#[test]
fn pull_writes_a_schema_that_adopts_the_database_it_was_read_from() {
    let Some((mut client, drop)) = database("pull") else {
        return;
    };
    client
        .batch_execute(
            "CREATE TYPE \"Role\" AS ENUM ('ADMIN', 'MEMBER');
             CREATE TABLE \"User\" (id serial PRIMARY KEY, email text NOT NULL, role \"Role\" NOT NULL DEFAULT 'MEMBER',
               \"createdAt\" timestamp(3) NOT NULL DEFAULT CURRENT_TIMESTAMP);
             CREATE UNIQUE INDEX \"User_email_key\" ON \"User\"(email);
             CREATE TABLE \"Task\" (id text PRIMARY KEY DEFAULT (gen_random_uuid())::text, \"ownerId\" integer NOT NULL
               REFERENCES \"User\"(id) ON DELETE CASCADE, state text NOT NULL, labels text[] NOT NULL DEFAULT '{}',
               price numeric(10,2), body text NOT NULL,
               search_document tsvector GENERATED ALWAYS AS (to_tsvector('simple', body)) STORED,
               CHECK (price >= 0));
             CREATE INDEX task_open ON \"Task\"(\"ownerId\") WHERE state <> 'done';
             CREATE INDEX task_labels ON \"Task\" USING gin(labels);
             CREATE INDEX task_search ON \"Task\" USING gin(search_document);
             CREATE TABLE odd (id int PRIMARY KEY, x money);
             CREATE FUNCTION stamp() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
             CREATE TRIGGER task_stamp BEFORE UPDATE ON \"Task\" FOR EACH ROW EXECUTE FUNCTION stamp();",
        )
        .unwrap();
    let pulled = udb::pull::pull(&mut client).unwrap();
    for part in [
        "@db(Int32)",
        "@default(sequence: \"User_id_seq\")",
        "@db(NoTimeZone)",
        "where: \"state <> 'done'::text\"",
        "type: Gin",
        "@@generated(column: \"search_document\"",
        "onDelete: Cascade",
        "CREATE OR REPLACE FUNCTION public.stamp()",
    ] {
        assert!(pulled.text.contains(part), "{part}:\n{}", pulled.text);
    }
    // A table it cannot write exactly is left out and said so; the check's name differs.
    assert!(
        pulled.skipped.iter().any(|s| s.contains("\"odd\"")),
        "{:?}",
        pulled.skipped
    );
    let schema = udb_schema::parse(&pulled.text).unwrap();
    let desired = desired(&schema).unwrap();
    let mut tx = client.transaction().unwrap();
    match udb::adopt::plan(&mut tx, &desired).unwrap() {
        Ok(marks) => {
            for s in &marks {
                tx.batch_execute(s).unwrap();
            }
        }
        Err(refused) => panic!("refused: {refused:#?}\n{}", pulled.text),
    }
    tx.commit().unwrap();
    let again = diff::plan(&desired, &introspect::state(&mut client).unwrap(), false).unwrap();
    assert_eq!(again.statements, Vec::<String>::new());
    std::mem::drop(client);
    drop();
}
