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
    // The clock is the default: no counter is kept.
    let counter: bool = (client
        .query_one(
            "SELECT to_regclass('public._udb_outbox_counter') IS NOT NULL",
            &[],
        )
        .unwrap())
    .get(0);
    assert!(!counter);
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

/// The schema with its redis datasource named `cache` and versioned by a counter. A
/// library is the server's, not a database's, so each test names its own datasource.
fn counted(cache: &str) -> String {
    SCHEMA.replace("cache8", cache).replace(
        "provider \"redis\"\n",
        "provider \"redis\"\n  outbox \"counter\"\n",
    )
}

/// The Redis database `number` of `UDB_REDIS_URL`, which must be empty, and its URL.
fn redis_at(url: &str, number: u8) -> (Redis, String) {
    let (scheme, rest) = url.split_once("://").unwrap();
    let url = format!("{scheme}://{}/{number}", rest.split('/').next().unwrap());
    let mut redis = Redis::connect(&url).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(0),
        "database {number} of UDB_REDIS_URL must be empty: this test empties it"
    );
    (redis, url)
}

struct Dropped(Client, String, String);
impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = (self.0).batch_execute(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.1));
        if let Ok(mut redis) = Redis::connect(&self.2) {
            let _ = redis.command(&["FLUSHDB"]);
        }
    }
}

/// The versions waiting in the outbox, oldest first.
fn versions(client: &mut Client) -> Vec<i64> {
    let rows = client
        .query("SELECT v FROM public._udb_outbox ORDER BY v", &[])
        .unwrap();
    rows.iter().map(|r| r.get(0)).collect()
}

/// The server's timeline, as its control file has it: not the way the action reads it.
fn timeline(client: &mut Client) -> i64 {
    let row = client
        .query_one("SELECT timeline_id::int8 FROM pg_control_checkpoint()", &[])
        .unwrap();
    row.get(0)
}

const EPOCH: i64 = 1_000_000_000_000_000;

/// `outbox "counter"`: a queued write's version is the server's timeline and then a counter
/// kept in the database, so the order of the versions is the order the writes were made in,
/// whatever the clock says. Actions that write redis take turns, and one that fails takes
/// no number. Uses database 6 of the Redis server.
#[test]
fn a_counter_orders_queued_writes_as_they_were_made() {
    let (Ok(server), Ok(cache)) = (std::env::var("UDB_PG_URL"), std::env::var("UDB_REDIS_URL"))
    else {
        eprintln!("UDB_PG_URL and UDB_REDIS_URL are not both set: skipping the outbox test");
        return;
    };
    let (mut redis, cache) = redis_at(&cache, 6);
    let name = format!("udb_outbox_counter_{}", std::process::id());
    let mut admin = Client::connect(&server, NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let _undo = Dropped(admin, name.clone(), cache.clone());
    let config: Config = server.parse().unwrap();
    let mut client = config.clone().dbname(&name).connect(NoTls).unwrap();
    let at = format!("{}{name}", url_of(&server));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.udb");
    std::fs::write(&path, counted("cache6")).unwrap();
    let file = path.to_str().unwrap();
    let (code, text) = udb(&["push", file], &at, &cache);
    assert_eq!(code, Some(0), "{text}");
    client
        .batch_execute("INSERT INTO \"Customer\" (id, name) VALUES (1, 'Ann'), (2, 'Bo')")
        .unwrap();
    let base = timeline(&mut client) * EPOCH;

    // A failed action takes no number; the ones that commit count 1, 2, 3.
    assert!(client.batch_execute("SELECT public.see(404)").is_err());
    client
        .batch_execute("SELECT public.see(1); SELECT public.see(2); SELECT public.forget(2)")
        .unwrap();
    assert_eq!(versions(&mut client), [base + 1, base + 2, base + 3]);

    // An action that has queued a write holds the counter until it commits: another waits
    // for it, so the later version is the later commit.
    let mut other = config.clone().dbname(&name).connect(NoTls).unwrap();
    let mut held = client.transaction().unwrap();
    held.batch_execute("SELECT public.see(1)").unwrap();
    let waits = other
        .batch_execute("SET lock_timeout = '300ms'; SELECT public.see(2)")
        .unwrap_err();
    assert_eq!(waits.code().map(|c| c.code()), Some("55P03"), "{waits}");
    held.commit().unwrap();
    other.batch_execute("SELECT public.see(2)").unwrap();
    assert_eq!(
        versions(&mut client),
        [base + 1, base + 2, base + 3, base + 4, base + 5]
    );

    // The drain makes them; each row holds the version of its newest write.
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 5 writes"), "{text}");
    for (key, version) in [("seen:1", base + 4), ("seen:2", base + 5)] {
        let held = redis.command(&["HGET", key, "@v"]).unwrap();
        assert_eq!(held.text(), Some(version.to_string().as_str()), "{key}");
    }
}

/// The failover epoch. A standby is cut off from its primary, the primary goes on and its
/// writes reach Redis, and then the standby is promoted: its counter is behind what Redis
/// has seen, and its first write is made all the same, because the new primary's timeline
/// is the newer one.
///
/// Needs `UDB_PG_PROMOTE_URL`: a streaming standby of `UDB_PG_URL`'s server, and a
/// superuser on it. The test promotes it, so it is no standby afterwards: give it a
/// throwaway pair. Uses database 5 of the Redis server.
#[test]
fn a_write_after_a_failover_is_newer_than_every_write_before_it() {
    let (Ok(server), Ok(standby), Ok(cache)) = (
        std::env::var("UDB_PG_URL"),
        std::env::var("UDB_PG_PROMOTE_URL"),
        std::env::var("UDB_REDIS_URL"),
    ) else {
        eprintln!(
            "UDB_PG_URL, UDB_PG_PROMOTE_URL and UDB_REDIS_URL are not all set: skipping the failover test"
        );
        return;
    };
    let (mut redis, cache) = redis_at(&cache, 5);
    let name = format!("udb_outbox_failover_{}", std::process::id());
    let mut admin = Client::connect(&server, NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let _undo = Dropped(admin, name.clone(), cache.clone());
    let config: Config = server.parse().unwrap();
    let mut primary = config.clone().dbname(&name).connect(NoTls).unwrap();
    let at = format!("{}{name}", url_of(&server));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.udb");
    std::fs::write(&path, counted("cache5")).unwrap();
    let file = path.to_str().unwrap();
    let (code, text) = udb(&["push", file], &at, &cache);
    assert_eq!(code, Some(0), "{text}");
    let see = |client: &mut Client, name: &str| {
        let sql = format!(
            "INSERT INTO \"Customer\" (id, name) VALUES (1, '{name}') ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name; SELECT public.see(1)"
        );
        client.batch_execute(&sql).unwrap();
    };
    let held = |redis: &mut Redis| -> (String, i64) {
        let name = redis.command(&["HGET", "seen:1", "name"]).unwrap();
        let version = redis.command(&["HGET", "seen:1", "@v"]).unwrap();
        (
            name.text().unwrap().to_string(),
            version.text().unwrap().parse().unwrap(),
        )
    };
    let wait = |what: &str, done: &mut dyn FnMut() -> bool| {
        for _ in 0..200 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{what} did not happen in 20 seconds");
    };

    // One write, made, and replayed by the standby.
    see(&mut primary, "first");
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 1 writes"), "{text}");
    let old = timeline(&mut primary);
    assert_eq!(
        held(&mut redis),
        ("{\"Text\":\"first\"}".to_string(), old * EPOCH + 1)
    );
    let mut replica = Client::connect(&standby, NoTls).unwrap();
    let recovering: bool = (replica
        .query_one("SELECT pg_is_in_recovery()", &[])
        .unwrap())
    .get(0);
    assert!(recovering, "UDB_PG_PROMOTE_URL must name a standby");
    let reached: String = (primary
        .query_one("SELECT pg_current_wal_lsn()::text", &[])
        .unwrap())
    .get(0);
    wait("the standby replaying the first write", &mut || {
        let sql = format!("SELECT pg_last_wal_replay_lsn() >= '{reached}'::pg_lsn");
        replica.query_one(sql.as_str(), &[]).unwrap().get(0)
    });

    // The standby is cut off. The primary goes on: two more writes, both made in Redis.
    replica
        .batch_execute("ALTER SYSTEM SET primary_conninfo = ''")
        .unwrap();
    replica.batch_execute("SELECT pg_reload_conf()").unwrap();
    wait("the standby leaving its primary", &mut || {
        let row = replica
            .query_one("SELECT count(*) FROM pg_stat_wal_receiver", &[])
            .unwrap();
        row.get::<_, i64>(0) == 0
    });
    see(&mut primary, "second");
    see(&mut primary, "third");
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert!(code == Some(0) && text.contains("made 2 writes"), "{text}");
    assert_eq!(
        held(&mut redis),
        ("{\"Text\":\"third\"}".to_string(), old * EPOCH + 3)
    );

    // The failover: the standby becomes the primary. It never saw the last two writes, so
    // its counter stands at 1 and its next number, 2, is behind the 3 Redis holds.
    let promoted: bool = (replica
        .query_one("SELECT pg_promote(true, 60)", &[])
        .unwrap())
    .get(0);
    assert!(promoted);
    let mut promoted: Config = standby.parse().unwrap();
    let mut promoted = promoted.dbname(&name).connect(NoTls).unwrap();
    let new_at = format!("{}{name}", url_of(&standby));
    see(&mut promoted, "after the failover");
    let queued = versions(&mut promoted);
    let new = queued[0] / EPOCH;
    assert_eq!((queued.len(), queued[0] % EPOCH), (1, 2), "{queued:?}");
    assert!(
        new > old,
        "the timeline grew with the promotion: {new} {old}"
    );
    // The counter alone would have lost: 2 is older than 3. The epoch makes it newer.
    let (code, text) = udb(&["outbox", "drain", file], &new_at, &cache);
    assert!(code == Some(0) && text.contains("made 1 writes"), "{text}");
    assert_eq!(
        held(&mut redis),
        (
            "{\"Text\":\"after the failover\"}".to_string(),
            new * EPOCH + 2
        )
    );
    // A write of the old primary that arrives late changes nothing.
    see(&mut primary, "late, from the old primary");
    let (code, text) = udb(&["outbox", "drain", file], &at, &cache);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(held(&mut redis).0, "{\"Text\":\"after the failover\"}");
}
