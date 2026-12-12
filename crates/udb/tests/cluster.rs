//! The `cluster` block against a real primary and its streaming standby: `UDB_PG_URL` names
//! the primary, as a superuser, and `UDB_PG_REPLICA_URL` a standby that streams from it.
//! Skipped when either is unset. The tests run the `udb` binary, change server parameters
//! and slots, and put back what they changed; they hold one lock, so they run one at a time.
use postgres::{Client, Config, NoTls, config::Host};
use std::process::Command;
use std::sync::Mutex;

static SERVER: Mutex<()> = Mutex::new(());

struct Servers {
    primary: Config,
    replica_url: String,
    /// The standby's `application_name` on the primary, and the slot it streams through.
    standby: String,
    slot: String,
    admin: Client,
}

fn servers(test: &str) -> Option<Servers> {
    let (Ok(primary), Ok(replica_url)) = (
        std::env::var("UDB_PG_URL"),
        std::env::var("UDB_PG_REPLICA_URL"),
    ) else {
        eprintln!("UDB_PG_URL or UDB_PG_REPLICA_URL is not set: skipping the cluster test {test}");
        return None;
    };
    let primary: Config = primary.parse().unwrap();
    let mut admin = primary.connect(NoTls).unwrap();
    let standby: String = admin
        .query_one(
            "SELECT application_name FROM pg_stat_replication WHERE state = 'streaming' LIMIT 1",
            &[],
        )
        .expect("UDB_PG_REPLICA_URL must stream from UDB_PG_URL")
        .get(0);
    let slot: String = Client::connect(&replica_url, NoTls)
        .unwrap()
        .query_one("SELECT slot_name FROM pg_stat_wal_receiver", &[])
        .expect("the standby must stream through a slot")
        .get(0);
    Some(Servers {
        primary,
        replica_url,
        standby,
        slot,
        admin,
    })
}

impl Servers {
    /// A URL for `database` on the primary, as `user`.
    fn url(&self, user: &str, password: &str, database: &str) -> String {
        let host = match &self.primary.get_hosts()[0] {
            Host::Tcp(host) => host.clone(),
            _ => panic!("UDB_PG_URL must name a TCP host"),
        };
        let port = self.primary.get_ports().first().copied().unwrap_or(5432);
        format!("postgres://{user}:{password}@{host}:{port}/{database}")
    }
    fn password(&self) -> String {
        String::from_utf8(self.primary.get_password().unwrap_or_default().to_vec()).unwrap()
    }
    /// A new database, a superuser connection to it, and its URL.
    fn database(&mut self, name: &str, owner: Option<&str>) -> (Client, String, String) {
        let database = format!("udb_test_cluster_{name}_{}", std::process::id());
        let owner = owner.map(|o| format!(" OWNER {o}")).unwrap_or_default();
        self.admin
            .batch_execute(&format!("CREATE DATABASE {database}{owner}"))
            .unwrap();
        let client = (self.primary.clone().dbname(&database))
            .connect(NoTls)
            .unwrap();
        let user = self.primary.get_user().unwrap().to_string();
        let url = self.url(&user, &self.password(), &database);
        (client, database, url)
    }
}

/// Runs at the end of a test, also a failed one: drops what the test made on the server.
struct Undo(Config, Vec<String>);
impl Drop for Undo {
    fn drop(&mut self) {
        if let Ok(mut admin) = self.0.connect(NoTls) {
            for statement in &self.1 {
                let _ = admin.batch_execute(statement);
            }
        }
    }
}

fn schema(dir: &std::path::Path, cluster: &str) -> String {
    let path = dir.join("schema.udb");
    let text = format!(
        "datasource main {{\n  provider \"postgresql\"\n  version \"17\"\n  url env(\"T_URL\")\n  \
         cluster {{\n{cluster}\n  }}\n}}\n\nmodel Note {{\n  id Int @id\n  body Text\n}}\n"
    );
    std::fs::write(&path, text).unwrap();
    path.to_str().unwrap().to_string()
}

/// Runs `udb`; gives the exit code and everything it printed.
fn udb(args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_udb"))
        .env_remove("DATABASE_URL")
        .env_remove("T_STANDBY_URL")
        .envs(env.iter().copied())
        .args(args)
        .output()
        .unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    (output.status.code(), text)
}

fn one<T: for<'a> postgres::types::FromSql<'a>>(client: &mut Client, sql: &str) -> T {
    client.query_one(sql, &[]).unwrap().get(0)
}

const NOTHING: &str = "SELECT to_regclass('public.\"Note\"') IS NULL \
     AND to_regclass('public._udb_migrations') IS NULL \
     AND NOT EXISTS (SELECT 1 FROM pg_publication) \
     AND NOT EXISTS (SELECT 1 FROM pg_db_role_setting g JOIN pg_database d ON d.oid = g.setdatabase \
                     WHERE d.datname = current_database())";

#[test]
fn check_only_reads_and_exits_1_on_each_difference() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("check") else {
        return;
    };
    let (mut client, database, url) = s.database("check", None);
    let _undo = Undo(
        s.primary.clone(),
        vec![format!("DROP DATABASE {database} WITH (FORCE)")],
    );
    let dir = tempfile::tempdir().unwrap();
    let (standby, slot) = (s.standby.clone(), s.slot.clone());
    let real = format!(
        "    standby {standby} {{\n      slot \"{slot}\"\n      lag \"5min\"\n      url env(\"T_STANDBY_URL\")\n    }}"
    );

    // What the schema says is what the servers are: the primary and the standby agree.
    let file = schema(dir.path(), &real);
    let both = [("T_URL", url.as_str()), ("T_STANDBY_URL", &s.replica_url)];
    let (code, text) = udb(&["cluster", "check", &file], &both);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains(&format!("standby {standby}")) && text.contains("streaming"));
    assert!(text.contains(&format!("slot {slot}")), "{text}");
    // No address and no password is printed.
    assert!(
        !text.contains(&s.password()) && !text.contains("://"),
        "{text}"
    );
    // The standby's variable unset: the primary's word is taken.
    let (code, text) = udb(&["cluster", "check", &file], &[("T_URL", &url)]);
    assert_eq!(code, Some(0), "{text}");
    // The variable names a server that is not a standby.
    let wrong = [("T_URL", url.as_str()), ("T_STANDBY_URL", url.as_str())];
    let (code, text) = udb(&["cluster", "check", &file], &wrong);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("`T_STANDBY_URL` is not a standby"), "{text}");
    assert!(!text.contains(&s.password()), "{text}");

    let none = format!("udb_t_none_{}", std::process::id());
    let cases = [
        (
            format!("{real}\n    standby ghost {{\n      lag \"5s\"\n    }}"),
            "standby ghost: not connected".to_string(),
        ),
        (
            format!("    standby {standby} {{\n      slot \"{none}\"\n    }}"),
            format!("standby {standby}: slot `{none}` does not exist"),
        ),
        (
            format!("{real}\n    database {{\n      work_mem \"8MB\"\n    }}"),
            "setting work_mem: not set, the schema sets \"8MB\"".to_string(),
        ),
        (
            format!("{real}\n    system {{\n      no_such_parameter \"1\"\n    }}"),
            "setting no_such_parameter: is not a parameter of this server".to_string(),
        ),
        (
            format!("{real}\n    publication feed {{\n      tables Note\n    }}"),
            "publication feed: does not exist".to_string(),
        ),
        (
            format!("{real}\n    synchronous \"first 1 ({standby})\""),
            "setting synchronous_standby_names: ".to_string(),
        ),
    ];
    for (block, expected) in cases {
        let file = schema(dir.path(), &block);
        let (code, text) = udb(&["cluster", "check", &file], &both);
        assert_eq!(code, Some(1), "{expected}: {text}");
        assert!(text.contains(&expected), "{expected}: {text}");
    }
    // A check made no table, no ledger, no setting, no publication and no slot.
    assert!(one::<bool>(&mut client, NOTHING));
    let slots: i64 = client
        .query_one(
            "SELECT count(*) FROM pg_replication_slots WHERE slot_name = $1",
            &[&none],
        )
        .unwrap()
        .get(0);
    assert_eq!(slots, 0);
}

#[test]
fn a_push_refuses_a_cluster_that_differs_and_changes_nothing() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("refuse") else {
        return;
    };
    let (mut client, database, url) = s.database("refuse", None);
    let _undo = Undo(
        s.primary.clone(),
        vec![format!("DROP DATABASE {database} WITH (FORCE)")],
    );
    let dir = tempfile::tempdir().unwrap();
    // A declared standby that is not there, beside things a push could apply.
    let file = schema(
        dir.path(),
        "    database {\n      work_mem \"8MB\"\n    }\n    standby ghost {\n      lag \"5s\"\n    }\n    \
         publication feed {\n      tables Note\n    }",
    );
    let env = [("T_URL", url.as_str())];
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("standby ghost: not connected"), "{text}");
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(
        one::<bool>(&mut client, NOTHING),
        "a refused push changes nothing"
    );

    // The explicit way round: the schema is pushed, the cluster is neither checked nor set,
    // and both the first line and the ledger say so.
    let (code, text) = udb(&["push", &file, "--no-cluster"], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.lines()
            .next()
            .unwrap()
            .contains("skipped (--no-cluster)"),
        "{text}"
    );
    let recorded: String = one(&mut client, "SELECT sql FROM public._udb_migrations");
    assert!(
        recorded.contains("CREATE TABLE")
            && recorded.contains("-- cluster: skipped (--no-cluster)")
    );
    let untouched: bool = one(
        &mut client,
        "SELECT NOT EXISTS (SELECT 1 FROM pg_publication) AND NOT EXISTS (SELECT 1 FROM pg_db_role_setting g \
         JOIN pg_database d ON d.oid = g.setdatabase WHERE d.datname = current_database())",
    );
    assert!(untouched);
}

#[test]
fn a_superuser_push_applies_what_a_statement_can_and_plans_nothing_the_second_time() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("apply") else {
        return;
    };
    let (mut client, database, url) = s.database("apply", None);
    let made = format!("udb_t_slot_{}", std::process::id());
    let _undo = Undo(
        s.primary.clone(),
        vec![
            format!("DROP DATABASE {database} WITH (FORCE)"),
            "ALTER SYSTEM RESET wal_keep_size".into(),
            "SELECT pg_reload_conf()".into(),
            format!("SELECT pg_drop_replication_slot('{made}')"),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let (standby, slot) = (s.standby.clone(), s.slot.clone());
    let block = format!(
        "    system {{\n      wal_keep_size \"48MB\"\n    }}\n    database {{\n      work_mem \"8MB\"\n    }}\n    \
         standby {standby} {{\n      slot \"{slot}\"\n      lag \"5min\"\n    }}\n    \
         publication feed {{\n      tables Note\n    }}"
    );
    let file = schema(dir.path(), &block);
    let env = [("T_URL", url.as_str())];
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    // The modes come first, before any change.
    for line in [
        "  system        apply".to_string(),
        "  database      apply".to_string(),
        "  publication   apply".to_string(),
        format!("  standby {standby}   verify (always)"),
    ] {
        assert!(text.contains(&line), "{line}: {text}");
    }
    assert!(
        text.find("system        apply") < text.find("applied"),
        "{text}"
    );
    assert_eq!(one::<String>(&mut client, "SHOW wal_keep_size"), "48MB");
    let mut fresh = Client::connect(&url, NoTls).unwrap();
    assert_eq!(one::<String>(&mut fresh, "SHOW work_mem"), "8MB");
    let comment: String = one(
        &mut client,
        "SELECT obj_description(oid, 'pg_publication') FROM pg_publication WHERE pubname = 'feed'",
    );
    assert_eq!(comment, udb::cluster::MANAGED);
    // Each step outside the transaction is a ledger row of its own; the schema's is one more.
    let ledger = "SELECT string_agg(sql, E'\\n---\\n' ORDER BY id) FROM public._udb_migrations";
    let rows: String = one(&mut client, ledger);
    let parts: Vec<&str> = rows.split("\n---\n").collect();
    assert_eq!(parts.len(), 3, "{rows}");
    assert_eq!(parts[0], "ALTER SYSTEM SET \"wal_keep_size\" = '48MB'");
    assert_eq!(parts[1], "SELECT pg_reload_conf()");
    assert!(parts[2].contains("CREATE TABLE") && parts[2].contains("CREATE PUBLICATION \"feed\""));
    assert!(parts[2].contains("ALTER DATABASE"));
    // No address and no password is recorded or printed.
    assert!(!rows.contains("://") && !rows.contains(&s.password()));
    assert!(!text.contains("://") && !text.contains(&s.password()));

    // The same block again plans nothing and records nothing.
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("already up to date"), "{text}");
    assert_eq!(one::<String>(&mut client, ledger), rows);
    let (code, text) = udb(&["cluster", "check", &file], &env);
    assert_eq!(code, Some(0), "{text}");

    // What udb made and the schema no longer has is reported, and removed only with --prune.
    let without = block.replace("    publication feed {\n      tables Note\n    }", "");
    let file = schema(dir.path(), &without);
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("note: publication feed: made by udb and not in the schema"),
        "{text}"
    );
    assert_eq!(
        one::<i64>(&mut client, "SELECT count(*) FROM pg_publication"),
        1
    );
    let (code, text) = udb(&["push", &file, "--prune"], &env);
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        one::<i64>(&mut client, "SELECT count(*) FROM pg_publication"),
        0
    );

    // A declared slot that does not exist is created. Nothing streams through it yet, and
    // the next push says so instead of passing a standby that is not using its slot.
    let file = schema(
        dir.path(),
        &format!("    standby {standby} {{\n      slot \"{made}\"\n    }}"),
    );
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains(&format!("  slot {made}   apply")), "{text}");
    let kind: String = client
        .query_one(
            "SELECT slot_type::text FROM pg_replication_slots WHERE slot_name = $1",
            &[&made],
        )
        .unwrap()
        .get(0);
    assert_eq!(kind, "physical");
    let last: String = one(
        &mut client,
        "SELECT sql FROM public._udb_migrations ORDER BY id DESC LIMIT 1",
    );
    assert_eq!(
        last,
        format!("SELECT pg_create_physical_replication_slot('{made}', TRUE)")
    );
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains(&format!("standby {standby}: slot `{made}` is not in use")),
        "{text}"
    );
}

#[test]
fn a_role_that_may_not_alter_the_system_verifies_it_and_applies_the_rest() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("verify") else {
        return;
    };
    let role = format!("udb_t_owner_{}", std::process::id());
    let password = format!("pw{}", std::process::id());
    s.admin
        .batch_execute(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{password}'; GRANT pg_monitor TO {role}"
        ))
        .unwrap();
    let (mut client, database, _) = s.database("verify", Some(&role));
    let _undo = Undo(
        s.primary.clone(),
        vec![
            format!("DROP DATABASE {database} WITH (FORCE)"),
            format!("DROP ROLE {role}"),
        ],
    );
    let url = s.url(&role, &password, &database);
    let env = [("T_URL", url.as_str())];
    let dir = tempfile::tempdir().unwrap();
    let rest = "    database {\n      work_mem \"8MB\"\n    }\n    publication feed {\n      tables Note\n    }";

    // `system` differs and the role may not change it: verified, refused, nothing changed,
    // though the role could have applied the database setting and the publication.
    let file = schema(
        dir.path(),
        &format!("    system {{\n      wal_keep_size \"48MB\"\n    }}\n{rest}"),
    );
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(1), "{text}");
    let why = format!(
        "  system        verify   role \"{role}\" is not superuser and holds no ALTER SYSTEM grant"
    );
    assert!(text.contains(&why), "{text}");
    assert!(text.contains("  database      apply"), "{text}");
    assert!(text.contains("setting wal_keep_size: holds"), "{text}");
    assert!(text.contains("nothing was changed"), "{text}");
    assert!(one::<bool>(&mut client, NOTHING));
    assert_ne!(one::<String>(&mut client, "SHOW wal_keep_size"), "48MB");

    // `system` as the server already has it: verified and passed; the rest is applied.
    let level: String = one(&mut client, "SHOW wal_level");
    let file = schema(
        dir.path(),
        &format!("    system {{\n      wal_level \"{level}\"\n    }}\n{rest}"),
    );
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("  system        verify"), "{text}");
    let rows: String = one(
        &mut client,
        "SELECT string_agg(sql, ';' ORDER BY id) FROM public._udb_migrations",
    );
    assert!(!rows.contains("ALTER SYSTEM"), "{rows}");
    assert!(rows.contains("ALTER DATABASE") && rows.contains("CREATE PUBLICATION \"feed\""));

    // Without pg_monitor the role cannot see other sessions. That is said as what it is,
    // and never as a standby that is not connected.
    s.admin
        .batch_execute(&format!("REVOKE pg_monitor FROM {role}"))
        .unwrap();
    let standby = s.standby.clone();
    let file = schema(
        dir.path(),
        &format!("    standby {standby} {{\n      lag \"5min\"\n    }}"),
    );
    let (code, text) = udb(&["cluster", "check", &file], &env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("the role may not read replication statistics"),
        "{text}"
    );
    assert!(
        !text.contains(&format!("standby {standby}: not connected")),
        "{text}"
    );
}

#[test]
fn manage_verify_changes_nothing_whatever_the_role_may_do() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("manage") else {
        return;
    };
    let (mut client, database, url) = s.database("manage", None);
    let _undo = Undo(
        s.primary.clone(),
        vec![format!("DROP DATABASE {database} WITH (FORCE)")],
    );
    let dir = tempfile::tempdir().unwrap();
    let file = schema(
        dir.path(),
        "    manage \"verify\"\n    database {\n      work_mem \"8MB\"\n    }\n    publication feed {\n      tables Note\n    }",
    );
    let env = [("T_URL", url.as_str())];
    // A superuser could apply both. The schema says verify, so the difference is refused.
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains("  database      verify   the schema says manage \"verify\""),
        "{text}"
    );
    assert!(text.contains("setting work_mem: not set"), "{text}");
    assert!(text.contains("publication feed: does not exist"), "{text}");
    assert!(one::<bool>(&mut client, NOTHING));

    // Someone else makes the server match; then the push passes and makes only the schema.
    // The publication needs its table, so the table comes first, as an operator would do it.
    let (code, text) = udb(&["push", &file, "--no-cluster"], &env);
    assert_eq!(code, Some(0), "{text}");
    client
        .batch_execute(&format!(
            "ALTER DATABASE {database} SET work_mem = '8MB'; CREATE PUBLICATION feed FOR TABLE public.\"Note\""
        ))
        .unwrap();
    let (code, text) = udb(&["push", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("already up to date"), "{text}");
    let (code, text) = udb(&["cluster", "check", &file], &env);
    assert_eq!(code, Some(0), "{text}");
}

/// `udb diff` shows what a push would do about the cluster and changes nothing: the mode of
/// each capability, what would refuse the push, and the statements. `udb migrate deploy`
/// does for the cluster what a push does: verify, then the steps, then the migration files,
/// then what belongs in a transaction, recorded.
#[test]
fn diff_shows_the_cluster_plan_and_deploy_runs_it_around_the_migration_files() {
    let _held = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut s) = servers("diff") else {
        return;
    };
    let role = format!("udb_cluster_diff_{}", std::process::id());
    let password = "udb-test-only";
    s.admin
        .batch_execute(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{password}'; GRANT pg_monitor TO {role}"
        ))
        .unwrap();
    let (mut client, database, _) = s.database("diff", Some(&role));
    let (mut deployed, target, target_url) = s.database("deploy", None);
    let (mut bare, skipped, skipped_url) = s.database("nocluster", None);
    let _undo = Undo(
        s.primary.clone(),
        vec![
            format!("DROP DATABASE {database} WITH (FORCE)"),
            format!("DROP DATABASE {target} WITH (FORCE)"),
            format!("DROP DATABASE {skipped} WITH (FORCE)"),
            format!("DROP ROLE {role}"),
        ],
    );
    let url = s.url(&role, password, &database);
    let env = [("T_URL", url.as_str())];
    let dir = tempfile::tempdir().unwrap();
    let rest = "    database {\n      work_mem \"8MB\"\n    }\n    publication feed {\n      tables Note\n    }";

    // The role may set the database and make the publication, and only verify `system`.
    let level: String = one(&mut client, "SHOW wal_level");
    let file = schema(
        dir.path(),
        &format!("    system {{\n      wal_level \"{level}\"\n    }}\n{rest}"),
    );
    let (code, text) = udb(&["diff", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    for expected in [
        "-- cluster main",
        "--   system        verify   role",
        "--   database      apply",
        "ALTER DATABASE",
        "CREATE PUBLICATION \"feed\"",
        "CREATE TABLE \"public\".\"Note\"",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    // The publication comes after the table it names.
    assert!(text.find("CREATE TABLE").unwrap() < text.find("CREATE PUBLICATION").unwrap());
    assert!(one::<bool>(&mut client, NOTHING), "diff changed something");
    // What would refuse a push is said, and still nothing is changed.
    let refusing = schema(
        dir.path(),
        &format!("    system {{\n      wal_keep_size \"48MB\"\n    }}\n{rest}"),
    );
    let (code, text) = udb(&["diff", &refusing], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("cluster: a push would be refused: setting wal_keep_size: holds"),
        "{text}"
    );
    assert!(one::<bool>(&mut client, NOTHING));
    let (code, text) = udb(&["diff", &refusing, "--no-cluster"], &env);
    assert!(code == Some(0) && !text.contains("cluster"), "{text}");

    // Deploy: the file makes the table; the cluster's statements follow it and are recorded.
    let file = schema(dir.path(), rest);
    let env = [("T_URL", target_url.as_str())];
    let (code, text) = udb(
        &["migrate", "dev", &file, "--name", "init", "--create-only"],
        &env,
    );
    assert_eq!(code, Some(0), "{text}");
    assert!(one::<bool>(&mut deployed, NOTHING));
    let (code, text) = udb(&["migrate", "deploy", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("cluster main") && text.contains("  database      apply"),
        "{text}"
    );
    assert!(text.contains("cluster: applied 3 statements"), "{text}");
    let published: String = one(
        &mut deployed,
        "SELECT string_agg(tablename, ',') FROM pg_publication_tables WHERE pubname = 'feed'",
    );
    assert_eq!(published, "Note");
    let set: bool = one(
        &mut deployed,
        "SELECT EXISTS (SELECT 1 FROM pg_db_role_setting g JOIN pg_database d ON d.oid = g.setdatabase \
         WHERE d.datname = current_database() AND 'work_mem=8MB' = ANY(g.setconfig))",
    );
    assert!(set);
    let recorded: String = one(
        &mut deployed,
        "SELECT string_agg(sql, ';' ORDER BY id) FROM public._udb_migrations",
    );
    assert!(
        recorded.contains("ALTER DATABASE") && recorded.contains("CREATE PUBLICATION \"feed\"")
    );
    // The same deploy again has nothing to apply and nothing to set.
    let (code, text) = udb(&["migrate", "deploy", &file], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(!text.contains("cluster: applied"), "{text}");
    let rows: i64 = one(&mut deployed, "SELECT count(*) FROM public._udb_migrations");
    assert_eq!(rows, 1);

    // --no-cluster applies the files and leaves the cluster alone.
    let env = [("T_URL", skipped_url.as_str())];
    let (code, text) = udb(&["migrate", "deploy", &file, "--no-cluster"], &env);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("skipped (--no-cluster)"), "{text}");
    assert!(one::<bool>(
        &mut bare,
        "SELECT to_regclass('public.\"Note\"') IS NOT NULL"
    ));
    assert!(one::<bool>(
        &mut bare,
        "SELECT NOT EXISTS (SELECT 1 FROM pg_publication)"
    ));
}
