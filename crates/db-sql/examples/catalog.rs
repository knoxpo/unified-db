//! Executable catalog publication, native graph/search, and isolated restore example.
use db_core::{Database, Result, Value};

fn main() -> Result<()> {
    let directory = tempfile::tempdir().map_err(|_| db_core::Error::StorageUnavailable)?;
    let database = Database::open(directory.path().join("database"), [42; 32])?;
    let session = database.admin_session("catalog");
    let mut transaction = database.begin(&session)?;
    for statement in [
        "CREATE JSON SCHEMA Attributes VERSION 1 AS '{\"type\":\"object\",\"required\":[\"gsm\"],\"properties\":{\"gsm\":{\"type\":\"integer\",\"minimum\":50,\"maximum\":600}},\"additionalProperties\":false}'",
        "CREATE TABLE suppliers (id TEXT PRIMARY KEY, name TEXT NOT NULL, verified BOOLEAN NOT NULL)",
        "CREATE TABLE products (id TEXT PRIMARY KEY, name TEXT NOT NULL, attributes JSON<Attributes@1> NOT NULL)",
        "CREATE EDGE TYPE supplies (id TEXT PRIMARY KEY, supplier TEXT NOT NULL, product TEXT NOT NULL) FROM suppliers(supplier) TO products(product)",
        "CREATE TABLE outbox (id TEXT PRIMARY KEY, product TEXT NOT NULL)",
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, value JSON NOT NULL) WITH (STORAGE = MEMORY_ONLY)",
        "CREATE INDEX product_gsm ON products (JSON_VALUE(attributes, '$.gsm' RETURNING INTEGER))",
        "CREATE FULLTEXT INDEX product_text ON products (name)",
        "INSERT INTO suppliers VALUES ('supplier-1', 'Cotton Supply', TRUE)",
        "CREATE FUNCTION check_gsm() RETURNS TRIGGER LANGUAGE CORE_SQL AS $$ BEGIN IF JSON_VALUE(NEW.attributes, '$.gsm') < 80 THEN RAISE 'validation'; END IF; RETURN NEW; END $$",
        "CREATE TRIGGER product_check BEFORE INSERT OR UPDATE ON products FOR EACH ROW ORDER 10 EXECUTE FUNCTION check_gsm()",
        "CREATE PROCEDURE publish_product(product_id TEXT, supplier_id TEXT, product_name TEXT, attrs JSON) LANGUAGE CORE_SQL AS $$ BEGIN INSERT INTO products VALUES (product_id, product_name, attrs); INSERT INTO supplies VALUES (product_id, supplier_id, product_id); INSERT INTO outbox VALUES (product_id, product_id); END $$",
    ] {
        db_sql::execute(&mut transaction, statement, &[])?;
    }
    transaction.commit("catalog-schema")?;
    let mut transaction = database.begin(&session)?;
    db_sql::execute(
        &mut transaction,
        "CALL publish_product($1,$2,$3,$4)",
        &[
            Value::Text("product-1".into()),
            Value::Text("supplier-1".into()),
            Value::Text("Cotton denim".into()),
            Value::Json(serde_json::json!({"gsm":180})),
        ],
    )?;
    assert_eq!(
        transaction
            .search("products", "product_text", "cotton", 20)?
            .hits
            .len(),
        1
    );
    transaction.commit("publication-1")?;
    let mut transient = database.begin(&session)?;
    db_sql::execute(
        &mut transient,
        "INSERT INTO sessions VALUES ($1,$2)",
        &[
            Value::Text("session-1".into()),
            Value::Json(serde_json::json!({"fixture":true})),
        ],
    )?;
    transient.commit("transient-session")?;
    let mut transaction = database.begin(&session)?;
    let result = db_sql::execute(
        &mut transaction,
        "SELECT p.id, p.name, s.name AS supplier FROM products p JOIN supplies e ON e.product = p.id JOIN suppliers s ON e.supplier = s.id WHERE s.verified = TRUE AND JSON_VALUE(p.attributes, '$.gsm' RETURNING INTEGER) >= 180 AND SEARCH_MATCH('products','product_text',p.id,$1) AND GRAPH_EXISTS('supplies',s.id,p.id,1)",
        &[Value::Text("cotton".into())],
    )?;
    assert_eq!(result.rows.len(), 1);
    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|_| db_core::Error::Validation("result encoding".into()))?
    );
    transaction.rollback()?;
    database.backup(&session, &directory.path().join("backup"))?;
    let restored = Database::open(directory.path().join("backup"), [42; 32])?;
    let mut transaction = restored.begin(&restored.admin_session("catalog"))?;
    assert_eq!(transaction.scan("products")?.rows.len(), 1);
    assert!(transaction.scan("sessions")?.rows.is_empty());
    println!("Publication, unified query, and isolated restore verified.");
    Ok(())
}
