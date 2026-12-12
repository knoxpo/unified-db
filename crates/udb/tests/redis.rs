//! Runs against a real Redis 7+ server named by `UDB_REDIS_URL`. The first test writes and
//! removes one key of its own; the push test uses database 13, which must be empty.
use udb::redis::{Redis, Reply};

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

    let sample = udb::stats::redis(&mut redis).unwrap();
    assert!(!sample.version.is_empty() && sample.connected_clients >= 1);
    assert!(sample.used_memory_bytes > 0 && sample.total_commands >= 5);
    assert!(Redis::connect("redis://127.0.0.1:1").is_err());
}

/// Runs `udb` with `T_CACHE_URL` set; gives the exit code and everything it printed.
fn udb(args: &[&str], url: &str) -> (Option<i32>, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_udb"))
        .env_remove("DATABASE_URL")
        .env("T_CACHE_URL", url)
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    (output.status.code(), text)
}

/// A push to redis checks the server, records the models, plans nothing the second time,
/// and removes a dropped model's keys only when told to twice. It runs in database 13 of
/// the server, which must be empty, and empties it again.
#[test]
fn a_push_records_the_models_and_removes_keys_only_when_told() {
    let Ok(url) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("UDB_REDIS_URL is not set: skipping the Redis push test");
        return;
    };
    // The same server, database 13: whatever path the URL has is replaced.
    let (scheme, rest) = url.split_once("://").unwrap();
    let url = format!("{scheme}://{}/13", rest.split('/').next().unwrap());
    let mut redis = Redis::connect(&url).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(0),
        "database 13 of UDB_REDIS_URL must be empty: this test empties it"
    );
    struct Empty(String);
    impl Drop for Empty {
        fn drop(&mut self) {
            if let Ok(mut redis) = Redis::connect(&self.0) {
                let _ = redis.command(&["FLUSHDB"]);
            }
        }
    }
    let _empty = Empty(url.clone());
    let info = redis.command(&["INFO", "server"]).unwrap();
    let major: u32 = (info.text().unwrap().lines())
        .find_map(|line| line.strip_prefix("redis_version:"))
        .and_then(|v| v.split('.').next()?.parse().ok())
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("schema.udb");
    let file = file.to_str().unwrap();
    let write = |version: u32, models: &str| {
        let text = format!(
            "datasource cache13 {{\n  provider \"redis\"\n  version \"{version}\"\n  url env(\"T_CACHE_URL\")\n}}\n\n{models}"
        );
        std::fs::write(file, text).unwrap();
    };
    let session = "model Session {\n  token Text @id\n  customerId Int\n  @@map(\"session\")\n  @@ttl(60)\n}\n";
    let counter = "model Counter {\n  id Int @id\n  hits Int\n}\n";
    let length = |redis: &mut Redis| redis.command(&["LLEN", "udb:history"]).unwrap();

    // `diff` says what a push would do and writes nothing.
    write(major, &format!("{session}{counter}"));
    let (code, text) = udb(&["diff", file], &url);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("record 2 models in udb:meta, format 1"),
        "{text}"
    );
    assert_eq!(redis.command(&["DBSIZE"]).unwrap(), Reply::Int(0));

    let (code, text) = udb(&["push", file], &url);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("applied 2 steps"), "{text}");
    let format = redis.command(&["HGET", "udb:meta", "format"]).unwrap();
    assert_eq!(format.text(), Some("1"));
    assert_eq!(length(&mut redis), Reply::Int(1));
    // The same file again plans nothing and records nothing.
    let (code, text) = udb(&["push", file], &url);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("already up to date"), "{text}");
    assert_eq!(length(&mut redis), Reply::Int(1));

    // Rows of both models, then the file drops one model.
    for key in ["Counter:1", "Counter:2", "session:a"] {
        redis.command(&["HSET", key, "n", "1"]).unwrap();
    }
    write(major, session);
    let kept = |redis: &mut Redis| {
        redis
            .command(&["EXISTS", "Counter:1", "Counter:2", "session:a"])
            .unwrap()
    };
    let (code, text) = udb(&["push", file], &url);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("its keys `Counter:*` are kept"), "{text}");
    assert_eq!(kept(&mut redis), Reply::Int(3));
    let (code, text) = udb(&["push", file, "--prune"], &url);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("this push can lose data"), "{text}");
    assert_eq!(
        kept(&mut redis),
        Reply::Int(3),
        "a refused push removes nothing"
    );
    let (code, text) = udb(&["push", file, "--prune", "--accept-data-loss"], &url);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("removed 2 keys"), "{text}");
    // The other model's row and what udb records are not touched by the removal.
    assert_eq!(kept(&mut redis), Reply::Int(1));
    // Three entries: the first push, the library without `Counter`, and the removal.
    assert_eq!(length(&mut redis), Reply::Int(3));
    let last = redis.command(&["LINDEX", "udb:history", "-1"]).unwrap();
    let last = last.text().unwrap();
    assert!(last.contains("remove keys Counter:*") && last.contains("model Session"));
    assert!(!last.contains("://"), "no address is recorded");

    // A server of a version the datasource does not list is refused before anything.
    write(if major == 7 { 8 } else { 7 }, session);
    let (code, text) = udb(&["push", file], &url);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains(&format!(
            "the server is Redis {major}; the schema's datasource `cache13` is for version"
        )),
        "{text}"
    );
    // Rows in a format this udb does not write are refused, not rewritten.
    write(major, session);
    redis.command(&["HSET", "udb:meta", "format", "2"]).unwrap();
    let (code, text) = udb(&["push", file], &url);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("the server's rows are in format 2"), "{text}");
    assert_eq!(length(&mut redis), Reply::Int(3));
}

/// What `udb:meta` holds is the server's text. A recorded prefix that no model could have
/// is refused, so a pattern in it never reaches `SCAN` and a prune removes nothing.
#[test]
fn a_recorded_prefix_that_is_a_pattern_removes_nothing() {
    let Ok(url) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("UDB_REDIS_URL is not set: skipping the Redis record test");
        return;
    };
    let (scheme, rest) = url.split_once("://").unwrap();
    let url = format!("{scheme}://{}/12", rest.split('/').next().unwrap());
    let mut redis = Redis::connect(&url).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(0),
        "database 12 of UDB_REDIS_URL must be empty: this test empties it"
    );
    redis.command(&["HSET", "other:1", "n", "1"]).unwrap();
    redis
        .command(&[
            "HSET",
            "udb:meta",
            "format",
            "1",
            "models",
            "{\"*\":{\"name\":\"X\"}}",
        ])
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("schema.udb");
    std::fs::write(
        &file,
        "datasource cache12 {\n  provider \"redis\"\n  url env(\"T_CACHE_URL\")\n}\n\nmodel A {\n  id Int @id\n}\n",
    )
    .unwrap();
    let args = [
        "push",
        file.to_str().unwrap(),
        "--prune",
        "--accept-data-loss",
    ];
    let (code, text) = udb(&args, &url);
    let left = redis.command(&["EXISTS", "other:1", "udb:meta"]).unwrap();
    redis.command(&["FLUSHDB"]).unwrap();
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("records a key prefix that is not a model's"),
        "{text}"
    );
    assert_eq!(left, Reply::Int(2));
}

/// A push loads the datasource's function library, and what it changes about a model that
/// already has rows is carried to them: a new unique value or index is built from the rows,
/// `@@was` and `@was` rename keys and fields, and nothing reads a half-built index. It runs
/// in database 11 of the server, which must be empty, and empties it again.
#[test]
fn a_push_loads_the_library_and_carries_indexes_and_renames_to_the_rows() {
    let Ok(url) = std::env::var("UDB_REDIS_URL") else {
        eprintln!("UDB_REDIS_URL is not set: skipping the Redis library test");
        return;
    };
    let (scheme, rest) = url.split_once("://").unwrap();
    let url = format!("{scheme}://{}/11", rest.split('/').next().unwrap());
    let mut redis = Redis::connect(&url).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        Reply::Int(0),
        "database 11 of UDB_REDIS_URL must be empty: this test empties it"
    );
    struct Empty(String);
    impl Drop for Empty {
        fn drop(&mut self) {
            if let Ok(mut redis) = Redis::connect(&self.0) {
                let _ = redis.command(&["FLUSHDB"]);
            }
        }
    }
    let _empty = Empty(url.clone());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema.udb");
    let file = path.to_str().unwrap();
    let push = |model: &str| {
        let text = format!(
            "datasource cache11 {{\n  provider \"redis\"\n  url env(\"T_CACHE_URL\")\n}}\n\n{model}"
        );
        std::fs::write(file, text).unwrap();
        udb(&["push", file], &url)
    };
    let call = |redis: &mut Redis, op: &str, args: &[&str]| {
        let name = format!("udb_cache11_{op}");
        let mut command = vec!["FCALL", name.as_str(), "0", "Item"];
        command.extend(args);
        redis.command(&command)
    };
    let (code, text) =
        push("model Item {\n  id Int @id\n  sku Text\n  owner Int\n\n  @@map(\"item\")\n}\n");
    assert_eq!(code, Some(0), "{text}");
    let row = |id: &str, sku: &str| {
        let (id, sku) = (
            format!("{{\"Int\":{id}}}"),
            format!("{{\"Text\":\"{sku}\"}}"),
        );
        vec![
            "{\"f\":[\"id\",\"sku\",\"owner\"]}".to_string(),
            id,
            sku,
            "{\"Int\":1}".to_string(),
        ]
    };
    for (id, sku) in [("1", "a"), ("2", "b")] {
        let args = row(id, sku);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        call(&mut redis, "set", &args).unwrap();
    }
    let by = |field: &str| format!("{{\"w\":[[\"{field}\",\"==\"]]}}");
    // No index orders `owner` yet: the query is refused, not answered by walking the rows.
    let refused = call(&mut redis, "find", &[&by("owner"), "{\"Int\":1}"]).unwrap_err();
    assert!(
        refused.contains("UDB:Invalid Item: no key, unique value or index"),
        "{refused}"
    );

    // A unique value and an index added to a model with rows are built from them.
    let indexed = "model Item {\n  id Int @id\n  sku Text @unique\n  owner Int\n\n  @@map(\"item\")\n  @@index([owner])\n}\n";
    let (code, text) = push(indexed);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("applied 3 steps"), "{text}");
    let found = call(&mut redis, "find", &[&by("owner"), "{\"Int\":1}"]).unwrap();
    assert_eq!(found.items().len(), 2);
    let args = row("3", "a");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let taken = call(&mut redis, "create", &args).unwrap_err();
    assert!(taken.contains("UDB:Conflict Item: sku is taken"), "{taken}");
    let (code, text) = push(indexed);
    assert!(
        code == Some(0) && text.contains("already up to date"),
        "{text}"
    );

    // `@@was` moves the rows to the new prefix and `@was` renames the field in each.
    let renamed = "model Item {\n  id Int @id\n  sku Text @unique\n  holder Int @was(\"owner\")\n\n  @@map(\"thing\")\n  @@was(\"item\")\n  @@index([holder])\n}\n";
    let (code, text) = push(renamed);
    assert_eq!(code, Some(0), "{text}");
    let found = call(&mut redis, "find", &[&by("holder"), "{\"Int\":1}"]).unwrap();
    assert_eq!(found.items().len(), 2);
    assert_eq!(
        redis.command(&["EXISTS", "thing:1", "thing:2"]).unwrap(),
        Reply::Int(2)
    );
    let old = redis.command(&["KEYS", "item*"]).unwrap();
    assert!(old.items().is_empty(), "{old:?}");
    assert_eq!(
        redis.command(&["HEXISTS", "thing:1", "owner"]).unwrap(),
        Reply::Int(0)
    );
    let history = redis
        .command(&["LRANGE", "udb:history", "-1", "-1"])
        .unwrap();
    let last = history.items()[0].text().unwrap();
    assert!(
        last.contains("rename keys item:* to thing:*")
            && last.contains("rename field Item.owner to holder")
            && last.contains("rebuild the unique values and indexes of Item"),
        "{last}"
    );

    // A unique value two rows share cannot be built. Until a push completes, the library
    // answers nothing rather than read an index that is half there.
    let (code, text) = push(&renamed.replace("holder Int @was(\"owner\")", "holder Int @unique"));
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("UDB:Conflict Item: holder is taken"),
        "{text}"
    );
    let busy = call(&mut redis, "get", &["{}", "{\"Int\":1}"]).unwrap_err();
    assert!(busy.contains("UDB:Busy"), "{busy}");
    // The file as it was pushes again and rebuilds what the stopped push took down.
    let (code, text) = push(renamed);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("applied"), "{text}");
    let found = call(&mut redis, "find", &[&by("holder"), "{\"Int\":1}"]).unwrap();
    assert_eq!(found.items().len(), 2);
}
