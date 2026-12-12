//! The outbox end to end: an action queues its redis writes in PostgreSQL, `udb outbox`
//! shows them and makes them. Needs `UDB_PG_URL`, whose user may create databases, and
//! `UDB_REDIS_URL`; it uses database 8 of the Redis server, which must be empty.
use postgres::{Client, Config, NoTls};
use udb::redis::{Redis, Reply};

/// Runs `udb` with the two URLs the schema names; gives the exit code and what it printed.
fn udb(args: &[&str], pg: &str, redis: &str) -> (Option<i32>, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_udb"))
        .env_remove("DATABASE_URL")
        .env("T_MAIN_URL", pg)
        .env("T_CACHE_URL", redis)
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    (output.status.code(), text)
}

const SCHEMA: &str = "datasource main {\n  provider \"postgresql\"\n  url env(\"T_MAIN_URL\")\n}\n\ndatasource cache8 {\n  provider \"redis\"\n  url env(\"T_CACHE_URL\")\n}\n\nmodel Customer in main {\n  id Int @id\n  name Text\n}\n\nmodel Seen in cache8 {\n  id Int @id\n  name Text @unique\n\n  @@map(\"seen\")\n}\n\naction see(id: Int) {\n  let c = one(Customer where Customer.id == id)\n  if (c == null) {\n    raise \"no such customer\"\n  }\n  set Seen { id: c.id, name: c.name }\n}\n\naction forget(id: Int) {\n  delete Seen where id == id\n}\n";

#[test]
fn queued_writes_wait_in_postgres_until_a_drain_makes_them() {
    let (Ok(server), Ok(cache)) = (std::env::var("UDB_PG_URL"), std::env::var("UDB_REDIS_URL"))
    else {
        eprintln!("UDB_PG_URL and UDB_REDIS_URL are not both set: skipping the outbox test");
        return;
    };
    let (scheme, rest) = cache.split_once("://").unwrap();
    let cache = format!("{scheme}://{}/8", rest.split('/').next().unwrap());
    let mut redis = Redis::connect(&cache).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(0),
        "database 8 of UDB_REDIS_URL must be empty: this test empties it"
    );
    let name = format!("udb_outbox_{}", std::process::id());
    let mut admin = Client::connect(&server, NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    struct Undo(Client, String, String);
    impl Drop for Undo {
        fn drop(&mut self) {
            let _ =
                (self.0).batch_execute(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.1));
            if let Ok(mut redis) = Redis::connect(&self.2) {
                let _ = redis.command(&["FLUSHDB"]);
            }
        }
    }
    let _undo = Undo(admin, name.clone(), cache.clone());
    let config: Config = server.parse().unwrap();
    let mut client = config.clone().dbname(&name).connect(NoTls).unwrap();
    // The same server and credentials, the test's own database.
    let mut at = url_of(&server);
    at.push_str(&name);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.udb");
    std::fs::write(&path, SCHEMA).unwrap();
    let file = path.to_str().unwrap();

    let (code, text) = udb(&["push", file], &at, &cache);
    assert_eq!(code, Some(0), "{text}");
    client
        .batch_execute(
            "INSERT INTO \"Customer\" (id, name) VALUES (1, 'Ann'), (2, 'Bo'), (3, 'Ann')",
        )
        .unwrap();
    let queued = |client: &mut Client| -> i64 {
        (client
            .query_one("SELECT count(*) FROM public._udb_outbox", &[])
            .unwrap())
        .get(0)
    };
    // An action that raises queues nothing; one that commits queues its writes with it.
    assert!(client.batch_execute("SELECT public.see(404)").is_err());
    assert_eq!(queued(&mut client), 0);
    client
        .batch_execute("SELECT public.see(1); SELECT public.see(2); SELECT public.forget(2)")
        .unwrap();
    assert_eq!(queued(&mut client), 3);
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(2),
        "only what the push recorded"
    );
    let (code, text) = udb(&["outbox", "status", file], &at, &cache);
    assert!(code == Some(0) && text.contains("3 writes wait"), "{text}");

    // A Redis that cannot be reached: nothing is made and nothing is lost.
    let (code, text) = udb(&["outbox", "drain", file], &at, "redis://127.0.0.1:1");
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("3 could not be made and stay queued"),
        "{text}"
    );
    assert_eq!(queued(&mut client), 3);

    // The drain makes them in order: the row set, the other set and then removed.
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 3 writes"), "{text}");
    assert_eq!(queued(&mut client), 0);
    assert_eq!(
        redis.command(&["EXISTS", "seen:1", "seen:2"]).unwrap(),
        Reply::Int(1)
    );
    let name_of = redis.command(&["HGET", "seen:1", "name"]).unwrap();
    assert_eq!(name_of.text(), Some("{\"Text\":\"Ann\"}"));
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 0 writes"), "{text}");

    // A write the library refuses (another row holds the unique name) is recorded with its
    // reason and stays queued. It does not hold back the write behind it: the order
    // between rows does not matter, so one bad write cannot block, say, a delete.
    client
        .batch_execute("SELECT public.see(3); SELECT public.see(2)")
        .unwrap();
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("UDB:Conflict Seen: name is taken"), "{text}");
    assert!(text.contains("made 1 writes"), "{text}");
    assert_eq!(queued(&mut client), 1);
    assert_eq!(redis.command(&["EXISTS", "seen:2"]).unwrap(), Reply::Int(1));
    let (code, text) = udb(&["outbox", "status", file], &at, &cache);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("1 writes wait") && text.contains("failed 1 times: Seen: "),
        "{text}"
    );
    assert!(!text.contains("://"), "no address is printed: {text}");

    // A newer write of the same row, once made, takes the older one that is still queued
    // out of the outbox: it could never be made, and must not wait to bring the row back.
    client.batch_execute("SELECT public.forget(3)").unwrap();
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert_eq!(
        code,
        Some(1),
        "the older set is tried once more and refused: {text}"
    );
    assert_eq!(queued(&mut client), 0, "{text}");
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 0 writes"), "{text}");
}

/// `url` up to and including the `/` before its database name.
fn url_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    format!("{scheme}://{}/", rest.split('/').next().unwrap())
}
