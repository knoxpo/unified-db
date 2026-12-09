//! Runs against a real Redis 7+ server named by `UDB_REDIS_URL`. It writes and removes one
//! key of its own and touches nothing else.
use udb_pg::redis::{Redis, Reply};

#[test]
fn commands_round_trip_and_info_reads_as_a_sample() {
    let Ok(url) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("UDB_REDIS_URL is not set: skipping the Redis test");
        return;
    };
    let mut redis = Redis::connect(&url).unwrap();
    let key = format!("udb_test:{}", std::process::id());
    assert_eq!(
        redis
            .command(&["HSET", &key, "name", "a b", "n", "7"])
            .unwrap(),
        Reply::Int(2)
    );
    let hash = redis.command(&["HGETALL", &key]).unwrap();
    let texts: Vec<&str> = hash.items().iter().filter_map(Reply::text).collect();
    assert_eq!(texts, ["name", "a b", "n", "7"]);
    assert_eq!(
        redis.command(&["GET", "udb_test:absent"]).unwrap(),
        Reply::Nil
    );
    // An error reply is an error, and the connection stays usable after it.
    let wrong = redis.command(&["INCR", &key]).unwrap_err();
    assert!(wrong.contains("WRONGTYPE"), "{wrong}");
    assert_eq!(redis.command(&["DEL", &key]).unwrap(), Reply::Int(1));

    let sample = udb_pg::stats::redis(&mut redis).unwrap();
    assert!(!sample.version.is_empty() && sample.connected_clients >= 1);
    assert!(sample.used_memory_bytes > 0 && sample.total_commands >= 5);
    assert!(Redis::connect("redis://127.0.0.1:1").is_err());
}
