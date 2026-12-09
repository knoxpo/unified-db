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
  url env(\"NAME\"), else DATABASE_URL. A datasource's version list refuses other servers.
A schema with several datasources: validate, diff, push, partitions and advise cover each
  postgresql one in turn, or the one --datasource NAME picks; each reads its own
  url env(\"NAME\"), and --url needs --datasource. A redis datasource is checked by
  validate and has nothing to push.";

/// A schema file, its schema, and the parts of it PostgreSQL holds: one per postgresql
/// datasource, or the one `only` names (`udb_pg::parts`), each checked. `one_url` says --url
/// was given, which names a single database.
fn load(
    path: &str,
    only: Option<&str>,
    one_url: bool,
) -> Result<(String, db_schema::Schema, Vec<db_schema::Schema>)> {
    let source = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let schema =
        db_schema::parse_at(&source, Path::new(path)).map_err(|e| format!("{path}:{e}"))?;
    let parts = udb_pg::parts(&schema, only).map_err(|e| format!("{path}: {e}"))?;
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
) -> Result<(String, Vec<db_schema::Schema>)> {
    let (source, _, parts) = load(path, only, one_url)?;
    if parts.is_empty() {
        return Err(format!("{path}: the schema has no postgresql datasource").into());
    }
    Ok((source, parts))
}

/// Says which datasource the output that follows is for, when the schema has several parts.
fn heading(parts: &[db_schema::Schema], part: &db_schema::Schema) {
    if let (true, Some(d)) = (parts.len() > 1, part.datasource()) {
        println!("-- datasource {}", d.name);
    }
}

/// The parts of `schema` a client generator holds: the datasources its `datasources` option
/// lists, else all of them; the whole schema when it declares none.
fn selected(schema: &db_schema::Schema, list: Option<&str>) -> Result<Vec<db_schema::Schema>> {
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
            part.client_rules = udb_pg::access::client_rules(&part)?;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err("datasources: name at least one datasource".into());
    }
    Ok(parts)
}

fn is_redis(part: &db_schema::Schema) -> bool {
    part.datasource().is_some_and(|d| d.provider == "redis")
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
    let (mut format, mut wanted, mut only) = (None, None, None);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().ok_or(USAGE)?.clone()),
            "--out" => out = Some(args.next().ok_or(USAGE)?.clone()),
            "--package" => package = args.next().ok_or(USAGE)?.clone(),
            "--format" => format = Some(args.next().ok_or(USAGE)?.clone()),
            "--diagrams" => wanted = Some(args.next().ok_or(USAGE)?.clone()),
            "--tenant" => tenant = Some(args.next().ok_or(USAGE)?.clone()),
            "--datasource" => only = Some(args.next().ok_or(USAGE)?.clone()),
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
    let connect = |schema: Option<&db_schema::Schema>| -> Result<postgres::Client> {
        let mut client = introspect::connect(&url_for(schema)?)?;
        let caps = introspect::caps(&mut client)?;
        if let Some(schema) = schema {
            introspect::check_version(schema, &caps)?;
        }
        Ok(client)
    };
    let (only, one_url) = (only.as_deref(), url.is_some());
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
            let schema =
                db_schema::parse_at(&source, Path::new(file)).map_err(|e| format!("{file}:{e}"))?;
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
                let diagram = db_schema::DIAGRAM_PROVIDERS.contains(&provider.as_str());
                if diagram && sources.is_some() {
                    return Err(format!(
                        "{file}: generator {provider}: `datasources` picks what a client holds; a diagram draws the whole schema"
                    )
                    .into());
                }
                // A client holds the models of the datasources it names, each as its own part.
                let parts = match diagram {
                    true => Vec::new(),
                    false => selected(&schema, sources.as_deref())
                        .map_err(|e| format!("{file}: generator {provider}: {e}"))?,
                };
                // The Go and Rust clients read one PostgreSQL database.
                let one = || match parts.as_slice() {
                    [part] if !is_redis(part) => Ok(part),
                    _ => Err(format!(
                        "{file}: the {provider} client reads one postgresql datasource; name it with `datasources \"NAME\"`"
                    )),
                };
                let files: Vec<(String, String)> = match provider.as_str() {
                    "go" => udb_pg::go::generate(one()?, &package)
                        .map_err(|e| format!("{file}: {e}"))?
                        .into_iter()
                        .map(|(name, content)| (name.to_string(), content))
                        .collect(),
                    // One client file for one datasource; for several, one each and
                    // `unified_db.ts`, which opens them together.
                    "typescript" => db_schema::generate::typescript_files(&parts, "./runtime")
                        .map_err(|e| format!("{file}: {e}"))?,
                    "rust" => vec![(
                        "unified_db.rs".into(),
                        db_schema::generate::rust(one()?).map_err(|e| format!("{file}: {e}"))?,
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
            // The whole schema is checked; --datasource only picks what is reported.
            let (_, schema, parts) = load(file, None, false)?;
            if let Some(name) = only
                && !schema.datasources.iter().any(|d| d.name == name)
            {
                return Err(format!("{file}: the schema declares no datasource `{name}`").into());
            }
            let wanted = |d: Option<&db_schema::Datasource>| {
                only.is_none_or(|name| d.is_some_and(|d| d.name == name))
            };
            for part in parts.iter().filter(|p| wanted(p.datasource())) {
                heading(&parts, part);
                println!("{file}: valid for PostgreSQL, {} tables", part.models.len());
            }
            // A redis datasource has no tables: its models are checked, and never pushed.
            for d in schema.datasources.iter().filter(|d| d.provider == "redis") {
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
            let (_, parts) = load_parts(file, only, one_url)?;
            for schema in &parts {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let live = introspect::state(&mut client)?;
                for target in targets(&mut client)? {
                    if let Some(t) = &target {
                        println!("-- tenant {t}");
                    }
                    let wanted = udb_pg::desired_for(schema, target.as_deref())?;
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
                        let stats = udb_pg::advise::stats(&mut client, &live)?;
                        Some((live, stats))
                    }
                    Err(_) => None,
                };
                let advice = udb_pg::advise::advise(
                    schema,
                    found.as_ref().map(|f| &f.0),
                    found.as_ref().map(|f| &f.1),
                );
                match flags.contains(&"--json") {
                    true => println!("{}", serde_json::to_string_pretty(&advice)?),
                    false => print!("{}", udb_pg::advise::text(&advice)),
                }
            }
        }
        ["tenants"] => {
            for tenant in tenants(&mut connect(None)?)? {
                println!("{tenant}");
            }
        }
        // Each datasource is its own database: one transaction and one history each, in the
        // order the schema declares them. A later one failing leaves the earlier ones applied.
        ["push", file] => {
            let (source, parts) = load_parts(file, only, one_url)?;
            let (prune, accept) = (
                flags.contains(&"--prune"),
                flags.contains(&"--accept-data-loss"),
            );
            for schema in &parts {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let targets = targets(&mut client)?;
                commit(&mut client, schema, &source, &targets, |wanted, live| {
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
        }
        ["partitions", file] => {
            let (source, parts) = load_parts(file, only, one_url)?;
            let drop = flags.contains(&"--accept-data-loss");
            for schema in &parts {
                heading(&parts, schema);
                let mut client = connect(Some(schema))?;
                let targets = targets(&mut client)?;
                commit(&mut client, schema, &source, &targets, |wanted, live| {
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
