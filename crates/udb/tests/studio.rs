//! The Studio's session against real servers: `UDB_PG_URL` (PostgreSQL 17+) and
//! `UDB_REDIS_URL`. It changes only tables and keys of its own, which it removes.
use serde_json::{Value, json};
use udb::studio::Session;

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

#[test]
fn records_are_changed_one_row_at_a_time_and_followed_along_foreign_keys() {
    if std::env::var("UDB_PG_URL").is_err() {
        eprintln!("UDB_PG_URL is not set: skipping the Studio record test");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut session = session(&directory);
    let mut ask = |mut request: Value| {
        request["datasource"] = json!("main");
        session.answer(&request)
    };
    let (author, post) = (
        format!("udb_st_author_{}", std::process::id()),
        format!("udb_st_post_{}", std::process::id()),
    );
    let _ = ask(
        json!({"action": "query", "query": "DROP TYPE IF EXISTS udb_st_mood; CREATE TYPE udb_st_mood AS ENUM ('calm', 'loud'); CREATE TABLE IF NOT EXISTS _udb_st_probe (id int)"}),
    );
    let catalog = ask(json!({"action": "catalog"}));
    assert!(
        catalog["enums"]
            .as_array()
            .unwrap()
            .contains(&json!({"name": "udb_st_mood", "values": ["calm", "loud"]})),
        "{catalog}"
    );
    // udb's own tables are marked, so the diagram and the graph can leave them out.
    let system: Vec<&str> = catalog["tables"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["system"] == true)
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(
        system.contains(&"_udb_st_probe") && system.iter().all(|n| n.starts_with("_udb_")),
        "{system:?}"
    );
    ask(json!({"action": "query", "query": "DROP TABLE _udb_st_probe; DROP TYPE udb_st_mood"}));
    let made = ask(json!({"action": "query", "query": format!(
        "CREATE TABLE {author} (id int PRIMARY KEY, name text NOT NULL, extra jsonb, born date);
         CREATE TABLE {post} (id int PRIMARY KEY, author int REFERENCES {author}, title text)"
    )}));
    assert_eq!(made["ok"], true, "{made}");
    let insert =
        |table: &str, values: Value| json!({"action": "insert", "table": table, "values": values});
    for request in [
        insert(
            &author,
            json!({"id": "1", "name": "O'Neil; DROP TABLE x", "extra": "{\"a\": [1, 2]}", "born": "2001-02-03"}),
        ),
        insert(&author, json!({"id": "2", "name": "Ada", "extra": null})),
        insert(&post, json!({"id": "10", "author": "1", "title": "first"})),
        insert(&post, json!({"id": "11", "author": "1", "title": "second"})),
        insert(
            &post,
            json!({"id": "12", "author": null, "title": "orphan"}),
        ),
    ] {
        let reply = ask(request.clone());
        assert_eq!(reply["affected"], 1, "{request} {reply}");
    }
    let page = |ask: &mut dyn FnMut(Value) -> Value, table: &str| {
        ask(json!({"action": "browse", "table": table, "page": 0, "page_size": 25}))["rows"].clone()
    };
    assert_eq!(
        page(&mut ask, &author),
        json!([
            ["1", "O'Neil; DROP TABLE x", "{\"a\": [1, 2]}", "2001-02-03"],
            ["2", "Ada", null, null]
        ])
    );
    // Only the named columns change, on only the row with that key.
    let updated = ask(
        json!({"action": "update", "table": author, "key": {"id": "2"}, "values": {"name": "Ada L", "born": "1815-12-10"}}),
    );
    assert_eq!(updated["affected"], 1, "{updated}");
    assert_eq!(
        page(&mut ask, &author)[1],
        json!(["2", "Ada L", null, "1815-12-10"])
    );
    for (request, says) in [
        (
            json!({"action": "update", "table": author, "key": {"id": "99"}, "values": {"name": "x"}}),
            "matched 0 rows",
        ),
        (
            json!({"action": "update", "table": author, "key": {"id": "1"}, "values": {"born": "soon"}}),
            "PostgreSQL: ",
        ),
        (
            json!({"action": "update", "table": author, "key": {"id": "1"}, "values": {"extra": "{not json"}}),
            "is not JSON",
        ),
        (
            json!({"action": "insert", "table": author, "values": {"id": "1", "name": "again"}}),
            "PostgreSQL: ",
        ),
        (
            json!({"action": "delete", "table": author, "key": {"id": "1"}}),
            "PostgreSQL: ",
        ),
        (
            json!({"action": "delete", "table": "pg_catalog.pg_class", "key": {"oid": "1"}}),
            "no table",
        ),
    ] {
        let reply = ask(request.clone());
        assert!(
            reply["error"].as_str().is_some_and(|e| e.contains(says)),
            "{request} {reply}"
        );
    }
    assert_eq!(page(&mut ask, &author).as_array().unwrap().len(), 2);

    let graph = ask(json!({"action": "graph", "table": author, "key": {"id": "1"}, "hops": 1}));
    let names = |graph: &Value, of: &str| -> Vec<String> {
        graph[of]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| match of {
                "nodes" => format!(
                    "{}{}",
                    n["table"]
                        .as_str()
                        .unwrap()
                        .replace(&std::process::id().to_string(), ""),
                    n["key"]
                ),
                _ => format!("{}>{}", n["from"], n["to"]),
            })
            .collect()
    };
    assert_eq!(
        names(&graph, "nodes"),
        ["udb_st_author_[1]", "udb_st_post_[10]", "udb_st_post_[11]"],
        "{graph}"
    );
    assert_eq!(names(&graph, "edges"), ["[10]>[1]", "[11]>[1]"]);
    assert_eq!(graph["nodes"][0]["row"]["name"], "O'Neil; DROP TABLE x");
    // From a post two steps out: its author, then the author's other post, each edge once.
    let wider = ask(json!({"action": "graph", "table": post, "key": {"id": "10"}, "hops": 2}));
    assert_eq!(
        names(&wider, "nodes"),
        ["udb_st_post_[10]", "udb_st_author_[1]", "udb_st_post_[11]"],
        "{wider}"
    );
    assert_eq!(names(&wider, "edges"), ["[10]>[1]", "[11]>[1]"]);
    let outbound = ask(
        json!({"action": "graph", "table": post, "key": {"id": "10"}, "hops": 3, "inbound": false}),
    );
    assert_eq!(outbound["nodes"].as_array().unwrap().len(), 2, "{outbound}");
    // Without a start key the table's first rows start it; the orphan has no edge.
    let all = ask(json!({"action": "graph", "table": post, "hops": 1}));
    assert_eq!(all["nodes"].as_array().unwrap().len(), 4, "{all}");
    assert_eq!(all["edges"].as_array().unwrap().len(), 2);
    // One statement reads a whole graph, and the preview runs as shown: the start key is
    // written into it, quoted.
    for reply in [&graph, &wider, &outbound, &all] {
        let statements = reply["statements"].as_array().unwrap();
        assert_eq!(statements.len(), 1, "{reply}");
        let statement = statements[0].as_str().unwrap();
        assert!(
            statement.starts_with("WITH RECURSIVE walk(") && !statement.contains("$1"),
            "{statement}"
        );
        let again = ask(json!({"action": "query", "query": statement}));
        assert_eq!(again["ok"], true, "{again}");
    }
    let quoted =
        ask(json!({"action": "graph", "table": author, "key": {"id": "1' OR '1'='1"}, "hops": 1}));
    assert!(
        quoted["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("PostgreSQL: ")),
        "{quoted}"
    );

    // Several keys go together or not at all: one unknown key keeps every row.
    let none =
        ask(json!({"action": "delete", "table": post, "keys": [{"id": "12"}, {"id": "99"}]}));
    assert!(
        none["error"]
            .as_str()
            .is_some_and(|e| e.contains("matched 0 rows")),
        "{none}"
    );
    assert_eq!(page(&mut ask, &post).as_array().unwrap().len(), 3);
    let deleted =
        ask(json!({"action": "delete", "table": post, "keys": [{"id": "12"}, {"id": "11"}]}));
    assert_eq!(deleted["affected"], 2, "{deleted}");
    assert_eq!(page(&mut ask, &post).as_array().unwrap().len(), 1);
    let dropped = ask(json!({"action": "query", "query": format!("DROP TABLE {post}, {author}")}));
    assert_eq!(dropped["ok"], true, "{dropped}");
}

#[test]
fn a_redis_record_is_made_changed_and_removed_under_its_model_prefix() {
    if std::env::var("UDB_REDIS_URL").is_err() {
        eprintln!("UDB_REDIS_URL is not set: skipping the Studio Redis record test");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let mut session = session(&directory);
    let mut ask = |mut request: Value| {
        request["datasource"] = json!("cache");
        request["table"] = json!("udb_studio_test");
        session.answer(&request)
    };
    let id = format!("record-{}", std::process::id());
    let made = ask(json!({"action": "insert", "key": {"key": id}, "values": {"n": "1"}}));
    assert_eq!(made["affected"], 1, "{made}");
    for (request, says) in [
        (
            json!({"action": "insert", "key": {"key": id}, "values": {"n": "2"}}),
            "already exists",
        ),
        (
            json!({"action": "update", "key": {"key": id}, "values": {"other": "2"}}),
            "no field",
        ),
        (
            json!({"action": "update", "key": {"key": "absent"}, "values": {"n": "2"}}),
            "is gone",
        ),
        (json!({"action": "delete", "key": {}}), "needs its key"),
    ] {
        let reply = ask(request.clone());
        assert!(
            reply["error"].as_str().is_some_and(|e| e.contains(says)),
            "{request} {reply}"
        );
    }
    ask(json!({"action": "update", "key": {"key": id}, "values": {"n": "5", "id": "x"}}));
    ask(json!({"action": "update", "key": {"key": id}, "values": {"id": null}}));
    let stored = ask(json!({"action": "query", "query": format!("HGETALL udb_studio_test:{id}")}));
    assert_eq!(stored["rows"], json!([["1", "n"], ["2", "5"]]), "{stored}");
    assert_eq!(
        ask(json!({"action": "delete", "key": {"key": id}}))["affected"],
        1
    );
    let gone = ask(json!({"action": "query", "query": format!("EXISTS udb_studio_test:{id}")}));
    assert_eq!(gone["rows"], json!([["0"]]), "{gone}");
}
