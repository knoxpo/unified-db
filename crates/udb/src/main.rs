//! `udb`: one schema language for several databases. PostgreSQL is migrated and read;
//! Redis models are checked and get clients.
mod cli;
use cli::{App, Command, SHELLS, Style, UsageError};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};
use udb::backend::Backend as _;
use udb::{LEDGER, desired, diff, introspect, migrate};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const TENANT_ONE: &str =
    "--tenant NAME covers the shared tables and that tenant's @@tenant tables; --all-tenants the";
const TENANT_ALL: &str =
    "shared tables and every tenant in one transaction; neither, the shared tables only.";

/// The `udb` command line: help pages, completions and the unknown-command hint all come
/// from this table.
/// What `udb cluster` does.
const CLUSTER: &[Command] = &[Command::new(
    "check",
    "[FILE]",
    "Compare each server's replication with the schema's cluster block",
)
.notes(&[
    "Only reads. Prints the reading with every difference and exits 1 when a declared standby,",
    "slot, parameter or publication is not as the schema says. For deploy pipelines and alerts.",
])];

/// What `udb outbox` does.
const OUTBOX: &[Command] = &[
    Command::new(
        "drain",
        "[FILE] [--watch]",
        "Make the redis writes that committed actions queued",
    )
    .flags(&[("--watch", "Keep draining, once a second, until stopped")])
    .notes(&[
        "A generated client drains after each action. This makes what a client that died, or a",
        "Redis that was down, left queued. Exits 1 when a write cannot be made; it stays queued.",
    ]),
    Command::new(
        "status",
        "[FILE]",
        "Show how many redis writes wait in the outbox, and the ones that failed",
    ),
];

/// What `udb migrate` does.
const MIGRATE: &[Command] = &[
    Command::new(
        "dev",
        "[FILE] [--name NAME] [--create-only] [--accept-data-loss]",
        "Write the migration that takes the files to FILE, and apply it",
    )
    .flags(&[
        (
            "--name NAME",
            "Name of the new migration (default migration)",
        ),
        ("--create-only", "Write the file without applying it"),
        ("--accept-data-loss", "Write a migration that can lose data"),
    ])
    .notes(&[
        "Applies the pending files first. The new one is planned in a shadow database, made on",
        "the same server and dropped afterwards, so it follows from the files alone.",
    ]),
    Command::new(
        "deploy",
        "[FILE] [--no-cluster]",
        "Apply the migration files not yet applied",
    )
    .flags(&[(
        "--no-cluster",
        "Skip the datasource's cluster block: no check, no setting, no slot",
    )])
    .notes(&[
        "With a cluster block in the schema, deploy does for it what push does: it verifies",
        "the cluster and refuses on a difference before anything changes, runs what cannot be",
        "in a transaction first, then the files, then the database settings and publications.",
    ]),
    Command::new(
        "status",
        "[FILE]",
        "List the migrations: applied, pending or changed",
    )
    .notes(&["Exits 1 unless every migration is applied and unchanged. Only reads."]),
    Command::new(
        "resolve",
        "[FILE] --applied NAME | --rolled-back NAME",
        "Record a migration as applied, or forget that it was",
    )
    .flags(&[
        (
            "--applied NAME",
            "Record NAME as applied without running it",
        ),
        (
            "--rolled-back NAME",
            "Forget NAME was applied, so it runs again",
        ),
    ]),
    Command::new(
        "reset",
        "[FILE] --accept-data-loss",
        "Drop everything in the database and apply every migration",
    )
    .flags(&[("--accept-data-loss", "Required: reset deletes all data")]),
];

static APP: App = App {
    bin: "udb",
    logo: "UNIFIED DB\nORM",
    name: "Unified DB ORM",
    tagline: "one schema language for every database · PostgreSQL and Redis today",
    version: env!("CARGO_PKG_VERSION"),
    commands: &[
        Command::new(
            "validate",
            "[FILE]",
            "Check a schema file for its datasources without connecting",
        )
        .notes(&["A redis datasource is checked too."]),
        Command::new(
            "format",
            "[FILE]",
            "Rewrite a schema file with standard spacing",
        )
        .notes(&["Comments are kept."]),
        Command::new(
            "lsp",
            "",
            "Serve the Language Server Protocol on stdin and stdout",
        ),
        Command::new(
            "info",
            "",
            "Show the server version and optional capabilities",
        ),
        Command::new("diff", "[FILE]", "Print the SQL that push would run")
            .flags(&[
                (
                    "--tenant NAME",
                    "Cover one tenant as well as the shared tables",
                ),
                (
                    "--all-tenants",
                    "Cover every tenant as well as the shared tables",
                ),
                (
                    "--no-cluster",
                    "Leave the datasource's cluster block out of what is printed",
                ),
            ])
            .notes(&[
                TENANT_ONE,
                TENANT_ALL,
                "With a cluster block: which of its parts a push would apply and which only verify,",
                "what would refuse the push, and its statements. Nothing is changed.",
            ]),
        Command::new(
            "push",
            "[FILE] [--accept-data-loss] [--prune]",
            "Make the database match FILE in one transaction",
        )
        .flags(&[
            ("--accept-data-loss", "Run a push that can lose data"),
            (
                "--prune",
                "Also drop what the database has and FILE does not",
            ),
            (
                "--no-cluster",
                "Skip the datasource's cluster block: no check, no setting, no slot",
            ),
            (
                "--tenant NAME",
                "Cover one tenant as well as the shared tables",
            ),
            (
                "--all-tenants",
                "Cover every tenant as well as the shared tables",
            ),
        ])
        .examples(&[
            "udb diff schema.udb",
            "udb push schema.udb",
            "udb push schema.udb --tenant acme",
        ])
        .notes(&[
            TENANT_ONE,
            TENANT_ALL,
            "Each datasource is its own database: one transaction and one history each.",
        ]),
        Command::new(
            "partitions",
            "[FILE] [--accept-data-loss]",
            "Make the range partitions the date now needs",
        )
        .flags(&[
            ("--accept-data-loss", "Also drop partitions older than keep"),
            (
                "--tenant NAME",
                "Cover one tenant as well as the shared tables",
            ),
            (
                "--all-tenants",
                "Cover every tenant as well as the shared tables",
            ),
        ])
        .notes(&["Safe to run from cron.", TENANT_ONE, TENANT_ALL]),
        Command::new(
            "cluster",
            "check [FILE]",
            "Check each server's replication against the schema's cluster block",
        )
        .subcommands(CLUSTER)
        .examples(&["udb cluster check schema.udb"]),
        Command::new(
            "outbox",
            "drain|status [FILE]",
            "Make, or show, the redis writes that actions queued in PostgreSQL",
        )
        .subcommands(OUTBOX)
        .examples(&["udb outbox status schema.udb", "udb outbox drain schema.udb --watch"]),
        Command::new(
            "migrate",
            "dev|deploy|status|resolve|reset [FILE]",
            "Write and apply migration files kept beside FILE",
        )
        .subcommands(MIGRATE)
        .examples(&[
            "udb migrate dev schema.udb --name add_orders",
            "udb migrate deploy schema.udb",
            "udb migrate status schema.udb",
        ])
        .notes(&[
            "Files live in migrations/<datasource>/<timestamp>_<name>/migration.sql beside FILE.",
            "Each runs in one transaction and is recorded with its checksum. PostgreSQL only.",
            "@@tenant, range-partitioned and @@shard models are refused: use push for those.",
        ]),
        Command::new(
            "tenants",
            "",
            "List the tenants: schemas t_<tenant> made by push --tenant",
        ),
        Command::new(
            "advise",
            "[FILE] [--json]",
            "Propose partitions and tenant schemas",
        )
        .flags(&[("--json", "Print the advice as JSON")])
        .notes(&[
            "Reads the schema file and, with a URL, the database's own statistics. Only reads.",
        ]),
        Command::new(
            "explain",
            "[FILE] [ROUTINE] [--json]",
            "Show what a routine becomes: its call, its statements, the text pushed",
        )
        .flags(&[("--json", "Print it as JSON")])
        .notes(&[
            "Reads the schema file alone: nothing is connected to and nothing is measured.",
            "Without ROUTINE, one line for each function, procedure, trigger and action. With it,",
            "how a client runs it and in how many round trips, each statement that reaches the",
            "data, and the SQL or Lua that push loads. A redis query is shown with the key, unique",
            "value or index the library takes and the commands that runs; a PostgreSQL statement",
            "is planned by the server when it runs.",
        ])
        .examples(&["udb explain schema.udb", "udb explain schema.udb payOrder"]),
        Command::new(
            "stats",
            "[FILE] [--json]",
            "Show what each datasource's server reports about itself",
        )
        .flags(&[("--json", "Print the readings as JSON")])
        .examples(&[
            "udb stats schema.udb",
            "udb stats schema.udb --datasource tasks --json",
        ])
        .notes(&[
            "PostgreSQL: connections, transactions, cache hits, sizes, replicas, tables and, with",
            "pg_stat_statements installed, the slowest statements. Redis: memory, clients, commands, keys.",
            "Only reads. The host's own CPU, memory and disk are not visible to a database connection.",
        ]),
        Command::new(
            "studio",
            "[FILE]",
            "Open the web Studio on every datasource of the schema",
        )
        .flags(&[
            ("--port PORT", "Studio port (default 5555; 0 chooses a free port)"),
            ("--open", "Also open the address in the browser"),
        ])
        .examples(&["udb studio schema.udb", "udb studio schema.udb --port 0 --open"])
        .notes(&[
            "Browse tables and keys, run SQL or Redis commands, and watch each server's statistics.",
            "Each datasource reads its URL from the variable its url env(\"NAME\") names.",
            "Serves 127.0.0.1 only, with no sign-in: any program on this machine can use it while it runs. Needs Bun.",
        ]),
        Command::new("_studio-session", "FILE", "Answer the Studio's requests on stdin").hidden(),
        Command::new(
            "generate",
            "[FILE]",
            "Write the clients the file's generator blocks name",
        )
        .flags(&[
            (
                "--upgrade-runtime",
                "Also replace runtime and adapter files nobody edited",
            ),
            (
                "--yes",
                "With --upgrade-runtime: replace edited ones too, keeping FILE.bak",
            ),
            ("--out DIR", "Write only a typed Go client into DIR"),
            (
                "--package NAME",
                "With --out: the Go package name (default db)",
            ),
        ])
        .examples(&[
            "udb generate schema.udb",
            "udb generate schema.udb --upgrade-runtime",
            "udb generate schema.udb --out ./db --package store",
        ])
        .notes(&[
            "Generators: go, typescript, mermaid, drawio.",
            "Each writes into its output directory, relative to FILE.",
            "The runtime and adapter files beside the clients are written once and are then yours.",
        ]),
        Command::new(
            "diagram",
            "[FILE] --format mermaid|drawio --out DIR",
            "Write diagrams of the schema into DIR",
        )
        .flags(&[
            (
                "--format FORMAT",
                "mermaid (one .mmd file each) or drawio (schema.drawio, a page each)",
            ),
            ("--out DIR", "Directory to write into"),
            (
                "--diagrams LIST",
                "er, class, usecase, sequence; comma separated (default all)",
            ),
        ])
        .examples(&["udb diagram schema.udb --format mermaid --out docs --diagrams er,class"])
        .notes(&["A generator block named mermaid or drawio does the same from generate."]),
        Command::new(
            "completions",
            "bash|zsh|fish",
            "Print a shell completion script",
        )
        .subcommands(SHELLS)
        .examples(&[
            "udb completions zsh > \"${fpath[1]}/_udb\"",
            "udb completions bash > ~/.local/share/bash-completion/completions/udb",
            "udb completions fish > ~/.config/fish/completions/udb.fish",
            "source <(udb completions zsh)",
        ])
        .notes(&["Start a new shell after installing. The last example loads it for one session."]),
        Command::new("help", "[command]", "Show help for a command"),
    ],
    flags: &[
        (
            "--url URL",
            "Connection URL; else the datasource's url env(\"NAME\"), else DATABASE_URL",
        ),
        (
            "--datasource NAME",
            "With several datasources: the one to cover (--url needs it)",
        ),
        ("-h, --help", "Show this help"),
        ("-V, --version", "Print version"),
    ],
    examples: &[
        "udb validate schema.udb",
        "udb push schema.udb --url postgres://localhost/app",
        "udb generate schema.udb",
    ],
    exit_codes: &[
        ("0", "Command completed"),
        (
            "1",
            "Command failed: invalid schema, database error, refused data loss",
        ),
        ("2", "Usage error: unknown command, bad flag, missing value"),
    ],
};

/// A wrong command line for a command the table knows.
fn usage(message: impl Into<String>) -> Box<dyn std::error::Error> {
    UsageError(message.into()).into()
}

/// A schema file, its schema, and the parts of it PostgreSQL holds: one per postgresql
/// datasource, or the one `only` names (`udb::parts`), each checked. `one_url` says --url
/// was given, which names a single database.
fn load(
    path: &str,
    only: Option<&str>,
    one_url: bool,
) -> Result<(String, udb_schema::Schema, Vec<udb_schema::Schema>)> {
    let source = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let schema =
        udb_schema::parse_at(&source, Path::new(path)).map_err(|e| format!("{path}:{e}"))?;
    let parts = udb::parts(&schema, only).map_err(|e| format!("{path}: {e}"))?;
    for part in &parts {
        desired(part).map_err(|e| format!("{path}: {e}"))?;
    }
    // With several datasources DATABASE_URL would name none of them in particular.
    if let (true, false, Some(d)) = (
        schema.datasources.len() > 1,
        one_url,
        parts
            .iter()
            .filter_map(|p| p.datasource())
            .find(|d| d.url_env.is_none()),
    ) {
        return Err(format!(
            "{path}: datasource `{}` needs `url env(\"NAME\")`: the schema has several, so DATABASE_URL names none of them",
            d.name
        )
        .into());
    }
    if one_url && parts.len() > 1 {
        return Err(format!(
            "{path}: --url names one database and the schema has {} PostgreSQL datasources; add --datasource NAME",
            parts.len()
        )
        .into());
    }
    Ok((source, schema, parts))
}

/// `load` for a command that needs a database: a schema with nothing for PostgreSQL is refused.
fn load_parts(
    path: &str,
    only: Option<&str>,
    one_url: bool,
) -> Result<(String, Vec<udb_schema::Schema>)> {
    let (source, _, parts) = load(path, only, one_url)?;
    if parts.is_empty() {
        return Err(format!("{path}: the schema has no postgresql datasource").into());
    }
    Ok((source, parts))
}

/// Says which datasource the output that follows is for, when the schema has several parts.
fn heading(parts: &[udb_schema::Schema], part: &udb_schema::Schema) {
    if let (true, Some(d)) = (parts.len() > 1, part.datasource()) {
        println!("-- datasource {}", d.name);
    }
}

/// The parts of `schema` a client generator holds: the datasources its `datasources` option
/// lists, else all of them; the whole schema when it declares none.
fn selected(schema: &udb_schema::Schema, list: Option<&str>) -> Result<Vec<udb_schema::Schema>> {
    let names: Vec<&str> = match list {
        Some(list) => list
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .collect(),
        None if schema.datasources.is_empty() => return Ok(vec![schema.clone()]),
        None => schema.datasources.iter().map(|d| d.name.as_str()).collect(),
    };
    let mut parts = Vec::new();
    for name in names {
        if !schema.datasources.iter().any(|d| d.name == name) {
            return Err(format!("datasources: the schema declares no datasource `{name}`").into());
        }
        let mut part = schema.narrow(name);
        // With rules checked by the clients, each gets the rules compiled to SQL.
        if part.datasource().is_some_and(|d| d.rules.client()) {
            part.client_rules = udb::access::client_rules(&part)?;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("datasources: name at least one datasource".into());
    }
    Ok(parts)
}

/// The redis parts of the schema at `path` that a push or diff covers, and whether the
/// command's PostgreSQL side runs: it does not when `only` names a redis datasource or the
/// schema has no postgresql one. With `--url` and no `--datasource`, the URL names the
/// PostgreSQL database, so a redis datasource beside it is skipped and said.
fn redis_parts(
    path: &str,
    only: Option<&str>,
    one_url: bool,
) -> Result<(Vec<udb_schema::Schema>, bool)> {
    let source = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let schema =
        udb_schema::parse_at(&source, Path::new(path)).map_err(|e| format!("{path}:{e}"))?;
    schema.validate().map_err(|e| format!("{path}: {e}"))?;
    let redis = |d: &udb_schema::Datasource| match d.provider {
        udb_schema::Provider::Redis => true,
        udb_schema::Provider::Postgresql => false,
    };
    let named = schema
        .datasources
        .iter()
        .any(|d| redis(d) && only == Some(d.name.as_str()));
    let postgres =
        !named && (schema.datasources.is_empty() || schema.datasources.iter().any(|d| !redis(d)));
    let mut parts = Vec::new();
    for d in schema.datasources.iter().filter(|d| redis(d)) {
        if only.is_some_and(|name| name != d.name) {
            continue;
        }
        if one_url && postgres {
            eprintln!(
                "note: datasource {0} (redis) is skipped: --url names the PostgreSQL database; add --datasource {0}",
                d.name
            );
            continue;
        }
        parts.push(schema.narrow(&d.name));
    }
    Ok((parts, postgres))
}

/// `udb push` and `udb diff` for one redis datasource: check the server, compare the file
/// with what the last push recorded, and (unless `dry`) run the steps and record them.
fn push_redis(
    part: &udb_schema::Schema,
    url: &str,
    source: &str,
    (prune, accept, dry): (bool, bool, bool),
) -> Result<()> {
    let name = part.datasource().map_or("", |d| d.name.as_str());
    println!("-- datasource {name} (redis)");
    let mut server = udb::backend::Redis::connect(url)?;
    server.check(part)?;
    let mut redis = server.0;
    let recorded = udb::redis_push::recorded(&mut redis)?;
    let lib = udb::redis_fn::name(name);
    let loaded = udb::redis_push::loaded(&mut redis, &lib)?;
    let interrupted = redis.command(&["HEXISTS", udb::redis_push::META, "building"])?
        == udb::redis::Reply::Int(1);
    let plan = udb::redis_push::plan(part, &recorded, loaded.as_deref(), interrupted, prune)?;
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
    let removed = udb::redis_push::apply(&mut redis, &plan, &lib, source)?;
    println!("applied {} steps, removed {removed} keys", steps.len());
    Ok(())
}

fn is_redis(part: &udb_schema::Schema) -> bool {
    part.datasource()
        .is_some_and(|d| d.provider == udb_schema::Provider::Redis)
}

/// Tenant schemas the database has, as tenant names.
fn tenants(client: &mut impl postgres::GenericClient) -> Result<Vec<String>> {
    let state = introspect::state(client)?;
    Ok(state
        .schemas
        .iter()
        .filter_map(|s| s.strip_prefix("t_").map(str::to_string))
        .collect())
}

/// Writes generated files into `dir`. Only a file this tool wrote, which starts with the
/// `@generated` marker in its first line, is replaced; checking all first means nothing is half written.
fn write_generated(dir: &Path, files: Vec<(String, String)>, gofmt: bool) -> Result<()> {
    for (name, _) in &files {
        let target = dir.join(name);
        let generated = |text: String| {
            text.lines()
                .next()
                .is_some_and(|l| l.contains("@generated"))
        };
        if target.exists() && !generated(fs::read_to_string(&target)?) {
            return Err(format!(
                "{} exists and was not generated; refusing to replace it",
                target.display()
            )
            .into());
        }
    }
    fs::create_dir_all(dir)?;
    for (name, content) in files {
        let target = dir.join(name);
        fs::write(&target, content)?;
        if gofmt {
            // Standard formatting when gofmt is installed; the code compiles either way.
            let _ = std::process::Command::new("gofmt")
                .arg("-w")
                .arg(&target)
                .status();
        }
        println!("wrote {}", target.display());
    }
    Ok(())
}

/// The diagram files for a schema: `format` is mermaid or drawio, `list` the diagrams wanted.
fn diagrams(
    schema: &udb_schema::Schema,
    format: &str,
    list: Option<&str>,
) -> Result<Vec<(String, String)>> {
    use udb_schema::diagram::{Format, Kind, generate, kinds};
    let format =
        Format::named(format).ok_or(format!("unknown format `{format}`; use mermaid or drawio"))?;
    let kinds = match list {
        Some(list) => kinds(list)?,
        None => Kind::ALL.to_vec(),
    };
    let files = generate(schema, format, &kinds).map_err(|e| e.to_string())?;
    Ok(files.into_iter().map(|f| (f.path, f.body)).collect())
}

/// Places the runtime and adapter files the user owns, saying what happened to each.
fn place_owned(
    dir: &Path,
    files: &[udb_schema::owned::File],
    upgrade: bool,
    replace: bool,
) -> Result<()> {
    use udb_schema::owned::Placed;
    let mut edited = false;
    for (path, placed) in udb_schema::owned::place(dir, files, upgrade, replace)? {
        let what = match placed {
            Placed::Written => "wrote",
            Placed::Kept | Placed::Current => continue,
            Placed::Upgraded => "upgraded",
            Placed::Replaced => "replaced (your copy is beside it as .bak)",
            Placed::Edited => {
                edited = true;
                "kept, edited since it was written"
            }
        };
        println!("{what} {}", path.display());
    }
    if edited {
        println!("rerun with --upgrade-runtime --yes to replace the edited files too");
    }
    Ok(())
}

/// Plans and applies, in one transaction, each target in turn: the shared tables (`None`) or a
/// tenant. Each plan is made against the database as the earlier ones left it, so shared
/// changes run once. The whole run is recorded, with the schema file, in the migration history.
/// The ledger: one row per push, and one per cluster step made outside a push's transaction.
fn ledger(client: &mut impl postgres::GenericClient, sql: &str, source: &str) -> Result<()> {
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
fn standby_checks(schema: &udb_schema::Schema, notes: &mut Vec<String>) -> Vec<String> {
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
            .and_then(|mut client| udb::cluster::read(&mut client, None));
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
fn cluster_steps(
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
fn subscribes(part: &udb_schema::Schema) -> bool {
    (part.datasource().and_then(|d| d.cluster.as_ref()))
        .is_some_and(|c| !c.subscriptions.is_empty())
}

/// The subscriptions of a datasource, once every datasource's tables and publications are
/// there: each one in `create` is created, and one that exists is refreshed when a mirror
/// table is not yet among the tables it receives. Neither can run in a transaction; each is
/// recorded on its own. The publisher's address is read from the environment, sent in that
/// one statement and recorded as the variable's name: it is never printed or stored by udb.
/// PostgreSQL itself keeps it in the subscriber's catalog, readable by superusers.
fn subscriptions(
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
                    udb::ident(name),
                    udb::ident(&subscription.publication)
                )
            };
            client
                .batch_execute(&statement(&udb::literal(&address)))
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
                udb::ident(name)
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
fn cluster_plan(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    prune: bool,
) -> Result<Option<(Vec<String>, udb::cluster::Steps)>> {
    let Some(cluster) = schema.datasource().and_then(|d| d.cluster.as_ref()) else {
        return Ok(None);
    };
    let modes = udb::cluster::modes(client, schema, cluster)?;
    let declared = udb::cluster::declared(schema, cluster)?;
    let status = udb::cluster::read(client, Some(&declared))?;
    let database: String = client
        .query_one("SELECT current_database()::text", &[])?
        .get(0);
    let mut steps = udb::cluster::steps(&status, cluster, &modes, &database, &declared, prune);
    steps
        .refused
        .extend(standby_checks(schema, &mut steps.notes));
    // A value already in the server's file waits for its restart; it is not written again.
    let written = udb::cluster::written(client);
    let waiting = |step: &String| {
        written.iter().any(|(name, value)| {
            *step
                == format!(
                    "ALTER SYSTEM SET {} = {}",
                    udb::ident(name),
                    udb::literal(value)
                )
        })
    };
    steps.outside.retain(|step| !waiting(step));
    if steps.outside == ["SELECT pg_reload_conf()"] {
        steps.outside.clear();
    }
    Ok(Some((udb::cluster::mode_lines(cluster, &modes), steps)))
}

/// After a push: which parameters wait for a restart, which a push never makes.
fn cluster_report(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    skip: bool,
) -> Result<()> {
    let Some(declared) = udb::cluster::declared_of(schema)?.filter(|_| !skip) else {
        return Ok(());
    };
    let status = udb::cluster::read(client, Some(&declared))?;
    for setting in status.settings.iter().filter(|s| s.pending_restart) {
        println!(
            "restart needed: {} (set \"{}\"); udb never restarts a server",
            setting.name, setting.set
        );
    }
    Ok(())
}

fn commit(
    client: &mut postgres::Client,
    schema: &udb_schema::Schema,
    source: &str,
    targets: &[Option<String>],
    extra: &[String],
    mut make: impl FnMut(&udb::State, &udb::State) -> Result<diff::Plan>,
) -> Result<()> {
    let mut transaction = client.transaction()?;
    let mut applied = Vec::new();
    for target in targets {
        let wanted = udb::desired_for(schema, target.as_deref())?;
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

/// Where a schema file is looked for when a command names none, in the directory the
/// command runs in: the file itself, or kept with its migrations in a folder of its own.
const SCHEMA_FILES: [&str; 2] = ["schema.udb", "udb/schema.udb"];

/// The schema file of `dir` for a command that named none. Two candidates are refused
/// rather than chosen between: a push must not land on the file that was not meant.
fn default_schema(dir: &Path) -> Result<String> {
    let found: Vec<&str> = SCHEMA_FILES
        .into_iter()
        .filter(|file| dir.join(file).is_file())
        .collect();
    match found.as_slice() {
        [file] => Ok(file.to_string()),
        [] => Err(usage(format!(
            "no schema file: name one, or keep it at {} or {}",
            SCHEMA_FILES[0], SCHEMA_FILES[1]
        ))),
        _ => Err(usage(format!(
            "both {} and {} exist: name the one to use",
            SCHEMA_FILES[0], SCHEMA_FILES[1]
        ))),
    }
}

fn run(args: &[String]) -> Result<()> {
    let style = Style::for_stdout();
    if let Some(text) = APP.builtin(&style, args)? {
        cli::emit(&text);
        return Ok(());
    }
    let missing = |flag: &str| usage(format!("{flag} needs a value"));
    let (mut url, mut flags, mut words) = (None, Vec::new(), Vec::new());
    let (mut out, mut package, mut tenant) = (None, "db".to_string(), None);
    let (mut format, mut wanted, mut only) = (None, None, None);
    let mut port = None;
    let (mut name, mut applied, mut rolled_back) = (None, None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--out" => out = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--package" => package = args.next().ok_or_else(|| missing(arg))?.clone(),
            "--format" => format = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--diagrams" => wanted = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--tenant" => tenant = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--datasource" => only = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--port" => port = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--name" => name = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--applied" => applied = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--rolled-back" => rolled_back = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            flag if flag.starts_with("--") => flags.push(flag),
            word => words.push(word),
        }
    }
    // The connection URL: --url, else the variable the schema's datasource names, else
    // DATABASE_URL.
    let url_for = |schema: Option<&udb_schema::Schema>| -> Result<String> {
        if let Some(url) = &url {
            return Ok(String::clone(url));
        }
        let named = schema
            .and_then(|s| s.datasource())
            .and_then(|d| d.url_env.as_deref());
        let var = named.unwrap_or("DATABASE_URL");
        env::var(var).map_err(|_| match named {
            Some(var) => format!(
                "the datasource reads the URL from {var}, which is not set; set it or pass --url"
            )
            .into(),
            None => "no --url or DATABASE_URL".into(),
        })
    };
    // Connects, and refuses a server older than 17 or one the schema's datasource does not list.
    let connect = |schema: Option<&udb_schema::Schema>| -> Result<postgres::Client> {
        let mut server = udb::backend::Postgres::connect(&url_for(schema)?)?;
        if let Some(schema) = schema {
            server.check(schema)?;
        }
        Ok(server.client)
    };
    let (only, one_url) = (only.as_deref(), url.is_some());
    let allowed: &[&str] = match words.first() {
        Some(&"push") => &[
            "--accept-data-loss",
            "--prune",
            "--all-tenants",
            "--no-cluster",
        ],
        Some(&"partitions") => &["--accept-data-loss", "--all-tenants"],
        Some(&"diff") => &["--all-tenants", "--no-cluster"],
        Some(&"migrate") => &["--create-only", "--accept-data-loss", "--no-cluster"],
        Some(&("advise" | "stats" | "explain")) => &["--json"],
        // --no-open was the flag while opening was the default; it is still accepted.
        Some(&"studio") => &["--open", "--no-open"],
        Some(&"generate") => &["--upgrade-runtime", "--yes"],
        Some(&"outbox") => &["--watch"],
        _ => &[],
    };
    let tenant_ok = matches!(words.first(), Some(&("push" | "partitions" | "diff")));
    let all = flags.contains(&"--all-tenants");
    let command = words.first().copied().unwrap_or_default();
    if let Some(flag) = flags.iter().find(|flag| !allowed.contains(flag)) {
        return Err(usage(format!("{command} does not take {flag}")));
    }
    if tenant.is_some() && (!tenant_ok || all) {
        return Err(usage(match all {
            true => "--tenant and --all-tenants cannot be combined".to_string(),
            false => format!("{command} does not take --tenant"),
        }));
    }
    if let Some(tenant) = &tenant {
        udb::tenant_schema(tenant)?;
    }
    // Which plans a command makes: the shared tables, one tenant, or all of them.
    let targets = |client: &mut postgres::Client| -> Result<Vec<Option<String>>> {
        Ok(match (all, &tenant) {
            (true, _) => std::iter::once(None)
                .chain(tenants(client)?.into_iter().map(Some))
                .collect(),
            (false, Some(t)) => vec![Some(t.clone())],
            (false, None) => vec![None],
        })
    };
    // A command that reads a schema finds the file itself when none is named.
    let found;
    let unnamed = match words.as_slice() {
        [command] => matches!(
            *command,
            "generate"
                | "diagram"
                | "validate"
                | "format"
                | "diff"
                | "advise"
                | "explain"
                | "stats"
                | "studio"
                | "push"
                | "partitions"
        ),
        ["migrate", action] => {
            matches!(*action, "dev" | "deploy" | "status" | "resolve" | "reset")
        }
        ["cluster", "check"] => true,
        ["outbox", "drain" | "status"] => true,
        _ => false,
    };
    if unnamed {
        found = default_schema(Path::new("."))?;
        // Said aloud, so it is plain which file a push or a migration is about.
        eprintln!("schema: {found}");
        words.push(&found);
    }
    match words.as_slice() {
        ["generate", file] => {
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let schema = udb_schema::parse_at(&source, Path::new(file))
                .map_err(|e| format!("{file}:{e}"))?;
            // --out picks one Go client by hand; otherwise every generator block runs.
            type Job = (
                String,
                PathBuf,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
            );
            let jobs: Vec<Job> = match out {
                Some(out) => vec![(
                    "go".into(),
                    PathBuf::from(out),
                    package,
                    None,
                    None,
                    only.map(str::to_string),
                )],
                None if schema.generators.is_empty() => {
                    return Err(format!(
                        "{file}: no generator block; add one, such as generator go {{ output \"./db\" }}, or pass --out"
                    )
                    .into());
                }
                None => {
                    let base = Path::new(file).parent().unwrap_or(Path::new("."));
                    schema
                        .generators
                        .iter()
                        .map(|g| {
                            let package = g
                                .options
                                .get("package")
                                .cloned()
                                .unwrap_or_else(|| "db".into());
                            (
                                g.provider.clone(),
                                base.join(g.output.trim_start_matches("./")),
                                package,
                                g.options.get("adapters").cloned(),
                                g.options.get("diagrams").cloned(),
                                g.options.get("datasources").cloned(),
                            )
                        })
                        .collect()
                }
            };
            let (upgrade, replace) = (
                flags.contains(&"--upgrade-runtime"),
                flags.contains(&"--yes"),
            );
            for (provider, dir, package, adapters, list, sources) in jobs {
                let diagram = udb_schema::DIAGRAM_PROVIDERS.contains(&provider.as_str());
                if diagram && sources.is_some() {
                    return Err(format!(
                        "{file}: generator {provider}: `datasources` picks what a client holds; a diagram draws the whole schema"
                    )
                    .into());
                }
                // A client holds the models of the datasources it names, each as its own part.
                let mut parts = match diagram {
                    true => Vec::new(),
                    false => selected(&schema, sources.as_deref())
                        .map_err(|e| format!("{file}: generator {provider}: {e}"))?,
                };
                // A datasource with a cluster block gets the status call: the one statement
                // every reader of the cluster sends, rendered here and embedded.
                for part in &mut parts {
                    if let Some(declared) = udb::cluster::declared_of(part)? {
                        part.cluster_status_sql = Some(udb::cluster::status_sql(Some(&declared)));
                    }
                }
                // A Go client holds one datasource: a PostgreSQL database, or a Redis server.
                let one = || match parts.as_slice() {
                    [part] => Ok(part),
                    _ => Err(format!(
                        "{file}: the {provider} client holds one datasource; name it with `datasources \"NAME\"`"
                    )),
                };
                let files: Vec<(String, String)> = match provider.as_str() {
                    "go" => match is_redis(one()?) {
                        true => udb::go_redis::generate(one()?, &package),
                        false => udb::go::generate(one()?, &package),
                    }
                    .map_err(|e| format!("{file}: {e}"))?
                    .into_iter()
                    .map(|(name, content)| (name.to_string(), content))
                    .collect(),
                    // One client file for one datasource; for several, one each and
                    // `unified_db.ts`, which opens them together.
                    "typescript" => udb_schema::generate::typescript_files(&parts, "./runtime")
                        .map_err(|e| format!("{file}: {e}"))?,
                    "mermaid" | "drawio" => diagrams(&schema, &provider, list.as_deref())
                        .map_err(|e| format!("{file}: {e}"))?,
                    other => {
                        return Err(format!("{file}: unknown generator provider `{other}`; use go, typescript, mermaid or drawio").into());
                    }
                };
                use udb_schema::owned::{self, File};
                let owned_files = match provider.as_str() {
                    "go" => vec![File {
                        path: "unified_db_runtime.go".into(),
                        body: match parts.first().is_some_and(is_redis) {
                            true => udb::go_redis::runtime(&package)?,
                            false => udb::go::runtime(&package)?,
                        },
                    }],
                    "typescript" => {
                        // The default adapters are for the kinds of datasource the client has.
                        let names = adapters.unwrap_or_else(|| {
                            let mut names = Vec::new();
                            if parts.iter().any(|p| !is_redis(p)) {
                                names.extend(owned::DEFAULT_TYPESCRIPT_ADAPTERS);
                            }
                            if parts.iter().any(is_redis) {
                                names.push("node-redis");
                            }
                            names.join(",")
                        });
                        let mut all = owned::typescript_runtime();
                        if parts.iter().any(is_redis) {
                            all.push(owned::typescript_kv());
                        }
                        all.extend(
                            owned::typescript_adapters(&names)
                                .map_err(|e| format!("{file}: {e}"))?,
                        );
                        all
                    }
                    _ => Vec::new(),
                };
                write_generated(&dir, files, provider == "go")?;
                place_owned(&dir, &owned_files, upgrade, replace)?;
            }
        }
        ["diagram", file] => {
            let (Some(format), Some(out)) = (&format, &out) else {
                return Err(usage("diagram needs --format and --out"));
            };
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let schema = udb_schema::parse_at(&source, Path::new(file))
                .map_err(|e| format!("{file}:{e}"))?;
            let files =
                diagrams(&schema, format, wanted.as_deref()).map_err(|e| format!("{file}: {e}"))?;
            if files.is_empty() {
                println!("{file}: nothing to draw");
            }
            write_generated(Path::new(out), files, false)?;
        }
        ["validate", file] => {
            // The whole schema is checked; --datasource only picks what is reported.
            let (_, schema, parts) = load(file, None, false)?;
            if let Some(name) = only
                && !schema.datasources.iter().any(|d| d.name == name)
            {
                return Err(format!("{file}: the schema declares no datasource `{name}`").into());
            }
            let wanted = |d: Option<&udb_schema::Datasource>| {
                only.is_none_or(|name| d.is_some_and(|d| d.name == name))
            };
            for part in parts.iter().filter(|p| wanted(p.datasource())) {
                heading(&parts, part);
                println!("{file}: valid for PostgreSQL, {} tables", part.models.len());
            }
            // A redis datasource has no tables: its models are checked here.
            for d in schema
                .datasources
                .iter()
                .filter(|d| d.provider == udb_schema::Provider::Redis)
            {
                if wanted(Some(d)) {
                    println!(
                        "{file}: datasource {}: valid for Redis, {} models stored as keys",
                        d.name,
                        schema.narrow(&d.name).models.len()
                    );
                }
            }
        }
        ["format", file] => {
            let source = fs::read_to_string(file)?;
            fs::write(
                file,
                udb_schema::format_at(&source, Path::new(file))
                    .map_err(|e| format!("{file}:{e}"))?,
            )?;
        }
        ["lsp"] => udb_schema::lsp::serve(io::stdin().lock(), io::stdout().lock())?,
        ["info"] => {
            let mut client = introspect::connect(&url_for(None)?)?;
            let caps = introspect::caps(&mut client)?;
            println!(
                "PostgreSQL {}.{}",
                caps.version / 10_000,
                caps.version % 10_000
            );
            println!("vector extension available: {}", caps.vector);
        }
        ["diff", file] => {
            let (redis, postgres) = redis_parts(file, only, one_url)?;
            let parts = match postgres {
                true => load_parts(file, only, one_url)?.1,
                false => Vec::new(),
            };
            for part in &redis {
                push_redis(part, &url_for(Some(part))?, "", (false, false, true))?;
            }
            for schema in &parts {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                // The cluster: which capability a push would apply and which only verify,
                // what would refuse it, and its steps. Nothing is changed.
                let cluster = match flags.contains(&"--no-cluster") {
                    true => None,
                    false => cluster_plan(&mut client, schema, false)?,
                };
                let mut after = Vec::new();
                if let Some((modes, steps)) = cluster {
                    let name = schema.datasource().map_or("", |d| d.name.as_str());
                    println!("-- cluster {name}");
                    for line in modes {
                        println!("-- {line}");
                    }
                    for line in &steps.refused {
                        eprintln!("cluster: a push would be refused: {line}");
                    }
                    for note in &steps.notes {
                        eprintln!("note: {note}");
                    }
                    for step in &steps.outside {
                        println!("{step}; -- before the transaction, recorded on its own");
                    }
                    after = steps.inside;
                    let block = schema.datasource().and_then(|d| d.cluster.as_ref());
                    for subscription in block.iter().flat_map(|c| &c.subscriptions) {
                        if steps.subscribe.contains(&subscription.name) {
                            after.push(format!(
                                "CREATE SUBSCRIPTION {} CONNECTION env({}) PUBLICATION {}; -- after every datasource's transaction, recorded on its own",
                                udb::ident(&subscription.name),
                                subscription.connect_env.as_deref().unwrap_or_default(),
                                udb::ident(&subscription.publication)
                            ));
                        }
                    }
                }
                let live = introspect::state(&mut client)?;
                for target in targets(&mut client)? {
                    if let Some(t) = &target {
                        println!("-- tenant {t}");
                    }
                    let wanted = udb::desired_for(schema, target.as_deref())?;
                    let plan = diff::plan(&wanted, &live, false)?;
                    for statement in &plan.statements {
                        println!("{statement};");
                    }
                    for line in plan.destructive {
                        eprintln!("data loss: {line}");
                    }
                    for note in plan.notes {
                        eprintln!("note: {note}");
                    }
                }
                for statement in &after {
                    println!("{statement};");
                }
            }
        }
        ["explain", rest @ ..] if !rest.is_empty() && rest.len() <= 2 => {
            // `udb explain payOrder` names a routine of the schema file found here.
            let named = |word: &str| word.ends_with(".udb") || Path::new(word).is_file();
            let held;
            let (file, routine) = match rest {
                [file, routine] => (*file, Some(*routine)),
                [word] if named(word) => (*word, None),
                [routine] => {
                    held = default_schema(Path::new("."))?;
                    eprintln!("schema: {held}");
                    (held.as_str(), Some(*routine))
                }
                _ => unreachable!("one or two words"),
            };
            let (_, schema, _) = load(file, None, false)?;
            let found =
                udb::explain::explain(&schema, routine).map_err(|e| format!("{file}: {e}"))?;
            if flags.contains(&"--json") {
                let routines: Vec<_> = found.iter().map(|e| e.json()).collect();
                println!("{}", serde_json::json!({ "routines": routines }));
            } else if routine.is_some() {
                for e in &found {
                    print!("{}", e.text());
                }
            } else if found.is_empty() {
                println!("{file}: no functions, procedures, triggers or actions");
            } else {
                for e in &found {
                    println!("{}", e.line());
                }
            }
        }
        ["advise", file] => {
            let (_, parts) = load_parts(file, only, one_url)?;
            for schema in &parts {
                heading(&parts, schema);
                // Statistics when a database is named; the schema alone otherwise.
                let found = match url_for(Some(schema)) {
                    Ok(_) => {
                        let mut client = connect(Some(schema))?;
                        let live = introspect::state(&mut client)?;
                        let stats = udb::advise::stats(&mut client, &live)?;
                        Some((live, stats))
                    }
                    Err(_) => None,
                };
                let advice = udb::advise::advise(
                    schema,
                    found.as_ref().map(|f| &f.0),
                    found.as_ref().map(|f| &f.1),
                );
                match flags.contains(&"--json") {
                    true => println!("{}", serde_json::to_string_pretty(&advice)?),
                    false => print!("{}", udb::advise::text(&advice)),
                }
            }
        }
        ["stats", file] => {
            let (_, schema, _) = load(file, None, one_url)?;
            if let Some(name) = only
                && !schema.datasources.iter().any(|d| d.name == name)
            {
                return Err(format!("{file}: the schema declares no datasource `{name}`").into());
            }
            if one_url && only.is_none() && schema.datasources.len() > 1 {
                return Err(format!(
                    "{file}: --url names one server and the schema has {} datasources; add --datasource NAME",
                    schema.datasources.len()
                )
                .into());
            }
            // A schema without a datasource block is one PostgreSQL database.
            let sources: Vec<(String, udb_schema::Schema)> = match schema.datasources.is_empty() {
                true => vec![("default".into(), schema.clone())],
                false => schema
                    .datasources
                    .iter()
                    .filter(|d| only.is_none_or(|name| d.name == name))
                    .map(|d| (d.name.clone(), schema.narrow(&d.name)))
                    .collect(),
            };
            let mut readings = Vec::new();
            for (name, part) in &sources {
                let part = (!schema.datasources.is_empty()).then_some(part);
                // A schema without a datasource block is PostgreSQL's.
                let provider = (part.and_then(|p| p.datasource()))
                    .map_or(udb_schema::Provider::Postgresql, |d| d.provider);
                let declared = part.unwrap_or(&schema);
                let sample = (udb::backend::connect(provider, &url_for(part)?))
                    .and_then(|mut server| {
                        // A PostgreSQL server the datasource does not list is refused; a
                        // Redis server is read whatever it is, as before.
                        if provider == udb_schema::Provider::Postgresql && part.is_some() {
                            server.check(declared)?;
                        }
                        server.stats(declared)
                    })
                    .map_err(|e| format!("datasource {name}: {e}"))?;
                readings.push((name, sample));
            }
            match flags.contains(&"--json") {
                true => {
                    let all: Vec<_> = readings
                        .iter()
                        .map(|(name, sample)| serde_json::json!({"datasource": name, "stats": sample}))
                        .collect();
                    println!("{}", serde_json::to_string_pretty(&all)?);
                }
                false => {
                    for (name, sample) in &readings {
                        println!("datasource {name}");
                        print!("{}", udb::stats::text(sample));
                    }
                }
            }
        }
        ["studio", file] => {
            let port = match port.as_deref().map(str::parse::<u16>) {
                None => 5555,
                Some(Ok(port)) => port,
                Some(Err(_)) => return Err(usage("--port is a number from 0 to 65535")),
            };
            udb::studio::launch(file, port, flags.contains(&"--open"))?;
        }
        ["_studio-session", file] => {
            udb::studio::serve(file, io::stdin().lock(), io::stdout().lock())?;
        }
        ["tenants"] => {
            for tenant in tenants(&mut connect(None)?)? {
                println!("{tenant}");
            }
        }
        // Each datasource is its own database: one transaction and one history each, in the
        // order the schema declares them. A later one failing leaves the earlier ones applied.
        ["push", file] => {
            let (redis, postgres) = redis_parts(file, only, one_url)?;
            let (source, parts) = match postgres {
                true => load_parts(file, only, one_url)?,
                false => (fs::read_to_string(file)?, Vec::new()),
            };
            let (prune, accept) = (
                flags.contains(&"--prune"),
                flags.contains(&"--accept-data-loss"),
            );
            let skip = flags.contains(&"--no-cluster");
            // A datasource that subscribes goes first: its mirror tables, and a column added
            // to one, are there before the publisher sends rows of that shape. Its
            // subscriptions are made last, once every datasource's tables and publications
            // exist.
            let mut order: Vec<&udb_schema::Schema> = parts.iter().collect();
            order.sort_by_key(|part| !subscribes(part));
            let mut later = Vec::new();
            for schema in order {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let targets = targets(&mut client)?;
                // The cluster is verified before anything changes, and what cannot run in
                // a transaction runs before the schema's.
                let (inside, subscribe) = cluster_steps(&mut client, schema, &source, prune, skip)?;
                if subscribes(schema) && !skip {
                    later.push((schema, subscribe));
                }
                commit(
                    &mut client,
                    schema,
                    &source,
                    &targets,
                    &inside,
                    |wanted, live| {
                        let plan = diff::plan(wanted, live, prune)?;
                        if !plan.destructive.is_empty() && !accept {
                            return Err(format!(
                                "this push can lose data; pass --accept-data-loss to run it:\n  {}",
                                plan.destructive.join("\n  ")
                            )
                            .into());
                        }
                        Ok(plan)
                    },
                )?;
                cluster_report(&mut client, schema, skip)?;
            }
            for (schema, subscribe) in later {
                let mut client = connect(Some(schema))?;
                subscriptions(&mut client, schema, &source, &subscribe)?;
            }
            for part in &redis {
                let modes = (prune, accept, false);
                push_redis(part, &url_for(Some(part))?, &source, modes)?;
            }
        }
        ["outbox", action @ ("drain" | "status"), file] => {
            let (_, schema, parts) = load(file, only, one_url)?;
            // The redis datasource a queued write names, connected to when first needed.
            let mut servers: std::collections::BTreeMap<String, udb::redis::Redis> =
                std::collections::BTreeMap::new();
            let mut apply = |source: &str, function: &str, args: &[String]| -> udb::Result<()> {
                if !servers.contains_key(source) {
                    let var = (schema.datasources.iter())
                        .find(|d| d.name == source && d.provider == udb_schema::Provider::Redis)
                        .and_then(|d| d.url_env.as_deref())
                        .ok_or_else(|| {
                            format!(
                                "the schema has no redis datasource `{}` with a url",
                                udb::printable(source)
                            )
                        })?;
                    let url = env::var(var).map_err(|_| {
                        format!("datasource `{source}` reads the URL from {var}, which is not set")
                    })?;
                    servers.insert(source.to_string(), udb::redis::Redis::connect(&url)?);
                }
                let mut command = vec!["FCALL", function, "0"];
                command.extend(args.iter().map(String::as_str));
                servers
                    .get_mut(source)
                    .expect("connected")
                    .command(&command)
                    .map(|_| ())
            };
            let watch = flags.contains(&"--watch");
            loop {
                let mut stuck = Vec::new();
                for part in parts.iter().filter(|p| !p.action_models.is_empty()) {
                    heading(&parts, part);
                    let mut client = connect(Some(part))?;
                    if !udb::outbox::exists(&mut client)? {
                        println!("no outbox: push the schema first");
                        continue;
                    }
                    if *action == "status" {
                        let status = udb::outbox::status(&mut client)?;
                        let oldest = status.oldest_seconds.map_or(String::new(), |s| {
                            format!(", the oldest queued {s:.0}s ago")
                        });
                        println!("{} writes wait{oldest}", status.pending);
                        for (model, attempts, error) in &status.stuck {
                            println!(
                                "failed {attempts} times: {}: {}",
                                udb::printable(model),
                                udb::printable(error)
                            );
                        }
                        continue;
                    }
                    let (made, failed, first) = udb::outbox::drain(&mut client, &mut apply)?;
                    if made > 0 || failed > 0 || !watch {
                        println!("made {made} writes");
                    }
                    if let Some(first) = first {
                        stuck.push(format!(
                            "{failed} could not be made and stay queued; the first: {first}"
                        ));
                    }
                }
                if !watch || *action == "status" {
                    if let Some(error) = stuck.first() {
                        return Err(format!("queued redis writes: {error}").into());
                    }
                    break;
                }
                for error in &stuck {
                    eprintln!("queued redis writes: {error}");
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        ["cluster", "check", file] => {
            let (_, parts) = load_parts(file, only, one_url)?;
            let mut differs = Vec::new();
            for schema in &parts {
                let Some(declared) = udb::cluster::declared_of(schema)? else {
                    continue;
                };
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let status = udb::cluster::read(&mut client, Some(&declared))?;
                for (label, text) in udb::cluster::lines(&status) {
                    println!("{label:<18} {text}");
                }
                let mut found: Vec<String> = (status.drift.iter())
                    .filter(|d| !matches!(d.kind.as_str(), "extra" | "restart"))
                    .map(|d| format!("{}: {}", d.what, d.problem))
                    .collect();
                found.extend(standby_checks(schema, &mut Vec::new()));
                differs.extend(found);
            }
            if !differs.is_empty() {
                return Err(format!(
                    "the cluster does not match the schema:\n  {}",
                    differs.join("\n  ")
                )
                .into());
            }
        }
        ["partitions", file] => {
            let (source, parts) = load_parts(file, only, one_url)?;
            let drop = flags.contains(&"--accept-data-loss");
            for schema in &parts {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let targets = targets(&mut client)?;
                commit(
                    &mut client,
                    schema,
                    &source,
                    &targets,
                    &[],
                    |wanted, live| {
                        let plan = diff::upkeep(wanted, live, drop)?;
                        for note in &plan.notes {
                            eprintln!("note: {note}");
                        }
                        if !drop {
                            for line in &plan.destructive {
                                eprintln!("kept until --accept-data-loss: {line}");
                            }
                        }
                        Ok(plan)
                    },
                )?;
            }
        }
        // Each datasource has its own files and its own history.
        [
            "migrate",
            action @ ("dev" | "deploy" | "status" | "resolve" | "reset"),
            file,
        ] => {
            let (source, parts) = load_parts(file, only, one_url)?;
            if *action == "resolve" && parts.len() > 1 {
                return Err(usage(
                    "migrate resolve names one migration: add --datasource NAME",
                ));
            }
            let accept = flags.contains(&"--accept-data-loss");
            let mut settled = true;
            // As in a push: a datasource that subscribes first, its subscriptions last.
            let mut order: Vec<&udb_schema::Schema> = parts.iter().collect();
            order.sort_by_key(|part| !subscribes(part));
            let mut later = Vec::new();
            for schema in order {
                heading(&parts, schema);
                let dir = Path::new(file)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .join("migrations")
                    .join(schema.datasource().map_or("default", |d| d.name.as_str()));
                let mut client = connect(Some(schema))?;
                let said = match *action {
                    "dev" => migrate::dev(
                        &mut client,
                        &url_for(Some(schema))?,
                        schema,
                        &dir,
                        name.as_deref().unwrap_or("migration"),
                        flags.contains(&"--create-only"),
                        accept,
                    )?,
                    "deploy" => {
                        // The cluster is verified before anything changes, and what cannot
                        // run in a transaction runs before the files, as in a push. What
                        // can (database parameters, publications) runs after them, since a
                        // publication names tables the files create.
                        let skip = flags.contains(&"--no-cluster");
                        let (inside, subscribe) =
                            cluster_steps(&mut client, schema, &source, false, skip)?;
                        if subscribes(schema) && !skip {
                            later.push((schema, subscribe));
                        }
                        let said = migrate::deploy(&mut client, &dir)?;
                        if !inside.is_empty() && !skip {
                            let mut tx = client.transaction()?;
                            for statement in &inside {
                                tx.batch_execute(statement)?;
                            }
                            ledger(&mut tx, &inside.join(";\n"), &source)?;
                            tx.commit()?;
                            println!("cluster: applied {} statements", inside.len());
                        }
                        cluster_report(&mut client, schema, skip)?;
                        said
                    }
                    "reset" => migrate::reset(&mut client, &dir, accept)?,
                    "resolve" => {
                        let (name, applied) = match (&applied, &rolled_back) {
                            (Some(name), None) => (name, true),
                            (None, Some(name)) => (name, false),
                            _ => {
                                return Err(usage(
                                    "migrate resolve takes --applied NAME or --rolled-back NAME",
                                ));
                            }
                        };
                        migrate::resolve(&mut client, &dir, name, applied)?;
                        vec![match applied {
                            true => "recorded as applied".to_string(),
                            false => "forgotten: it will run again".to_string(),
                        }]
                    }
                    _ => {
                        let states = migrate::status(&mut client, &dir)?;
                        settled &= states.iter().all(|s| s.1 == migrate::Status::Applied);
                        match states.is_empty() {
                            true => vec!["no migrations".to_string()],
                            false => states
                                .iter()
                                .map(|(name, status)| format!("{name}  {}", status.text()))
                                .collect(),
                        }
                    }
                };
                for line in said {
                    println!("{line}");
                }
            }
            for (schema, subscribe) in later {
                let mut client = connect(Some(schema))?;
                subscriptions(&mut client, schema, &source, &subscribe)?;
            }
            if !settled {
                return Err("not every migration is applied and unchanged".into());
            }
        }
        [] => cli::emit(&APP.root_help(&style)),
        _ => {
            return Err(usage(format!("wrong arguments for {command}")));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // A wrong command line exits 2; a command that ran and failed exits 1.
            if let Some(usage) = error.downcast_ref::<UsageError>() {
                eprint!(
                    "{}",
                    APP.usage_error(&Style::for_stderr(), &usage.to_string())
                );
                return ExitCode::from(2);
            }
            // A database error's Display is only "db error"; the detail is in its source.
            let detail = error
                .downcast_ref::<postgres::Error>()
                .and_then(|e| e.as_db_error())
                .map(|db| format!("PostgreSQL: {}", db.message()));
            eprintln!("{}", detail.unwrap_or_else(|| error.to_string()));
            ExitCode::FAILURE
        }
    }
}
