//! Migration files against a real PostgreSQL 17+ server named by `UDB_PG_URL`, whose user may
//! create databases and roles. Without it the tests print a notice.
use postgres::{Client, Config, NoTls};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use udb::migrate::{self, Status};
use udb::{desired, diff, introspect};

/// One test at a time: each asserts that no shadow database is left on the server.
static SERVER: Mutex<()> = Mutex::new(());

/// A database, a migrations directory and the roles a test names, all dropped with it.
struct Scratch {
    admin: Client,
    url: String,
    databases: Vec<String>,
    roles: Vec<String>,
    dir: PathBuf,
    _alone: MutexGuard<'static, ()>,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for database in &self.databases {
            let _ = self
                .admin
                .batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"));
        }
        for role in &self.roles {
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS \"{role}\""));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Scratch {
    /// Another empty database on the same server.
    fn database(&mut self, name: &str) -> Client {
        let database = format!("udb_migrate_{name}_{}", std::process::id());
        self.admin
            .batch_execute(&format!("CREATE DATABASE {database}"))
            .unwrap();
        let config: Config = self.url.parse().unwrap();
        let client = config.clone().dbname(&database).connect(NoTls).unwrap();
        self.databases.push(database);
        client
    }
    fn shadows(&mut self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM pg_database WHERE datname LIKE 'udb_shadow_%'",
                &[],
            )
            .unwrap()
            .get(0)
    }
    fn dev(&self, client: &mut Client, source: &str, name: &str) -> udb::Result<Vec<String>> {
        // Names carry a timestamp to the second, and two must not share one.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let schema = udb_schema::parse(source).unwrap();
        migrate::dev(client, &self.url, &schema, &self.dir, name, false, false)
    }
}

fn scratch(name: &str) -> Option<(Client, Scratch)> {
    let Ok(url) = std::env::var("UDB_PG_URL") else {
        eprintln!("UDB_PG_URL is not set: skipping the PostgreSQL test {name}");
        return None;
    };
    let alone = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let config: Config = url.parse().unwrap();
    let dir = std::env::temp_dir().join(format!("udb_migrate_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut scratch = Scratch {
        admin: config.connect(NoTls).unwrap(),
        url,
        databases: Vec::new(),
        roles: Vec::new(),
        dir,
        _alone: alone,
    };
    let client = scratch.database(name);
    Some((client, scratch))
}

/// What is left to do for the database to match `source`, dropping what it does not declare.
fn left(client: &mut Client, source: &str) -> Vec<String> {
    let wanted = desired(&udb_schema::parse(source).unwrap()).unwrap();
    diff::plan(&wanted, &introspect::state(client).unwrap(), true)
        .unwrap()
        .statements
}

const ONE: &str = "model Item {\n  id Int @id\n  name Text\n}\n";
const TWO: &str = "model Item {\n  id Int @id\n  name Text\n  price Int?\n}\n";

#[test]
fn dev_writes_only_the_change_and_deploy_rebuilds_the_schema_elsewhere() {
    let Some((mut client, mut scratch)) = scratch("delta") else {
        return;
    };
    let said = scratch.dev(&mut client, ONE, "init").unwrap();
    let files = migrate::read(&scratch.dir).unwrap();
    assert_eq!(files.len(), 1, "{said:?}");
    assert!(files[0].name.ends_with("_init") && files[0].sql.contains("CREATE TABLE"));
    assert!(scratch.dir.join("migration_lock.toml").exists());
    assert_eq!(left(&mut client, ONE), Vec::<String>::new());
    assert_eq!(
        migrate::status(&mut client, &scratch.dir).unwrap(),
        [(files[0].name.clone(), Status::Applied)]
    );

    // Nothing changed: nothing is written.
    scratch.dev(&mut client, ONE, "again").unwrap();
    assert_eq!(migrate::read(&scratch.dir).unwrap().len(), 1);

    // A table made by hand is not in the files: the next migration ignores it and says so.
    client.batch_execute("CREATE TABLE stray (id int)").unwrap();
    let said = scratch.dev(&mut client, TWO, "price").unwrap();
    let files = migrate::read(&scratch.dir).unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files[1].sql.contains("price") && !files[1].sql.contains("CREATE TABLE"),
        "{}",
        files[1].sql
    );
    assert!(!files[1].sql.contains("stray"));
    assert!(said.iter().any(|l| l.starts_with("warning:")), "{said:?}");
    assert_eq!(scratch.shadows(), 0);

    // The two files alone build the schema on a database that never saw the first.
    let mut other = scratch.database("delta_other");
    let said = migrate::deploy(&mut other, &scratch.dir).unwrap();
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(left(&mut other, TWO), Vec::<String>::new());
    assert_eq!(
        migrate::deploy(&mut other, &scratch.dir).unwrap(),
        ["no pending migrations"]
    );
}

#[test]
fn an_applied_file_that_changed_stops_dev_and_deploy() {
    let Some((mut client, scratch)) = scratch("edited") else {
        return;
    };
    scratch.dev(&mut client, ONE, "init").unwrap();
    let name = migrate::read(&scratch.dir).unwrap().remove(0).name;
    let file = scratch.dir.join(&name).join("migration.sql");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}-- edited\n")).unwrap();

    assert_eq!(
        migrate::status(&mut client, &scratch.dir).unwrap(),
        [(name.clone(), Status::Modified)]
    );
    assert!(
        migrate::deploy(&mut client, &scratch.dir)
            .unwrap_err()
            .contains("modified")
    );
    assert!(scratch.dev(&mut client, TWO, "price").is_err());
    assert_eq!(migrate::read(&scratch.dir).unwrap().len(), 1);
}

#[test]
fn a_failed_file_leaves_no_history_and_none_of_its_changes() {
    let Some((mut client, scratch)) = scratch("failed") else {
        return;
    };
    let write = |name: &str, sql: &str| {
        let folder = scratch.dir.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("migration.sql"), sql).unwrap();
    };
    let table = |client: &mut Client, name: &str| -> bool {
        client
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&name])
            .unwrap()
            .get(0)
    };
    write("1_ok", "CREATE TABLE a (id int)\n");
    write(
        "2_bad",
        "CREATE TABLE b (id int)\n--> statement-breakpoint\nSELECT 1/0\n",
    );
    let error = migrate::deploy(&mut client, &scratch.dir).unwrap_err();
    assert!(error.contains("2_bad"), "{error}");
    assert!(table(&mut client, "public.a") && !table(&mut client, "public.b"));
    assert_eq!(
        migrate::status(&mut client, &scratch.dir).unwrap(),
        [
            ("1_ok".to_string(), Status::Applied),
            ("2_bad".to_string(), Status::Pending)
        ]
    );

    // Two commands without a breakpoint between them are one piece, which the server refuses.
    write(
        "2_bad",
        "CREATE TABLE b (id int); CREATE TABLE c (id int)\n",
    );
    assert!(migrate::deploy(&mut client, &scratch.dir).is_err());
    assert!(!table(&mut client, "public.b") && !table(&mut client, "public.c"));
}

#[test]
fn a_role_replays_on_its_server_and_a_pushed_database_is_taken_over() {
    let Some((mut client, mut scratch)) = scratch("role") else {
        return;
    };
    let role = format!("udb_mig_{}", std::process::id());
    scratch.roles.push(role.clone());
    let source = format!("role {role}\n\n{ONE}");
    let schema = udb_schema::parse(&source).unwrap();

    // The database was pushed before it had migration files: the role is on the server
    // already, and the first file still creates it, for a server that lacks it.
    let wanted = desired(&schema).unwrap();
    let plan = diff::plan(&wanted, &introspect::state(&mut client).unwrap(), true).unwrap();
    let mut transaction = client.transaction().unwrap();
    introspect::apply(&mut transaction, &plan).unwrap();
    transaction.commit().unwrap();
    let said = migrate::dev(
        &mut client,
        &scratch.url,
        &schema,
        &scratch.dir,
        "init",
        true,
        false,
    )
    .unwrap();
    let file = migrate::read(&scratch.dir).unwrap().remove(0);
    assert!(
        file.sql
            .contains(&format!("CREATE ROLE \"{role}\" NOLOGIN")),
        "{said:?}\n{}",
        file.sql
    );
    let states = |client: &mut Client| -> Vec<Status> {
        let states = migrate::status(client, &scratch.dir).unwrap();
        states.into_iter().map(|s| s.1).collect()
    };
    assert_eq!(states(&mut client), [Status::Pending]);

    // Recorded as applied, it is not run; forgotten, it is pending again.
    migrate::resolve(&mut client, &scratch.dir, &file.name, true).unwrap();
    assert_eq!(states(&mut client), [Status::Applied]);
    assert_eq!(
        migrate::deploy(&mut client, &scratch.dir).unwrap(),
        ["no pending migrations"]
    );
    migrate::resolve(&mut client, &scratch.dir, &file.name, false).unwrap();
    assert_eq!(states(&mut client), [Status::Pending]);
    assert!(migrate::resolve(&mut client, &scratch.dir, "nope", true).is_err());

    // Reset needs the flag, and replays the file although the role exists.
    assert!(migrate::reset(&mut client, &scratch.dir, false).is_err());
    migrate::reset(&mut client, &scratch.dir, true).unwrap();
    assert_eq!(states(&mut client), [Status::Applied]);
    assert_eq!(left(&mut client, &source), Vec::<String>::new());

    // The shadow replays it too, and finds nothing more to do.
    scratch.dev(&mut client, &source, "again").unwrap();
    assert_eq!(migrate::read(&scratch.dir).unwrap().len(), 1);
    assert_eq!(scratch.shadows(), 0);
}

#[test]
fn a_migration_that_loses_data_needs_the_flag_and_leaves_no_shadow() {
    let Some((mut client, mut scratch)) = scratch("loss") else {
        return;
    };
    scratch.dev(&mut client, TWO, "init").unwrap();
    let error = scratch.dev(&mut client, ONE, "drop_price").unwrap_err();
    assert!(error.contains("--accept-data-loss"), "{error}");
    assert_eq!(migrate::read(&scratch.dir).unwrap().len(), 1);
    assert_eq!(scratch.shadows(), 0);

    std::thread::sleep(std::time::Duration::from_millis(1100));
    let schema = udb_schema::parse(ONE).unwrap();
    migrate::dev(
        &mut client,
        &scratch.url,
        &schema,
        &scratch.dir,
        "drop_price",
        false,
        true,
    )
    .unwrap();
    let files = migrate::read(&scratch.dir).unwrap();
    assert!(
        files[1].sql.starts_with("-- data loss:"),
        "{}",
        files[1].sql
    );
    assert_eq!(left(&mut client, ONE), Vec::<String>::new());
}
