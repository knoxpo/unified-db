//! Migration files: `migrations/<datasource>/<timestamp>_<name>/migration.sql` beside the
//! schema file, applied in name order and recorded with a checksum in [`HISTORY`].
//!
//! `dev` writes the next file: it replays the files into a shadow database, and the plan from
//! that database to the schema file is the new migration. So the files, not the development
//! database, are what a later migration builds on. Each file runs in one transaction with its
//! history row; a file that fails leaves neither.
use crate::introspect::{self, sql};
use crate::{HISTORY, Result, desired, diff, ident, printable};
use postgres::{Client, GenericClient};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::{fs, path::Path};
use udb_schema::{PartitionBy, Schema};

/// The line between two statements of a migration file. Each piece is sent on its own, so a
/// file cannot run two commands as one (see `introspect::apply`).
pub const BREAK: &str = "--> statement-breakpoint";
const LOCK: &str = "migration_lock.toml";
const PROVIDER: &str = "provider = \"postgresql\"";
/// Dollar-quote tag of the block a role is created in.
const TAG: &str = "$udb$";

#[derive(Debug, Clone, PartialEq)]
pub struct Migration {
    /// The directory name: `20261209143000_add_orders`.
    pub name: String,
    /// The whole text of its `migration.sql`.
    pub sql: String,
}

/// Where a migration stands between the files and the database's history.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Applied,
    Pending,
    /// Applied, and the file changed since.
    Modified,
    /// Applied, and the file is gone.
    Missing,
    /// Not applied, and older than one that is.
    OutOfOrder,
}

impl Status {
    pub fn text(self) -> &'static str {
        match self {
            Status::Applied => "applied",
            Status::Pending => "pending",
            Status::Modified => "modified since it was applied",
            Status::Missing => "applied, and its file is missing",
            Status::OutOfOrder => "not applied, and older than an applied migration",
        }
    }
}

/// Refuses a schema whose SQL a file cannot hold exactly.
pub fn supported(schema: &Schema) -> Result<()> {
    for m in &schema.models {
        let range = matches!(
            m.partition.as_ref().map(|p| &p.by),
            Some(PartitionBy::Range { .. })
        );
        let why = match (m.tenant, range, m.shard.is_some()) {
            (true, _, _) => {
                "is @@tenant, and one file cannot name every tenant's schema: use push --tenant"
            }
            (_, true, _) => {
                "is partitioned by range, so its SQL depends on the date: use push and partitions"
            }
            (_, _, true) => "is @@shard, and a shadow database has no Citus workers: use push",
            _ => continue,
        };
        return Err(format!(
            "model {}: migration files do not cover it; it {why}",
            m.name
        ));
    }
    Ok(())
}

/// A migration name becomes a directory name.
pub fn valid_name(name: &str) -> Result<()> {
    let ok = (1..=60).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    match ok {
        true => Ok(()),
        false => Err(format!(
            "migration name `{}`: use 1 to 60 lowercase letters, digits and underscores",
            printable(name)
        )),
    }
}

pub fn checksum(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The text of a migration file for `plan`.
pub fn render(plan: &diff::Plan) -> Result<String> {
    let mut text = String::new();
    for line in &plan.destructive {
        text.push_str(&format!("-- data loss: {}\n", line.replace('\n', " ")));
    }
    let mut statements = Vec::new();
    for statement in &plan.statements {
        // Text from the schema file (a @@check expression) must not end a statement early
        // and start one the data-loss report never saw.
        if statement.lines().any(|l| l.trim() == BREAK) {
            return Err(format!(
                "a statement holds the line `{BREAK}`, which a migration file reads as the end of a statement"
            ));
        }
        // Roles belong to the whole server, so a second database there (the shadow, or a
        // reset) meets a role the first one made.
        // ponytail: a role whose name holds the tag stays a plain CREATE ROLE and replays
        // once per server.
        let role = statement.starts_with("CREATE ROLE ") && !statement.contains(TAG);
        statements.push(match role {
            true => format!(
                "DO {TAG} BEGIN {statement}; EXCEPTION WHEN duplicate_object THEN NULL; END {TAG}"
            ),
            false => statement.clone(),
        });
    }
    text.push_str(&statements.join(&format!("\n{BREAK}\n")));
    text.push('\n');
    Ok(text)
}

/// The statements of a migration file, in order. A piece with only comments is none.
pub fn split(text: &str) -> Vec<String> {
    let mut pieces = vec![Vec::new()];
    for line in text.lines() {
        match line.trim() == BREAK {
            true => pieces.push(Vec::new()),
            false => pieces.last_mut().expect("starts with one").push(line),
        }
    }
    pieces
        .into_iter()
        .filter(|lines| {
            lines
                .iter()
                .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with("--"))
        })
        .map(|lines| lines.join("\n").trim().to_string())
        .collect()
}

/// The migrations in `dir`, oldest first. A directory that does not exist has none.
pub fn read(dir: &Path) -> Result<Vec<Migration>> {
    let at = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let lock = dir.join(LOCK);
    if lock.exists()
        && !fs::read_to_string(&lock)
            .map_err(|e| at(&lock, e))?
            .lines()
            .any(|l| l.trim() == PROVIDER)
    {
        return Err(format!(
            "{}: these migrations are not for postgresql",
            lock.display()
        ));
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| at(dir, e))? {
        let path = entry.map_err(|e| at(dir, e))?.path();
        if !path.is_dir() {
            continue;
        }
        let file = path.join("migration.sql");
        let sql = fs::read_to_string(&file).map_err(|e| at(&file, e))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("{}: the name is not UTF-8", path.display()))?;
        found.push(Migration {
            name: name.to_string(),
            sql,
        });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// The applied migrations: name and checksum. A database never migrated has none.
pub fn history(client: &mut impl GenericClient) -> Result<BTreeMap<String, String>> {
    let exists: bool = sql(client.query_one(
        format!("SELECT to_regclass('public.{HISTORY}') IS NOT NULL").as_str(),
        &[],
    ))?
    .get(0);
    if !exists {
        return Ok(BTreeMap::new());
    }
    let rows = sql(client.query(
        format!("SELECT name, checksum FROM public.{HISTORY}").as_str(),
        &[],
    ))?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Every migration the files or the history name, oldest first, with where it stands.
pub fn check(files: &[Migration], history: &BTreeMap<String, String>) -> Vec<(String, Status)> {
    let last = history.keys().next_back();
    let mut all: BTreeMap<String, Status> = history
        .keys()
        .map(|name| (name.clone(), Status::Missing))
        .collect();
    for file in files {
        let status = match history.get(&file.name) {
            Some(sum) if *sum == checksum(&file.sql) => Status::Applied,
            Some(_) => Status::Modified,
            None if last.is_some_and(|last| file.name < *last) => Status::OutOfOrder,
            None => Status::Pending,
        };
        all.insert(file.name.clone(), status);
    }
    all.into_iter().collect()
}

/// The files still to apply, or why the history and the files no longer agree.
fn pending<'a>(
    files: &'a [Migration],
    history: &BTreeMap<String, String>,
) -> Result<Vec<&'a Migration>> {
    let states = check(files, history);
    let broken: Vec<String> = states
        .iter()
        .filter(|(_, s)| !matches!(s, Status::Applied | Status::Pending))
        .map(|(name, s)| format!("  {}: {}", printable(name), s.text()))
        .collect();
    if !broken.is_empty() {
        return Err(format!(
            "the migration files and the database's history disagree:\n{}\n\
             restore the files, or on a development database run migrate reset",
            broken.join("\n")
        ));
    }
    Ok(files
        .iter()
        .filter(|f| !history.contains_key(&f.name))
        .collect())
}

/// Runs a file's statements one at a time.
fn run(client: &mut impl GenericClient, migration: &Migration) -> Result<()> {
    for statement in split(&migration.sql) {
        sql(client.execute(statement.as_str(), &[]))
            .map_err(|e| format!("migration {}: {e}", printable(&migration.name)))?;
    }
    Ok(())
}

fn record(client: &mut impl GenericClient, migration: &Migration) -> Result<()> {
    sql(client.batch_execute(&format!(
        "CREATE TABLE IF NOT EXISTS public.{HISTORY} (name text PRIMARY KEY, \
         checksum text NOT NULL, applied_at timestamptz NOT NULL DEFAULT now())"
    )))?;
    sql(client.execute(
        format!(
            "INSERT INTO public.{HISTORY} (name, checksum) VALUES ($1, $2) \
             ON CONFLICT (name) DO UPDATE SET checksum = EXCLUDED.checksum, applied_at = now()"
        )
        .as_str(),
        &[&migration.name, &checksum(&migration.sql)],
    ))?;
    Ok(())
}

/// One migration and its history row, in one transaction.
fn apply(client: &mut Client, migration: &Migration) -> Result<()> {
    let mut transaction = sql(client.transaction())?;
    run(&mut transaction, migration)?;
    record(&mut transaction, migration)?;
    sql(transaction.commit())
}

/// Applies the pending files in order. Returns what to tell the user.
pub fn deploy(client: &mut Client, dir: &Path) -> Result<Vec<String>> {
    let files = read(dir)?;
    let mut said = Vec::new();
    for migration in pending(&files, &history(client)?)? {
        apply(client, migration)?;
        said.push(format!("applied {}", printable(&migration.name)));
    }
    if said.is_empty() {
        said.push("no pending migrations".into());
    }
    Ok(said)
}

pub fn status(client: &mut Client, dir: &Path) -> Result<Vec<(String, Status)>> {
    // Names from the history are the server's text.
    Ok(check(&read(dir)?, &history(client)?)
        .into_iter()
        .map(|(name, status)| (printable(&name), status))
        .collect())
}

/// `applied`: records `name` as applied without running it, with its file's checksum.
/// Otherwise forgets that it was applied, so it runs again.
pub fn resolve(client: &mut Client, dir: &Path, name: &str, applied: bool) -> Result<()> {
    if applied {
        let files = read(dir)?;
        let migration = files
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| format!("{} holds no migration `{}`", dir.display(), printable(name)))?;
        let mut transaction = sql(client.transaction())?;
        record(&mut transaction, migration)?;
        return sql(transaction.commit());
    }
    if !history(client)?.contains_key(name) {
        return Err(format!(
            "migration `{}` is not in the database's history",
            printable(name)
        ));
    }
    sql(client.execute(
        format!("DELETE FROM public.{HISTORY} WHERE name = $1").as_str(),
        &[&name],
    ))?;
    Ok(())
}

/// Drops everything in the database and applies every file again, in one transaction: a
/// file that fails leaves the database as it was.
pub fn reset(client: &mut Client, dir: &Path, accept_data_loss: bool) -> Result<Vec<String>> {
    if !accept_data_loss {
        return Err(
            "migrate reset drops every table and all data in the database; pass --accept-data-loss to run it"
                .into(),
        );
    }
    let files = read(dir)?;
    let mut transaction = sql(client.transaction())?;
    let schemas = sql(transaction.query(
        "SELECT nspname::text FROM pg_namespace \
         WHERE nspname !~ '^pg_' AND nspname <> 'information_schema'",
        &[],
    ))?;
    for row in schemas {
        let schema: String = row.get(0);
        sql(transaction.batch_execute(&format!("DROP SCHEMA {} CASCADE", ident(&schema))))?;
    }
    sql(transaction.batch_execute("CREATE SCHEMA public"))?;
    for migration in &files {
        run(&mut transaction, migration)?;
        record(&mut transaction, migration)?;
    }
    sql(transaction.commit())?;
    Ok(vec![format!(
        "database reset; applied {} migrations",
        files.len()
    )])
}

/// A database made for one `dev`, dropped when this goes.
struct Shadow {
    admin: Client,
    name: String,
}

impl Drop for Shadow {
    fn drop(&mut self) {
        let _ = self.admin.batch_execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ));
    }
}

/// An empty database on the server `url` names, and the guard that drops it.
fn shadow(url: &str) -> Result<(Client, Shadow)> {
    let mut admin = introspect::connect(url)?;
    // The connection's own process id: no two live connections share one.
    let id: i32 = sql(admin.query_one("SELECT pg_backend_pid()", &[]))?.get(0);
    let name = format!("udb_shadow_{id}");
    // One command each: neither runs in a transaction, which two in one message are.
    let made = sql(admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")))
        .and_then(|()| sql(admin.batch_execute(&format!("CREATE DATABASE {name}"))));
    let guard = Shadow { admin, name };
    made.map_err(|e| format!("{e}\nmigrate dev needs to create a shadow database on the server"))?;
    Ok((introspect::connect_db(url, &guard.name)?, guard))
}

/// The plan from what the files build to `wanted`, found in a shadow database.
fn next(url: &str, files: &[Migration], wanted: &crate::State) -> Result<diff::Plan> {
    let (mut client, _guard) = shadow(url)?;
    let mut transaction = sql(client.transaction())?;
    for migration in files {
        run(&mut transaction, migration)?;
    }
    let mut built = introspect::state(&mut transaction)?;
    // Roles are read from the whole server. Only one a file creates is in the history: any
    // other managed role (an earlier push made it) is planned again, so the file carries it
    // to a server that lacks it.
    let made = |role: &str| {
        let create = format!("CREATE ROLE {} NOLOGIN", ident(role));
        files.iter().any(|f| f.sql.contains(&create))
    };
    let foreign: Vec<String> = built
        .access
        .roles
        .keys()
        .filter(|role| !made(role))
        .cloned()
        .collect();
    for role in foreign {
        built.access.roles.remove(&role);
        built.access.existing.remove(&role);
    }
    diff::plan(wanted, &built, true)
}

/// Applies the pending files, then writes the migration that takes the files to the schema
/// and, unless `create_only`, applies it. Returns what to tell the user.
pub fn dev(
    client: &mut Client,
    url: &str,
    schema: &Schema,
    dir: &Path,
    name: &str,
    create_only: bool,
    accept_data_loss: bool,
) -> Result<Vec<String>> {
    supported(schema)?;
    valid_name(name)?;
    let wanted = desired(schema)?;
    if introspect::state(client)?.extensions.contains("citus") {
        return Err(
            "migrate dev needs a shadow database, which a Citus server cannot give it: use push"
                .into(),
        );
    }
    let mut said = deploy(client, dir)?;
    said.retain(|line| line.starts_with("applied "));
    let files = read(dir)?;
    let plan = next(url, &files, &wanted)?;
    if plan.statements.is_empty() {
        said.push("the migration files already build this schema: nothing written".into());
        return Ok(said);
    }
    if !plan.destructive.is_empty() && !accept_data_loss {
        return Err(format!(
            "this migration can lose data; pass --accept-data-loss to write it:\n  {}",
            plan.destructive.join("\n  ")
        ));
    }
    let stamp: String = sql(client.query_one(
        "SELECT to_char(now() AT TIME ZONE 'UTC', 'YYYYMMDDHH24MISS')",
        &[],
    ))?
    .get(0);
    let migration = Migration {
        name: format!("{stamp}_{name}"),
        sql: render(&plan)?,
    };
    if files.last().is_some_and(|last| last.name >= migration.name) {
        return Err(format!(
            "{} would not sort after {}: wait a second, or check the server's clock",
            migration.name,
            printable(&files.last().expect("checked").name)
        ));
    }
    let folder = dir.join(&migration.name);
    let file = folder.join("migration.sql");
    let at = |e: std::io::Error| format!("{}: {e}", file.display());
    fs::create_dir_all(&folder).map_err(at)?;
    fs::write(&file, &migration.sql).map_err(at)?;
    if !dir.join(LOCK).exists() {
        let lock = format!("# Written by udb migrate. Keep it in version control.\n{PROVIDER}\n");
        fs::write(dir.join(LOCK), lock).map_err(at)?;
    }
    said.push(format!("wrote {}", file.display()));
    said.extend(plan.notes.iter().map(|note| format!("note: {note}")));
    if create_only {
        said.push("not applied: edit it, then run migrate dev or migrate deploy".into());
        return Ok(said);
    }
    apply(client, &migration).map_err(|e| {
        format!(
            "{e}\nthe file is written and not applied: fix it or delete it, then run migrate dev"
        )
    })?;
    said.push(format!("applied {}", migration.name));
    let drift = diff::plan(&wanted, &introspect::state(client)?, true)?;
    if !drift.statements.is_empty() {
        said.push(format!(
            "warning: this database differs from what the migration files build ({} statements; \
             udb diff shows them). It was changed outside the files: migrate reset rebuilds it",
            drift.statements.len()
        ));
    }
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(statements: &[&str]) -> diff::Plan {
        diff::Plan {
            statements: statements.iter().map(|s| s.to_string()).collect(),
            ..diff::Plan::default()
        }
    }

    #[test]
    fn a_rendered_plan_splits_back_into_its_statements() {
        let statements = ["CREATE TABLE a (\n  id int\n)", "ALTER TABLE a ADD b text"];
        let mut wanted = plan(&statements);
        wanted.destructive.push("drops column a.c".into());
        let text = render(&wanted).unwrap();
        assert!(text.starts_with("-- data loss: drops column a.c\n"));
        // The comment rides with the first statement and is no statement itself.
        let pieces = split(&text);
        assert_eq!(pieces.len(), 2);
        assert!(pieces[0].ends_with(statements[0]) && pieces[1] == statements[1]);
        assert_eq!(split("-- only a comment\n\n"), Vec::<String>::new());
    }

    #[test]
    fn a_statement_cannot_carry_a_breakpoint() {
        let smuggled = format!("ALTER TABLE a ADD CHECK (x > 0\n{BREAK}\nDROP TABLE a\n)");
        assert!(render(&plan(&[&smuggled])).is_err());
    }

    #[test]
    fn a_role_is_created_so_that_a_second_database_can_replay_it() {
        let text = render(&plan(&["CREATE ROLE \"app\" NOLOGIN"])).unwrap();
        assert_eq!(
            split(&text),
            [
                "DO $udb$ BEGIN CREATE ROLE \"app\" NOLOGIN; EXCEPTION WHEN duplicate_object THEN NULL; END $udb$"
            ]
        );
    }

    #[test]
    fn files_and_history_are_compared_by_name_and_checksum() {
        let file = |name: &str, sql: &str| Migration {
            name: name.into(),
            sql: sql.into(),
        };
        let files = [
            file("1_a", "A"),
            file("2_b", "B edited"),
            file("3_c", "C"),
            file("5_e", "E"),
        ];
        let history = BTreeMap::from([
            ("1_a".to_string(), checksum("A")),
            ("2_b".to_string(), checksum("B")),
            ("4_d".to_string(), checksum("D")),
        ]);
        let states: Vec<Status> = check(&files, &history).into_iter().map(|s| s.1).collect();
        assert_eq!(
            states,
            [
                Status::Applied,
                Status::Modified,
                Status::OutOfOrder,
                Status::Missing,
                Status::Pending
            ]
        );
        assert!(pending(&files, &history).is_err());
        assert_eq!(pending(&files[..1], &BTreeMap::new()).unwrap(), [&files[0]]);
    }

    #[test]
    fn schemas_a_file_cannot_hold_are_refused() {
        let refused = |source: &str| supported(&udb_schema::parse(source).unwrap()).unwrap_err();
        assert!(refused("model A {\n  id Int @id\n  @@tenant\n}\n").contains("@@tenant"),);
        assert!(valid_name("add_orders").is_ok());
        assert!(valid_name("../x").is_err() && valid_name("").is_err());
    }
}
