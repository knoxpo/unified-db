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
