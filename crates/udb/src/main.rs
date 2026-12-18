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
use udb::{desired, diff, introspect, migrate};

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

/// What `udb import` reads.
const IMPORT: &[Command] = &[Command::new(
    "prisma",
    "FILE... [--out FILE]",
    "Convert Prisma schema files (PostgreSQL) into one udb schema",
)
.flags(&[(
    "--out FILE",
    "Write the schema to FILE instead of standard output",
)])
.examples(&[
    "udb import prisma prisma/schema.prisma --out schema.udb",
    "udb import prisma schema.prisma domain.prisma > schema.udb",
])
.notes(&[
    "Every file of a multi-file Prisma schema is named. Nothing connects to a database.",
    "What udb cannot hold as Prisma's migrations made it is refused, each as file:line:col,",
    "and nothing is written. Notes on standard error say what converts but behaves otherwise.",
])];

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
            "pull",
            "[--out FILE]",
            "Write a schema file from the database at --url or DATABASE_URL",
        )
        .examples(&["udb pull --out schema.udb"])
        .notes(&[
            "Every table, key, index, default, function and trigger with an exact form is written;",
            "anything else is left out and listed as skipped, and the exit status is 2.",
            "--out names a new file; without it the schema is printed.",
        ]),
        Command::new(
            "adopt",
            "[FILE]",
            "Take over a database another tool made, marking what already matches FILE",
        )
        .examples(&["udb adopt schema.udb"])
        .notes(&[
            "What FILE declares and the database already holds, proven the same by the server, is",
            "marked as udb's, in one transaction recorded in the history. Anything that would create,",
            "drop or change an object is listed instead and nothing is changed.",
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
            (
                "--out DIR",
                "Write only one client into DIR, whatever the generator blocks say",
            ),
            (
                "--generator NAME",
                "With --out: go (the default), rust or typescript",
            ),
            (
                "--package NAME",
                "With --out: the Go package or Rust crate name (default db)",
            ),
        ])
        .examples(&[
            "udb generate schema.udb",
            "udb generate schema.udb --upgrade-runtime",
            "udb generate schema.udb --out ./db --package store",
            "udb generate schema.udb --out ./store-db --generator rust --package store_db",
        ])
        .notes(&[
            "Generators: go, rust, typescript, mermaid, drawio.",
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
            "import",
            "prisma FILE... [--out FILE]",
            "Convert another tool's schema into a udb schema",
        )
        .subcommands(IMPORT),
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
    // A redis datasource is always named: it is pushed beside the PostgreSQL ones.
    if is_redis(part) {
        let name = part.datasource().map_or("", |d| d.name.as_str());
        println!("-- datasource {name} (redis)");
    } else if let (true, Some(d)) = (parts.len() > 1, part.datasource()) {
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

fn is_redis(part: &udb_schema::Schema) -> bool {
    part.datasource()
        .is_some_and(|d| d.provider == udb_schema::Provider::Redis)
}

/// Writes generated files into `dir`. Only a file this tool wrote, which starts with the
/// `@generated` marker in its first line, is replaced; checking all first means nothing is half written.
fn write_generated(
    dir: &Path,
    files: Vec<(String, String)>,
    format: Option<&[&str]>,
) -> Result<()> {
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
        let target = dir.join(&name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, content)?;
        // rustfmt follows a crate root into its modules, the runtime the user owns among them:
        // `src/lib.rs` is written formatted and left alone.
        if let Some([formatter, arguments @ ..]) = format.filter(|_| !name.ends_with("lib.rs")) {
            // Standard formatting when the formatter is installed; the code compiles either way.
            let _ = std::process::Command::new(formatter)
                .args(arguments)
                .arg(&target)
                .stderr(std::process::Stdio::null())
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
    let mut generator = None;
    let (mut format, mut wanted, mut only) = (None, None, None);
    let mut port = None;
    let (mut name, mut applied, mut rolled_back) = (None, None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--out" => out = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
            "--package" => package = args.next().ok_or_else(|| missing(arg))?.clone(),
            "--generator" => generator = Some(args.next().ok_or_else(|| missing(arg))?.clone()),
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
    let scope = match (all, &tenant) {
        (true, _) => udb::push::Tenants::All,
        (false, Some(t)) => udb::push::Tenants::One(t.clone()),
        (false, None) => udb::push::Tenants::Shared,
    };
    let targets = |client: &mut postgres::Client| udb::push::targets(client, &scope);
    // The server a datasource's part is pushed to, whatever its engine, once it is one the
    // datasource may be applied to.
    let open = |part: &udb_schema::Schema| -> Result<Box<dyn udb::backend::Backend>> {
        let provider = (part.datasource()).map_or(udb_schema::Provider::Postgresql, |d| d.provider);
        let mut server = udb::backend::connect(provider, &url_for(Some(part))?)?;
        server.check(part)?;
        Ok(server)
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
                | "adopt"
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
            // --out picks one client by hand; otherwise every generator block runs.
            let by_hand = generator.unwrap_or_else(|| "go".into());
            if out.is_none() && by_hand != "go" {
                return Err(usage("--generator goes with --out"));
            }
            if !udb_schema::CLIENT_PROVIDERS.contains(&by_hand.as_str()) {
                return Err(usage(format!(
                    "--generator {by_hand}: use go, rust or typescript"
                )));
            }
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
                    by_hand,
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
                    // A crate: one module per datasource, and `src/lib.rs`, which names them.
                    "rust" => {
                        udb::rust::generate(&parts, &package).map_err(|e| format!("{file}: {e}"))?
                    }
                    "mermaid" | "drawio" => diagrams(&schema, &provider, list.as_deref())
                        .map_err(|e| format!("{file}: {e}"))?,
                    other => {
                        return Err(format!("{file}: unknown generator provider `{other}`; use go, rust, typescript, mermaid or drawio").into());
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
                    "rust" => {
                        udb::rust::owned(&parts, &package).map_err(|e| format!("{file}: {e}"))?
                    }
                    _ => Vec::new(),
                };
                let format: Option<&[&str]> = match provider.as_str() {
                    "go" => Some(&["gofmt", "-w"]),
                    "rust" => Some(&["rustfmt", "--edition", "2024"]),
                    _ => None,
                };
                write_generated(&dir, files, format)?;
                place_owned(&dir, &owned_files, upgrade, replace)?;
            }
        }
        ["import", "prisma", files @ ..] if !files.is_empty() => {
            let mut sources = Vec::new();
            for file in files {
                let text = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
                sources.push((file.to_string(), text));
            }
            // A message quotes the files' text: control characters are shown escaped.
            let shown = |line: &str| -> String {
                line.chars()
                    .map(|c| match c.is_control() && c != '\n' {
                        true => c.escape_default().to_string(),
                        false => c.to_string(),
                    })
                    .collect()
            };
            match udb_schema::prisma::import(&sources) {
                Ok(done) => {
                    for note in &done.notes {
                        eprintln!("{}", shown(note));
                    }
                    match &out {
                        Some(path) => {
                            fs::write(path, &done.schema).map_err(|e| format!("{path}: {e}"))?
                        }
                        None => print!("{}", done.schema),
                    }
                }
                Err(refused) => {
                    for line in &refused {
                        eprintln!("{}", shown(line));
                    }
                    return Err(format!(
                        "{} refused; nothing was written",
                        match refused.len() {
                            1 => "1 construct".to_string(),
                            n => format!("{n} constructs"),
                        }
                    )
                    .into());
                }
            }
        }
        ["import", ..] => {
            return Err(usage(
                "import needs a format and files: udb import prisma FILE... [--out FILE]",
            ));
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
            write_generated(Path::new(out), files, None)?;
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
            let options = udb::push::Options {
                source: "",
                prune: false,
                accept_data_loss: false,
                no_cluster: flags.contains(&"--no-cluster"),
                tenants: &scope,
            };
            for part in redis.iter().chain(&parts) {
                heading(&parts, part);
                open(part)?.diff(part, &options)?;
            }
        }
        ["pull"] => {
            let pulled = udb::pull::pull(&mut connect(None)?)?;
            match &out {
                Some(path) if Path::new(path).exists() => {
                    return Err(format!("{path} exists; pull writes a new file only").into());
                }
                Some(path) => {
                    fs::write(path, &pulled.text)?;
                    println!("wrote {path}");
                }
                None => print!("{}", pulled.text),
            }
            for what in &pulled.skipped {
                eprintln!("skipped: {}", udb::printable(what));
            }
            if !pulled.skipped.is_empty() {
                // Written, but not the whole database: what was left out is listed above.
                std::process::exit(2);
            }
        }
        ["adopt", file] => {
            let (source, parts) = load_parts(file, only, one_url)?;
            for part in &parts {
                heading(&parts, part);
                udb::adopt::adopt(&mut connect(Some(part))?, part, &source)?;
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
            for tenant in udb::push::tenants(&mut connect(None)?)? {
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
            let options = udb::push::Options {
                source: &source,
                prune: flags.contains(&"--prune"),
                accept_data_loss: flags.contains(&"--accept-data-loss"),
                no_cluster: flags.contains(&"--no-cluster"),
                tenants: &scope,
            };
            // A datasource that subscribes goes first: its mirror tables, and a column added
            // to one, are there before the publisher sends rows of that shape. Its
            // subscriptions are made last, once every datasource's tables and publications
            // exist. The redis datasources come after the PostgreSQL ones.
            let mut order: Vec<&udb_schema::Schema> = parts.iter().collect();
            order.sort_by_key(|part| !udb::push::subscribes(part));
            let mut later = Vec::new();
            for part in order {
                heading(&parts, part);
                if let Some(owed) = open(part)?.push(part, &options)? {
                    later.push((part, owed));
                }
            }
            for (part, owed) in later {
                open(part)?.settle(part, &options, &owed)?;
            }
            for part in &redis {
                heading(&parts, part);
                open(part)?.push(part, &options)?;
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
                found.extend(udb::push::standby_checks(schema, &mut Vec::new()));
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
                udb::push::commit(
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
            order.sort_by_key(|part| !udb::push::subscribes(part));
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
                            udb::push::cluster_steps(&mut client, schema, &source, false, skip)?;
                        if udb::push::subscribes(schema) && !skip {
                            later.push((schema, subscribe));
                        }
                        let said = migrate::deploy(&mut client, &dir)?;
                        if !inside.is_empty() && !skip {
                            let mut tx = client.transaction()?;
                            for statement in &inside {
                                tx.batch_execute(statement)?;
                            }
                            udb::push::ledger(&mut tx, &inside.join(";\n"), &source)?;
                            tx.commit()?;
                            println!("cluster: applied {} statements", inside.len());
                        }
                        udb::push::cluster_report(&mut client, schema, skip)?;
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
                udb::push::subscriptions(&mut client, schema, &source, &subscribe)?;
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
