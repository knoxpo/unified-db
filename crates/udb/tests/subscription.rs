//! Logical replication end to end, on two servers: `UDB_PG_URL` names the publisher, as a
//! superuser, with `wal_level = logical`; `UDB_PG_SUBSCRIBER_URL` a second server, as a
//! superuser; `UDB_PG_PUBLISHER_FROM_SUBSCRIBER` the publisher's address as the second
//! server reaches it. Skipped when one is unset. Each test makes its own databases.
use postgres::{Client, Config, NoTls};
use std::process::Command;

struct Pair {
    publisher: Client,
    subscriber: Client,
    /// The three URLs a schema's variables hold, for the test's databases.
    env: Vec<(&'static str, String)>,
    undo: Vec<(String, String)>,
}
impl Drop for Pair {
    fn drop(&mut self) {
        // A database that subscribes cannot be dropped while its subscription exists.
        let _ = self
            .subscriber
            .batch_execute("DROP SUBSCRIPTION IF EXISTS feed");
        for (server, statement) in &self.undo {
            if let Ok(mut admin) = Client::connect(server, NoTls) {
                let _ = admin.batch_execute(statement);
            }
        }
    }
}

/// `url` with its database replaced.
fn at(url: &str, database: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    format!("{scheme}://{}/{database}", rest.split('/').next().unwrap())
}

fn pair(test: &str) -> Option<Pair> {
    let get = |name: &str| std::env::var(name).ok();
    let (Some(main), Some(reports), Some(reach)) = (
        get("UDB_PG_URL"),
        get("UDB_PG_SUBSCRIBER_URL"),
        get("UDB_PG_PUBLISHER_FROM_SUBSCRIBER"),
    ) else {
        eprintln!(
            "UDB_PG_URL, UDB_PG_SUBSCRIBER_URL or UDB_PG_PUBLISHER_FROM_SUBSCRIBER is not set: skipping the subscription test {test}"
        );
        return None;
    };
    let mut admin = Client::connect(&main, NoTls).unwrap();
    let level: String = admin.query_one("SHOW wal_level", &[]).unwrap().get(0);
    if level != "logical" {
        eprintln!(
            "UDB_PG_URL has wal_level {level}, not logical: skipping the subscription test {test}"
        );
        return None;
    }
    let name = format!("udb_sub_{test}_{}", std::process::id());
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    Client::connect(&reports, NoTls)
        .unwrap()
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
    let connect = |url: &str| {
        url.parse::<Config>()
            .unwrap()
            .dbname(&name)
            .connect(NoTls)
            .unwrap()
    };
    Some(Pair {
        publisher: connect(&main),
        subscriber: connect(&reports),
        env: vec![
            ("T_MAIN", at(&main, &name)),
            ("T_REPORTS", at(&reports, &name)),
            ("T_MAIN_FROM_REPORTS", at(&reach, &name)),
        ],
        undo: vec![(reports, drop.clone()), (main, drop)],
    })
}

/// Runs `udb`; gives the exit code and everything it printed.
fn udb(args: &[&str], env: &[(&'static str, String)]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_udb"))
        .env_remove("DATABASE_URL")
        .envs(env.iter().map(|(name, value)| (*name, value.as_str())))
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    (output.status.code(), text)
}

fn schema(dir: &std::path::Path, tables: &str, order: &str, extra: &str) -> String {
    let path = dir.join("schema.udb");
    let text = format!(
        "datasource main {{\n  provider \"postgresql\"\n  url env(\"T_MAIN\")\n\n  cluster {{\n    publication feed {{\n      tables {tables}\n    }}\n  }}\n}}\n\n\
         datasource reports {{\n  provider \"postgresql\"\n  url env(\"T_REPORTS\")\n\n  cluster {{\n    subscription feed {{\n      from main.feed\n      connect env(\"T_MAIN_FROM_REPORTS\")\n    }}\n{extra}  }}\n}}\n\n\
         model Customer in main {{\n  id Int @id\n  name Text @default(\"new\")\n}}\n\n\
         model Order in main {{\n  id Int @id\n  customerId Int\n{order}  customer Customer @relation(fields: [customerId], references: [id])\n\n  @@index([customerId])\n}}\n\n\
         model Audit in main {{\n  id Int @id\n}}\n\nmodel Report in reports {{\n  id Int @id\n}}\n"
    );
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_string()
}

/// Waits for the subscriber to hold `wanted` rows of `sql`'s count: replication is not instant.
fn arrives(client: &mut Client, sql: &str, wanted: i64) {
    let mut found = -1;
    for _ in 0..200 {
        found = client
            .query_one(sql, &[])
            .map(|row| row.get(0))
            .unwrap_or(-1);
        if found == wanted {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("{sql}: {found}, not {wanted}");
}

/// A push makes the published models tables of the subscribing datasource, creates the
/// subscription once both sides are there, and rows written where they are published arrive.
/// A model added to the publication and a column added to a mirrored model reach the
/// subscriber first, and the subscription is refreshed. The publisher's address is recorded
/// as the variable that holds it, never as itself.
#[test]
fn a_push_creates_the_mirrors_and_the_subscription_and_rows_arrive() {
    let Some(mut p) = pair("push") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let file = schema(dir.path(), "Customer, Order", "", "");

    // diff says what a push would do, with the variable where the address goes.
    let (code, text) = udb(&["diff", &file], &p.env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("--   subscription  apply"), "{text}");
    assert!(
        text.contains(
            "CREATE SUBSCRIPTION \"feed\" CONNECTION env(T_MAIN_FROM_REPORTS) PUBLICATION \"feed\""
        ),
        "{text}"
    );

    let (code, text) = udb(&["push", &file], &p.env);
    assert_eq!(code, Some(0), "{text}");
    // The subscriber's tables first, the subscription last.
    let (reports, main, created) = (
        text.find("-- datasource reports").unwrap(),
        text.find("-- datasource main").unwrap(),
        text.find("cluster: created subscription feed").unwrap(),
    );
    assert!(reports < main && main < created, "{text}");
    // A mirror has the columns and the key, and neither the default nor the foreign key.
    let columns: String = p
        .subscriber
        .query_one(
            "SELECT string_agg(column_name || ':' || coalesce(column_default, '-'), ',' ORDER BY ordinal_position) \
             FROM information_schema.columns WHERE table_name = 'Customer'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(columns, "id:-,name:-");
    let keys: i64 = p
        .subscriber
        .query_one(
            "SELECT count(*) FROM pg_constraint WHERE contype = 'f'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(keys, 0);
    let audit: bool = p
        .subscriber
        .query_one("SELECT to_regclass('public.\"Audit\"') IS NULL", &[])
        .unwrap()
        .get(0);
    assert!(audit, "a model that is not published is not mirrored");

    p.publisher
        .batch_execute(
            "INSERT INTO \"Customer\" VALUES (1, 'Ann'); INSERT INTO \"Order\" VALUES (10, 1)",
        )
        .unwrap();
    arrives(&mut p.subscriber, "SELECT count(*) FROM \"Order\"", 1);
    arrives(
        &mut p.subscriber,
        "SELECT count(*) FROM \"Customer\" WHERE name = 'Ann'",
        1,
    );

    // The address is in neither the ledger nor anything printed.
    let recorded: String = p
        .subscriber
        .query_one(
            "SELECT string_agg(sql, ';' ORDER BY id) FROM public._udb_migrations",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(recorded.contains(
        "CREATE SUBSCRIPTION \"feed\" CONNECTION env(T_MAIN_FROM_REPORTS) PUBLICATION \"feed\""
    ));
    let address = &p.env[2].1;
    assert!(
        !recorded.contains("://") && !text.contains(address.as_str()),
        "{recorded}\n{text}"
    );

    // The same push again does nothing, and the cluster is as declared on both sides.
    let rows = |client: &mut Client| -> i64 {
        (client
            .query_one("SELECT count(*) FROM public._udb_migrations", &[])
            .unwrap())
        .get(0)
    };
    let before = (rows(&mut p.publisher), rows(&mut p.subscriber));
    let (code, text) = udb(&["push", &file], &p.env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        !text.contains("created subscription") && !text.contains("refreshed"),
        "{text}"
    );
    assert_eq!((rows(&mut p.publisher), rows(&mut p.subscriber)), before);
    let (code, text) = udb(&["cluster", "check", &file], &p.env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("subscription feed") && text.contains("receiving"),
        "{text}"
    );

    // A column added to a mirrored model and a model added to the publication: the
    // subscriber gets both before the publisher, then the subscription is refreshed.
    let file = schema(dir.path(), "Customer, Order, Audit", "  note Text?\n", "");
    let (code, text) = udb(&["push", &file], &p.env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("cluster: refreshed subscription feed"),
        "{text}"
    );
    p.publisher
        .batch_execute(
            "INSERT INTO \"Order\" VALUES (11, 1, 'gift'); INSERT INTO \"Audit\" VALUES (7)",
        )
        .unwrap();
    arrives(
        &mut p.subscriber,
        "SELECT count(*) FROM \"Order\" WHERE note = 'gift'",
        1,
    );
    arrives(&mut p.subscriber, "SELECT count(*) FROM \"Audit\"", 1);
    let (code, text) = udb(&["push", &file], &p.env);
    assert!(code == Some(0) && !text.contains("refreshed"), "{text}");
}

/// A role that may not create a subscription verifies it: a missing one refuses the push
/// before anything is changed, and `manage "verify"` does the same for a role that could.
#[test]
fn a_subscription_the_role_may_not_create_is_verified_and_refused_when_missing() {
    let Some(mut p) = pair("verify") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let nothing = "SELECT to_regclass('public.\"Customer\"') IS NULL AND to_regclass('public._udb_migrations') IS NULL \
                   AND NOT EXISTS (SELECT 1 FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    let file = schema(dir.path(), "Customer, Order", "", "    manage \"verify\"\n");
    let (code, text) = udb(&["push", &file, "--datasource", "reports"], &p.env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("  subscription  verify   the schema says manage \"verify\""),
        "{text}"
    );
    assert!(
        text.contains(
            "subscription feed: does not exist; create it on this server, on publication `feed`"
        ),
        "{text}"
    );
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(
        p.subscriber
            .query_one(nothing, &[])
            .unwrap()
            .get::<_, bool>(0)
    );

    // A role without the privilege, on its own database.
    let role = format!("udb_sub_role_{}", std::process::id());
    p.subscriber
        .batch_execute(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD 'udb-test-only'; GRANT pg_monitor TO {role}; \
             ALTER DATABASE {} OWNER TO {role}",
            p.env[1].1.rsplit('/').next().unwrap()
        ))
        .unwrap();
    let reports = &p.env[1].1;
    let (scheme, rest) = reports.split_once("://").unwrap();
    let as_role = format!(
        "{scheme}://{role}:udb-test-only@{}",
        rest.split_once('@').unwrap().1
    );
    p.undo.insert(
        1,
        (p.undo[0].0.clone(), format!("DROP ROLE IF EXISTS {role}")),
    );
    let mut env = p.env.clone();
    env[1].1 = as_role;
    let file = schema(dir.path(), "Customer, Order", "", "");
    let (code, text) = udb(&["push", &file, "--datasource", "reports"], &env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains(
            "is not superuser, nor a member of pg_create_subscription with CREATE on the database"
        ),
        "{text}"
    );
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(
        p.subscriber
            .query_one(nothing, &[])
            .unwrap()
            .get::<_, bool>(0)
    );
}

/// A subscription that cannot be created says so by error code alone: the server's message
/// can repeat the address it was given, and that address is never printed.
#[test]
fn a_failed_subscription_prints_no_part_of_the_address() {
    let Some(mut p) = pair("address") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let file = schema(dir.path(), "Customer, Order", "", "");
    // An address with a password, a host and a database that exist nowhere.
    let secret = "s3cr3t-never-printed";
    p.env[2].1 = format!("postgres://nobody:{secret}@host.invalid:5432/nowhere");
    let (code, text) = udb(&["push", &file], &p.env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("subscription `feed` could not be created with the address in T_MAIN_FROM_REPORTS (SQLSTATE "),
        "{text}"
    );
    for part in [secret, "host.invalid", "nobody", "nowhere"] {
        assert!(!text.contains(part), "{part} was printed: {text}");
    }
    // The tables are there; the next push, with the address right, makes the subscription.
    let none: bool = p
        .subscriber
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM pg_subscription WHERE subname = 'feed')",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(none);
}
