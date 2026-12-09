//! `udb`: schema file commands against PostgreSQL.
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
};
use udb_pg::{LEDGER, desired, diff, introspect};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage: udb COMMAND [FILE] [--url URL]
  validate FILE     Check a schema file for PostgreSQL without connecting
  format FILE       Rewrite a schema file with standard spacing; comments are kept
  lsp               Serve the Language Server Protocol on standard input and output
  info              Show the server version and optional capabilities
  diff FILE         Print the SQL that push would run
  push FILE [--accept-data-loss] [--prune]
                    Make the database match FILE in one transaction
  partitions FILE [--accept-data-loss]
                    Make the range partitions the date now needs; with the flag, also drop
                    those older than keep. Safe to run from cron
  tenants           List the tenants: schemas t_<tenant> made by push --tenant
  advise FILE [--json]
                    Propose partitions and tenant schemas from the schema file and, with a
                    URL, the database's own statistics. Only reads
  generate FILE     Write the clients the file's generator blocks name (go, typescript,
                    rust), each into its output directory, relative to FILE. The runtime
                    and adapter files beside them are written once and are then yours
  generate FILE --upgrade-runtime [--yes]
                    Also replace runtime and adapter files nobody edited; with --yes, the
                    edited ones too, keeping each edited copy as FILE.bak
  generate FILE --out DIR [--package NAME]
                    Write only a typed Go client (package NAME, default db) into DIR
  diagram FILE --format mermaid|drawio --out DIR [--diagrams LIST]
                    Write diagrams of the schema into DIR: er, class, usecase, sequence
                    (LIST, comma separated; default all). Mermaid: one .mmd file each;
                    drawio: schema.drawio with a page each. A generator block named
                    mermaid or drawio does the same from generate
  diff, push and partitions take --tenant NAME (the shared tables and that tenant's
  @@tenant tables) or --all-tenants (the shared tables and every tenant, one transaction);
  without either they cover the shared tables only.
The connection URL comes from --url, else the variable a datasource block names with
  url env(\"NAME\"), else DATABASE_URL. A datasource's version list refuses other servers.";

fn load(path: &str) -> Result<(String, db_schema::Schema)> {
    let source = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let schema =
        db_schema::parse_at(&source, Path::new(path)).map_err(|e| format!("{path}:{e}"))?;
    desired(&schema).map_err(|e| format!("{path}: {e}"))?;
    Ok((source, schema))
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
    schema: &db_schema::Schema,
    format: &str,
    list: Option<&str>,
) -> Result<Vec<(String, String)>> {
    use db_schema::diagram::{Format, Kind, generate, kinds};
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
    files: &[db_schema::owned::File],
    upgrade: bool,
    replace: bool,
) -> Result<()> {
    use db_schema::owned::Placed;
    let mut edited = false;
    for (path, placed) in db_schema::owned::place(dir, files, upgrade, replace)? {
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
fn commit(
    client: &mut postgres::Client,
    schema: &db_schema::Schema,
    source: &str,
    targets: &[Option<String>],
    mut make: impl FnMut(&udb_pg::State, &udb_pg::State) -> Result<diff::Plan>,
) -> Result<()> {
    let mut transaction = client.transaction()?;
    let mut applied = Vec::new();
    for target in targets {
        let wanted = udb_pg::desired_for(schema, target.as_deref())?;
        let plan = make(&wanted, &introspect::state(&mut transaction)?)?;
        introspect::apply(&mut transaction, &plan)?;
        applied.extend(plan.statements);
    }
    if applied.is_empty() {
        println!("already up to date");
        return Ok(());
    }
    let count = applied.len();
    let applied = applied.join(";\n");
    transaction.batch_execute(&format!(
        "CREATE TABLE IF NOT EXISTS public.{LEDGER} (id bigserial PRIMARY KEY, \
         applied_at timestamptz NOT NULL DEFAULT now(), sql text NOT NULL, schema text NOT NULL)"
    ))?;
    transaction.execute(
        &format!("INSERT INTO public.{LEDGER} (sql, schema) VALUES ($1, $2)"),
        &[&applied, &source],
    )?;
    transaction.commit()?;
    println!("applied {count} statements");
    Ok(())
}

fn run(args: &[String]) -> Result<()> {
    let (mut url, mut flags, mut words) = (None, Vec::new(), Vec::new());
    let (mut out, mut package, mut tenant) = (None, "db".to_string(), None);
    let (mut format, mut wanted) = (None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().ok_or(USAGE)?.clone()),
            "--out" => out = Some(args.next().ok_or(USAGE)?.clone()),
            "--package" => package = args.next().ok_or(USAGE)?.clone(),
            "--format" => format = Some(args.next().ok_or(USAGE)?.clone()),
            "--diagrams" => wanted = Some(args.next().ok_or(USAGE)?.clone()),
            "--tenant" => tenant = Some(args.next().ok_or(USAGE)?.clone()),
            flag if flag.starts_with("--") => flags.push(flag),
            word => words.push(word),
        }
    }
    // The connection URL: --url, else the variable the schema's datasource names, else
    // DATABASE_URL.
    let url_for = |schema: Option<&db_schema::Schema>| -> Result<String> {
        if let Some(url) = &url {
            return Ok(String::clone(url));
        }
        let named = schema
            .and_then(|s| s.datasource.as_ref())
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
    let connect = |schema: Option<&db_schema::Schema>| -> Result<postgres::Client> {
        let mut client = introspect::connect(&url_for(schema)?)?;
        let caps = introspect::caps(&mut client)?;
        if let Some(schema) = schema {
            introspect::check_version(schema, &caps)?;
        }
        Ok(client)
    };
    let allowed: &[&str] = match words.first() {
        Some(&"push") => &["--accept-data-loss", "--prune", "--all-tenants"],
        Some(&"partitions") => &["--accept-data-loss", "--all-tenants"],
        Some(&"diff") => &["--all-tenants"],
        Some(&"advise") => &["--json"],
        Some(&"generate") => &["--upgrade-runtime", "--yes"],
        _ => &[],
    };
    let tenant_ok = matches!(words.first(), Some(&("push" | "partitions" | "diff")));
    let all = flags.contains(&"--all-tenants");
    if flags.iter().any(|flag| !allowed.contains(flag)) || (tenant.is_some() && (!tenant_ok || all))
    {
        return Err(USAGE.into());
    }
    if let Some(tenant) = &tenant {
        udb_pg::tenant_schema(tenant)?;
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
    match words.as_slice() {
        ["generate", file] => {
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let mut schema =
                db_schema::parse_at(&source, Path::new(file)).map_err(|e| format!("{file}:{e}"))?;
            // With rules checked by the clients, each gets the rules compiled to SQL.
            if schema.datasource.as_ref().is_some_and(|d| d.rules.client()) {
                schema.client_rules =
                    udb_pg::access::client_rules(&schema).map_err(|e| format!("{file}: {e}"))?;
            }
            // --out picks one Go client by hand; otherwise every generator block runs.
            type Job = (String, PathBuf, String, Option<String>, Option<String>);
            let jobs: Vec<Job> = match out {
                Some(out) => vec![("go".into(), PathBuf::from(out), package, None, None)],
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
                            )
                        })
                        .collect()
                }
            };
            let (upgrade, replace) = (
                flags.contains(&"--upgrade-runtime"),
                flags.contains(&"--yes"),
            );
            for (provider, dir, package, adapters, list) in jobs {
                let files: Vec<(String, String)> = match provider.as_str() {
                    "go" => udb_pg::go::generate(&schema, &package)
                        .map_err(|e| format!("{file}: {e}"))?
                        .into_iter()
                        .map(|(name, content)| (name.to_string(), content))
                        .collect(),
                    "typescript" => vec![(
                        "unified_db.ts".into(),
                        db_schema::generate::typescript(&schema)
                            .map_err(|e| format!("{file}: {e}"))?,
                    )],
                    "rust" => vec![(
                        "unified_db.rs".into(),
                        db_schema::generate::rust(&schema).map_err(|e| format!("{file}: {e}"))?,
                    )],
                    "mermaid" | "drawio" => diagrams(&schema, &provider, list.as_deref())
                        .map_err(|e| format!("{file}: {e}"))?,
                    other => {
                        return Err(format!("{file}: unknown generator provider `{other}`; use go, typescript, rust, mermaid or drawio").into());
                    }
                };
                use db_schema::owned::{self, File};
                let owned_files = match provider.as_str() {
                    "go" => vec![File {
                        path: "unified_db_runtime.go".into(),
                        body: udb_pg::go::runtime(&package)?,
                    }],
                    "typescript" => {
                        let names = adapters
                            .unwrap_or_else(|| owned::DEFAULT_TYPESCRIPT_ADAPTERS.join(","));
                        let mut all = owned::typescript_runtime();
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
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let schema =
                db_schema::parse_at(&source, Path::new(file)).map_err(|e| format!("{file}:{e}"))?;
            let (Some(format), Some(out)) = (&format, &out) else {
                return Err(USAGE.into());
            };
            let files =
                diagrams(&schema, format, wanted.as_deref()).map_err(|e| format!("{file}: {e}"))?;
            if files.is_empty() {
                println!("{file}: nothing to draw");
            }
            write_generated(Path::new(out), files, false)?;
        }
        ["validate", file] => {
            let (_, schema) = load(file)?;
            println!(
                "{file}: valid for PostgreSQL, {} tables",
                schema.models.len()
            );
        }
        ["format", file] => {
            let source = fs::read_to_string(file)?;
            fs::write(
                file,
                db_schema::format_at(&source, Path::new(file))
                    .map_err(|e| format!("{file}:{e}"))?,
            )?;
        }
        ["lsp"] => db_schema::lsp::serve(io::stdin().lock(), io::stdout().lock())?,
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
            let (_, schema) = load(file)?;
            let mut client = connect(Some(&schema))?;
            let live = introspect::state(&mut client)?;
            for target in targets(&mut client)? {
                if let Some(t) = &target {
                    println!("-- tenant {t}");
                }
                let wanted = udb_pg::desired_for(&schema, target.as_deref())?;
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
        }
        ["advise", file] => {
            let (_, schema) = load(file)?;
            // Statistics when a database is named; the schema alone otherwise.
            let found = match url_for(Some(&schema)) {
                Ok(_) => {
                    let mut client = connect(Some(&schema))?;
                    let live = introspect::state(&mut client)?;
                    let stats = udb_pg::advise::stats(&mut client, &live)?;
                    Some((live, stats))
                }
                Err(_) => None,
            };
            let advice = udb_pg::advise::advise(
                &schema,
                found.as_ref().map(|f| &f.0),
                found.as_ref().map(|f| &f.1),
            );
            match flags.contains(&"--json") {
                true => println!("{}", serde_json::to_string_pretty(&advice)?),
                false => print!("{}", udb_pg::advise::text(&advice)),
            }
        }
        ["tenants"] => {
            for tenant in tenants(&mut connect(None)?)? {
                println!("{tenant}");
            }
        }
        ["push", file] => {
            let (source, schema) = load(file)?;
            let mut client = connect(Some(&schema))?;
            let targets = targets(&mut client)?;
            let (prune, accept) = (
                flags.contains(&"--prune"),
                flags.contains(&"--accept-data-loss"),
            );
            commit(&mut client, &schema, &source, &targets, |wanted, live| {
                let plan = diff::plan(wanted, live, prune)?;
                if !plan.destructive.is_empty() && !accept {
                    return Err(format!(
                        "this push can lose data; pass --accept-data-loss to run it:\n  {}",
                        plan.destructive.join("\n  ")
                    )
                    .into());
                }
                Ok(plan)
            })?;
        }
        ["partitions", file] => {
            let (source, schema) = load(file)?;
            let mut client = connect(Some(&schema))?;
            let targets = targets(&mut client)?;
            let drop = flags.contains(&"--accept-data-loss");
            commit(&mut client, &schema, &source, &targets, |wanted, live| {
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
            })?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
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
