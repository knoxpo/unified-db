//! A push as each engine makes it, for `crate::backend::Backend` and the commands that share
//! its steps (`partitions`, `migrate deploy`, `cluster check`). PostgreSQL's is one
//! transaction per datasource, over the shared tables and each tenant's, with what a
//! `cluster` block needs before and after it; Redis's is steps that are each safe to run
//! again, with the record written last.
//!
//! These say what they do as they do it, on standard output and standard error: a step that
//! fails later must not take with it the lines of the steps already made.
use crate::{LEDGER, diff, introspect};
use std::env;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Which plans a command makes: the shared tables, one tenant's too, or every tenant's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tenants {
    Shared,
    One(String),
    All,
}

/// What a push or a diff was asked for.
pub struct Options<'a> {
    /// The schema file's text, recorded with what is applied.
    pub source: &'a str,
    pub prune: bool,
    pub accept_data_loss: bool,
    pub no_cluster: bool,
    pub tenants: &'a Tenants,
}

/// The targets of `tenants` in order: the shared tables (`None`), then each tenant.
pub fn targets(client: &mut postgres::Client, tenants: &Tenants) -> Result<Vec<Option<String>>> {
    Ok(match tenants {
        Tenants::All => std::iter::once(None)
            .chain(self::tenants(client)?.into_iter().map(Some))
            .collect(),
        Tenants::One(t) => vec![Some(t.clone())],
        Tenants::Shared => vec![None],
    })
}

/// `udb push` and `udb diff` for one redis datasource, once it is checked: compare the file
/// with what the last push recorded, and (unless `dry`) run the steps and record them.
pub fn redis(
    redis: &mut crate::redis::Redis,
    part: &udb_schema::Schema,
    source: &str,
    (prune, accept, dry): (bool, bool, bool),
) -> Result<()> {
    let name = part.datasource().map_or("", |d| d.name.as_str());
    let recorded = crate::redis_push::recorded(redis)?;
    let lib = crate::redis_fn::name(name);
    let loaded = crate::redis_push::loaded(redis, &lib)?;
    let interrupted = redis.command(&["HEXISTS", crate::redis_push::META, "building"])?
        == crate::redis::Reply::Int(1);
    let plan = crate::redis_push::plan(part, &recorded, loaded.as_deref(), interrupted, prune)?;
    for note in &plan.notes {
        eprintln!("note: {note}");
    }
    let steps = plan.steps();
    if dry {
        for step in &steps {
            println!("{step}");
        }
        for line in &plan.destructive {
            eprintln!("data loss: {line}");
        }
        return Ok(());
    }
    if !plan.destructive.is_empty() && !accept {
        return Err(format!(
            "this push can lose data; pass --accept-data-loss to run it:
  {}",
            plan.destructive.join(
                "
  "
            )
        )
        .into());
    }
    if steps.is_empty() {
        println!("already up to date");
        return Ok(());
    }
    let removed = crate::redis_push::apply(redis, &plan, &lib, source)?;
    println!("applied {} steps, removed {removed} keys", steps.len());
    Ok(())
}

/// Tenant schemas the database has, as tenant names.
pub fn tenants(client: &mut impl postgres::GenericClient) -> Result<Vec<String>> {
    let state = introspect::state(client)?;
    Ok(state
        .schemas
        .iter()
        .filter_map(|s| s.strip_prefix("t_").map(str::to_string))
        .collect())
}

/// Plans and applies, in one transaction, each target in turn: the shared tables (`None`) or a
/// tenant. Each plan is made against the database as the earlier ones left it, so shared
/// changes run once. The whole run is recorded, with the schema file, in the migration history.
/// The ledger: one row per push, and one per cluster step made outside a push's transaction.
pub fn ledger(client: &mut impl postgres::GenericClient, sql: &str, source: &str) -> Result<()> {
    client.batch_execute(&format!(
        "CREATE TABLE IF NOT EXISTS public.{LEDGER} (id bigserial PRIMARY KEY, \
         applied_at timestamptz NOT NULL DEFAULT now(), sql text NOT NULL, schema text NOT NULL)"
    ))?;
    client.execute(
        &format!("INSERT INTO public.{LEDGER} (sql, schema) VALUES ($1, $2)"),
        &[&sql, &source],
    )?;
    Ok(())
}

/// Each declared standby that has a `url` is asked whether it is that standby: in recovery,
/// and streaming through the slot the schema gives it. Gives what does not hold; a variable
/// that is not set is a note, since the primary has been asked about that standby already.
pub fn standby_checks(schema: &udb_schema::Schema, notes: &mut Vec<String>) -> Vec<String> {
    let mut wrong = Vec::new();
    let cluster = schema.datasource().and_then(|d| d.cluster.as_ref());
    for standby in cluster.iter().flat_map(|c| &c.standbys) {
        let Some(var) = &standby.url_env else {
            continue;
        };
        let Ok(url) = std::env::var(var) else {
            notes.push(format!(
                "{var} is not set: standby {} was checked from the primary only",
                standby.name
            ));
            continue;
        };
        let read = introspect::connect(&url)
            .map_err(|e| e.to_string())
            .and_then(|mut client| crate::cluster::read(&mut client, None));
        match read {
            // The address is never printed: the variable names it.
            Err(_) => wrong.push(format!(
                "standby {}: `{var}` cannot be reached",
                standby.name
            )),
            Ok(status) if status.role != "standby" => wrong.push(format!(
                "standby {}: `{var}` is not a standby",
                standby.name
            )),
            Ok(status) => {
                let through = status.receiver.and_then(|r| r.slot);
                if standby.slot.is_some() && through != standby.slot {
                    wrong.push(format!(
                        "standby {}: `{var}` streams through another slot",
                        standby.name
                    ));
                }
            }
        }
    }
    wrong
}

/// A push's cluster work that comes before its transaction. It says which capabilities it
/// applies and which it only verifies, refuses before any change when the server differs in
/// a way it may not change, and runs what cannot be in a transaction (`ALTER SYSTEM`, a
/// reload, slots), each step recorded on its own. Gives the statements that go inside the
/// schema's transaction.
pub fn cluster_steps(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    source: &str,
    prune: bool,
    skip: bool,
) -> Result<(Vec<String>, Vec<String>)> {
    let Some(source_block) = schema.datasource().filter(|d| d.cluster.is_some()) else {
        return Ok((Vec::new(), Vec::new()));
    };
    if skip {
        println!(
            "cluster {}: skipped (--no-cluster): not checked, nothing set",
            source_block.name
        );
        return Ok((
            vec!["-- cluster: skipped (--no-cluster)".to_string()],
            Vec::new(),
        ));
    }
    let (modes, steps) = cluster_plan(client, schema, prune)?.expect("the schema has a cluster");
    println!("cluster {}", source_block.name);
    for line in modes {
        println!("{line}");
    }
    if !steps.refused.is_empty() {
        return Err(format!(
            "the cluster does not match the schema, and nothing was changed:\n  {}\n--no-cluster pushes the schema without it",
            steps.refused.join("\n  ")
        )
        .into());
    }
    for note in &steps.notes {
        println!("note: {note}");
    }
    for step in &steps.outside {
        client.batch_execute(step)?;
        ledger(client, step, source)?;
    }
    if !steps.outside.is_empty() {
        println!("cluster: applied {} steps", steps.outside.len());
    }
    Ok((steps.inside, steps.subscribe))
}

/// Whether a datasource's part of a schema subscribes to another's publication.
pub fn subscribes(part: &udb_schema::Schema) -> bool {
    (part.datasource().and_then(|d| d.cluster.as_ref()))
        .is_some_and(|c| !c.subscriptions.is_empty())
}

/// The subscriptions of a datasource, once every datasource's tables and publications are
/// there: each one in `create` is created, and one that exists is refreshed when a mirror
/// table is not yet among the tables it receives. Neither can run in a transaction; each is
/// recorded on its own. The publisher's address is read from the environment, sent in that
/// one statement and recorded as the variable's name: it is never printed or stored by udb.
/// PostgreSQL itself keeps it in the subscriber's catalog, readable by superusers.
pub fn subscriptions(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    source: &str,
    create: &[String],
) -> Result<()> {
    let Some(cluster) = schema.datasource().and_then(|d| d.cluster.as_ref()) else {
        return Ok(());
    };
    for subscription in &cluster.subscriptions {
        let name = &subscription.name;
        if create.contains(name) {
            let var = subscription.connect_env.as_deref().unwrap_or_default();
            let address = env::var(var).map_err(|_| {
                format!("subscription `{name}` reads the publisher's address from {var}, which is not set")
            })?;
            let statement = |connection: &str| {
                format!(
                    "CREATE SUBSCRIPTION {} CONNECTION {connection} PUBLICATION {}",
                    crate::ident(name),
                    crate::ident(&subscription.publication)
                )
            };
            client
                .batch_execute(&statement(&crate::literal(&address)))
                .map_err(|e| {
                    // The server's words can repeat the address it was given, in whole or
                    // in part (a host, a user, a password in a syntax error): none of them
                    // is printed. Its error code says what kind of failure it was.
                    let code = e.code().map_or("none", |c| c.code()).to_string();
                    format!(
                        "subscription `{name}` could not be created with the address in {var} (SQLSTATE {code}); the server's message is withheld because it can hold that address. Check that this server reaches the publisher there, and that publication `{}` exists",
                        subscription.publication
                    )
                })?;
            ledger(client, &statement(&format!("env({var})")), source)?;
            println!("cluster: created subscription {name}");
            continue;
        }
        // A mirror table the subscription does not receive yet: it was added after it.
        let tables: Vec<String> = (schema.models.iter())
            .filter(|m| schema.mirrors.contains(&m.name))
            .map(|m| m.table.clone())
            .collect();
        let unknown: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relname = ANY($1) AND c.relkind = 'r' \
                   AND EXISTS (SELECT 1 FROM pg_subscription s WHERE s.subname = $2 \
                               AND s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())) \
                   AND NOT EXISTS (SELECT 1 FROM pg_subscription_rel r JOIN pg_subscription s ON s.oid = r.srsubid \
                                   WHERE s.subname = $2 AND r.srrelid = c.oid)",
                &[&tables, name],
            )?
            .get(0);
        if unknown > 0 {
            let statement = format!(
                "ALTER SUBSCRIPTION {} REFRESH PUBLICATION",
                crate::ident(name)
            );
            client.batch_execute(&statement)?;
            ledger(client, &statement, source)?;
            println!("cluster: refreshed subscription {name}");
        }
    }
    Ok(())
}

/// What a push would do about the schema's `cluster` block, changing nothing: the mode of
/// each capability as lines, and the steps, with what would refuse the push. `None` for a
/// datasource without the block.
pub fn cluster_plan(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    prune: bool,
) -> Result<Option<(Vec<String>, crate::cluster::Steps)>> {
    let Some(cluster) = schema.datasource().and_then(|d| d.cluster.as_ref()) else {
        return Ok(None);
    };
    let modes = crate::cluster::modes(client, schema, cluster)?;
    let declared = crate::cluster::declared(schema, cluster)?;
    let status = crate::cluster::read(client, Some(&declared))?;
    let database: String = client
        .query_one("SELECT current_database()::text", &[])?
        .get(0);
    let mut steps = crate::cluster::steps(&status, cluster, &modes, &database, &declared, prune);
    steps
        .refused
        .extend(standby_checks(schema, &mut steps.notes));
    // A value already in the server's file waits for its restart; it is not written again.
    let written = crate::cluster::written(client);
    let waiting = |step: &String| {
        written.iter().any(|(name, value)| {
            *step
                == format!(
                    "ALTER SYSTEM SET {} = {}",
                    crate::ident(name),
                    crate::literal(value)
                )
        })
    };
    steps.outside.retain(|step| !waiting(step));
    if steps.outside == ["SELECT pg_reload_conf()"] {
        steps.outside.clear();
    }
    Ok(Some((crate::cluster::mode_lines(cluster, &modes), steps)))
}

/// After a push: which parameters wait for a restart, which a push never makes.
pub fn cluster_report(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    skip: bool,
) -> Result<()> {
    let Some(declared) = crate::cluster::declared_of(schema)?.filter(|_| !skip) else {
        return Ok(());
    };
    let status = crate::cluster::read(client, Some(&declared))?;
    for setting in status.settings.iter().filter(|s| s.pending_restart) {
        println!(
            "restart needed: {} (set \"{}\"); udb never restarts a server",
            setting.name, setting.set
        );
    }
    Ok(())
}

pub fn commit(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    source: &str,
    targets: &[Option<String>],
    extra: &[String],
    mut make: impl FnMut(&crate::State, &crate::State) -> Result<diff::Plan>,
) -> Result<()> {
    let mut transaction = client.transaction()?;
    let mut applied = Vec::new();
    for target in targets {
        let wanted = crate::desired_for(schema, target.as_deref())?;
        let plan = make(&wanted, &introspect::state(&mut transaction)?)?;
        introspect::apply(&mut transaction, &plan)?;
        applied.extend(plan.statements);
    }
    // The cluster's transactional statements, after the tables a publication names exist.
    // A line that only records what was skipped is a comment and is not run.
    let note = extra.iter().all(|s| s.starts_with("--"));
    for statement in extra.iter().filter(|s| !s.starts_with("--")) {
        transaction.batch_execute(statement)?;
    }
    if !(applied.is_empty() && note) {
        applied.extend(extra.iter().cloned());
    }
    if applied.is_empty() {
        println!("already up to date");
        return Ok(());
    }
    let count = applied.iter().filter(|s| !s.starts_with("--")).count();
    let applied = applied.join(";\n");
    ledger(&mut transaction, &applied, source)?;
    transaction.commit()?;
    println!("applied {count} statements");
    Ok(())
}
