//! The Studio's session against real servers: `UDB_PG_URL` (PostgreSQL 17+) and
//! `UDB_REDIS_URL`. It only reads, except for one Redis key of its own that it removes.
use serde_json::{Value, json};
use udb_pg::studio::Session;

fn session(directory: &tempfile::TempDir) -> Session {
    let file = directory.path().join("schema.udb");
    std::fs::write(
        &file,
        "datasource main {\n  provider \"postgresql\"\n  url env(\"UDB_PG_URL\")\n}\n\
         datasource cache {\n  provider \"redis\"\n  url env(\"UDB_REDIS_URL\")\n}\n\
         model Thing in main {\n  id Int @id\n}\n\
         model Entry in cache {\n  id Text @id\n  n Int\n  @@map(\"udb_studio_test\")\n}\n",
    )
    .unwrap();
    Session::open(file.to_str().unwrap()).unwrap()
}

#[test]
fn postgres_is_listed_queried_and_measured() {
    if std::env::var("UDB_PG_URL").is_err() {
        eprintln!("UDB_PG_URL is not set: skipping the Studio PostgreSQL test");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut session = session(&directory);
    let ask = |session: &mut Session, request: Value| session.answer(&request);
    let catalog = ask(
        &mut session,
        json!({"action": "catalog", "datasource": "main"}),
    );
    assert_eq!(catalog["ok"], true, "{catalog}");
    assert!(catalog["tables"].is_array());
    let rows = ask(
        &mut session,
        json!({"action": "query", "datasource": "main", "query": "SELECT 1 AS one, NULL AS nothing, 'a''b' AS text; SELECT 2 AS two"}),
    );
    // The last statement's result is the one shown.
    assert_eq!(
        (&rows["columns"], &rows["rows"]),
        (&json!(["two"]), &json!([["2"]])),
        "{rows}"
    );
    let many = ask(
        &mut session,
        json!({"action": "query", "datasource": "main", "query": "SELECT g FROM generate_series(1, 5001) g"}),
    );
    assert_eq!(
        (many["rows"].as_array().unwrap().len(), &many["truncated"]),
        (5000, &json!(true))
    );
    let wrong = ask(
        &mut session,
        json!({"action": "query", "datasource": "main", "query": "SELEC 1"}),
    );
    assert_eq!(wrong["ok"], false);
    assert!(
        wrong["error"].as_str().unwrap().starts_with("PostgreSQL: "),
        "{wrong}"
    );
    // A table the catalog does not hold cannot be named, whatever it is called.
    let absent = ask(
        &mut session,
        json!({"action": "browse", "datasource": "main", "table": "pg_catalog.pg_authid", "page": 0, "page_size": 25}),
    );
    assert!(
        absent["error"].as_str().unwrap().contains("no table"),
        "{absent}"
    );
    let stats = ask(
        &mut session,
        json!({"action": "stats", "datasource": "main"}),
    );
    assert_eq!(stats["stats"]["provider"], "postgresql", "{stats}");
}

#[test]
fn redis_models_are_browsed_by_prefix_and_commands_run() {
    if std::env::var("UDB_REDIS_URL").is_err() {
        eprintln!("UDB_REDIS_URL is not set: skipping the Studio Redis test");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut session = session(&directory);
    let mut ask = |request: Value| session.answer(&request);
    let query = |text: &str| json!({"action": "query", "datasource": "cache", "query": text});
    let key = format!("udb_studio_test:{}", std::process::id());
    let set = ask(query(&format!(
        "HSET {key} id '{{\"Text\":\"a b\"}}' n '{{\"Int\":7}}'"
    )));
    assert_eq!(set["rows"], json!([["2"]]), "{set}");
    let page = ask(
        json!({"action": "browse", "datasource": "cache", "table": "udb_studio_test", "page": 0, "page_size": 25}),
    );
    assert_eq!(page["columns"], json!(["key", "ttl", "id", "n"]), "{page}");
    let id = std::process::id().to_string();
    let row = page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row[0] == id.as_str())
        .expect("the key written above is on the page");
    assert_eq!(row, &json!([id, null, "{\"Text\":\"a b\"}", "{\"Int\":7}"]));
    // An error reply is reported, and the session answers the next command.
    assert_eq!(ask(query(&format!("INCR {key}")))["ok"], false);
    assert_eq!(ask(query(&format!("DEL {key}")))["rows"], json!([["1"]]));
    assert_eq!(
        ask(json!({"action": "stats", "datasource": "cache"}))["stats"]["provider"],
        "redis"
    );
    assert!(ask(json!({"action": "browse", "datasource": "cache", "table": "other", "page": 0, "page_size": 25}))["error"]
        .as_str()
        .unwrap()
        .contains("no model stored as `other`"));
}
