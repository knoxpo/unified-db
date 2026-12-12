//! Both engines behind `dyn Backend`: a command asks the same two things of either server
//! and gets each engine's own answer. Needs `UDB_PG_URL` and `UDB_REDIS_URL`; only reads.
use udb::backend::{self, Backend};
use udb::stats::Sample;
use udb_schema::Provider;

#[test]
fn either_server_is_checked_and_read_through_the_one_interface() {
    let (Ok(pg), Ok(redis)) = (std::env::var("UDB_PG_URL"), std::env::var("UDB_REDIS_URL")) else {
        eprintln!("UDB_PG_URL and UDB_REDIS_URL are not both set: skipping the backend test");
        return;
    };
    let schema = |versions: &str| {
        let text = format!(
            "datasource main {{\n  provider \"postgresql\"\n  version \"{}\"\n}}\n\ndatasource cache {{\n  provider \"redis\"\n  version \"{}\"\n}}\n\nmodel A in main {{\n  id Int @id\n}}\n\nmodel B in cache {{\n  id Int @id\n}}\n",
            versions.split('/').next().unwrap(),
            versions.split('/').nth(1).unwrap()
        );
        udb_schema::parse(&text).unwrap()
    };
    // What each server is, as it says itself.
    let mut servers: Vec<(&str, Box<dyn Backend>)> = vec![
        ("main", backend::connect(Provider::Postgresql, &pg).unwrap()),
        ("cache", backend::connect(Provider::Redis, &redis).unwrap()),
    ];
    let mut majors = Vec::new();
    for (name, server) in &mut servers {
        let part = schema("17, 18, 19/7, 8").narrow(name);
        majors.push(match server.stats(&part).unwrap() {
            Sample::Postgresql(sample) => {
                assert_eq!(*name, "main");
                sample
                    .version
                    .split('.')
                    .next()
                    .unwrap()
                    .parse::<u32>()
                    .unwrap()
            }
            Sample::Redis(sample) => {
                assert_eq!(*name, "cache");
                sample
                    .version
                    .split('.')
                    .next()
                    .unwrap()
                    .parse::<u32>()
                    .unwrap()
            }
        });
    }
    // A datasource that lists the server's major version is accepted, and one that lists
    // only another is refused, by either engine in its own words.
    let listed = schema(&format!("{}/{}", majors[0], majors[1]));
    let other = schema(&format!("{}/{}", majors[0] + 1, majors[1] + 1));
    for (name, server) in &mut servers {
        server.check(&listed.narrow(name)).unwrap();
        let refused = server.check(&other.narrow(name)).unwrap_err();
        assert!(
            refused.contains(&format!("datasource `{name}`")) && refused.contains("version"),
            "{refused}"
        );
    }
}

/// A push and a diff are asked of either server the same way: the datasource is made, a
/// second push finds nothing to do, and only PostgreSQL has anything left to settle. Uses a
/// database of its own and database 4 of the Redis server, which must be empty.
#[test]
fn either_server_is_pushed_through_the_one_interface() {
    use postgres::{Client, NoTls};
    let (Ok(pg), Ok(cache)) = (std::env::var("UDB_PG_URL"), std::env::var("UDB_REDIS_URL")) else {
        eprintln!("UDB_PG_URL and UDB_REDIS_URL are not both set: skipping the backend test");
        return;
    };
    let within = |url: &str, last: &str| {
        let (scheme, rest) = url.split_once("://").unwrap();
        format!("{scheme}://{}/{last}", rest.split('/').next().unwrap())
    };
    let name = format!("udb_backend_{}", std::process::id());
    let mut admin = Client::connect(&pg, NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let (pg, cache) = (within(&pg, &name), within(&cache, "4"));
    let mut redis = udb::redis::Redis::connect(&cache).unwrap();
    assert_eq!(
        redis.command(&["DBSIZE"]).unwrap(),
        udb::redis::Reply::Int(0),
        "database 4 of UDB_REDIS_URL must be empty: this test empties it"
    );
    let text = "datasource main {\n  provider \"postgresql\"\n}\n\ndatasource cache4 {\n  provider \"redis\"\n}\n\nmodel Note in main {\n  id Int @id\n}\n\nmodel Seen in cache4 {\n  id Int @id\n  at Int\n\n  @@index([at])\n}\n";
    let schema = udb_schema::parse(text).unwrap();
    let options = udb::push::Options {
        source: text,
        prune: false,
        accept_data_loss: false,
        no_cluster: false,
        tenants: &udb::push::Tenants::Shared,
    };
    let result = std::panic::catch_unwind(|| {
        let servers = [
            (Provider::Postgresql, "main", &pg),
            (Provider::Redis, "cache4", &cache),
        ];
        for (provider, source, url) in servers {
            let part = schema.narrow(source);
            let mut server = backend::connect(provider, url).unwrap();
            server.check(&part).unwrap();
            // A diff changes nothing; a push makes the datasource and owes nothing here.
            server.diff(&part, &options).unwrap();
            assert_eq!(server.push(&part, &options).unwrap(), None);
            server.settle(&part, &options, &[]).unwrap();
            assert_eq!(server.push(&part, &options).unwrap(), None);
        }
        // Each engine recorded its push once, in its own place.
        let mut client = Client::connect(&pg, NoTls).unwrap();
        let row = client
            .query_one(
                "SELECT (SELECT count(*) FROM public._udb_migrations), to_regclass('public.\"Note\"') IS NOT NULL",
                &[],
            )
            .unwrap();
        assert_eq!((row.get::<_, i64>(0), row.get::<_, bool>(1)), (1, true));
        let mut redis = udb::redis::Redis::connect(&cache).unwrap();
        assert_eq!(
            redis.command(&["LLEN", "udb:history"]).unwrap(),
            udb::redis::Reply::Int(1)
        );
    });
    let _ = redis.command(&["FLUSHDB"]);
    let _ = admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
    result.unwrap();
}
