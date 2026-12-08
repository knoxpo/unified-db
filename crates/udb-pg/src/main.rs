//! `udb`: schema file commands against PostgreSQL.
use std::{env, fs, io, process::ExitCode};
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
  generate FILE --out DIR [--package NAME]
                    Write a typed Go client (package NAME, default db) into DIR; it needs
                    github.com/jackc/pgx/v5. TypeScript and Rust clients: unified-db generate
The connection URL comes from --url or the DATABASE_URL environment variable.";

fn load(path: &str) -> Result<(String, udb_pg::State)> {
    let source = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let schema = db_schema::parse(&source).map_err(|e| format!("{path}:{e}"))?;
    Ok((
        source,
        desired(&schema).map_err(|e| format!("{path}: {e}"))?,
    ))
}

fn run(args: &[String]) -> Result<()> {
    let (mut url, mut flags, mut words) = (env::var("DATABASE_URL").ok(), Vec::new(), Vec::new());
    let (mut out, mut package) = (None, "db".to_string());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--url" => url = Some(args.next().ok_or(USAGE)?.clone()),
            "--out" => out = Some(args.next().ok_or(USAGE)?.clone()),
            "--package" => package = args.next().ok_or(USAGE)?.clone(),
            flag if flag.starts_with("--") => flags.push(flag),
            word => words.push(word),
        }
    }
    let connect = || -> Result<postgres::Client> {
        let mut client = introspect::connect(url.as_deref().ok_or("no --url or DATABASE_URL")?)?;
        introspect::caps(&mut client)?;
        Ok(client)
    };
    let allowed: &[&str] = match words.first() {
        Some(&"push") => &["--accept-data-loss", "--prune"],
        _ => &[],
    };
    if flags.iter().any(|flag| !allowed.contains(flag)) {
        return Err(USAGE.into());
    }
    match words.as_slice() {
        ["generate", file] => {
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let schema = db_schema::parse(&source).map_err(|e| format!("{file}:{e}"))?;
            let out = std::path::PathBuf::from(out.ok_or(USAGE)?);
            let files =
                udb_pg::go::generate(&schema, &package).map_err(|e| format!("{file}: {e}"))?;
            fs::create_dir_all(&out)?;
            for (name, _) in &files {
                // Only a file this command wrote is replaced.
                let target = out.join(name);
                if target.exists() && !fs::read_to_string(&target)?.starts_with(udb_pg::go::MARKER)
                {
                    return Err(format!(
                        "{} exists and was not generated; refusing to replace it",
                        target.display()
                    )
                    .into());
                }
            }
            for (name, content) in files {
                fs::write(out.join(name), content)?;
                // Standard formatting when gofmt is installed; the code compiles either way.
                let _ = std::process::Command::new("gofmt")
                    .arg("-w")
                    .arg(out.join(name))
                    .status();
                println!("wrote {}", out.join(name).display());
            }
        }
        ["validate", file] => {
            let (_, state) = load(file)?;
            println!(
                "{file}: valid for PostgreSQL, {} tables",
                state.tables.len()
            );
        }
        ["format", file] => {
            let source = fs::read_to_string(file)?;
            fs::write(
                file,
                db_schema::lsp::format(&source).map_err(|e| format!("{file}:{e}"))?,
            )?;
        }
        ["lsp"] => db_schema::lsp::serve(io::stdin().lock(), io::stdout().lock())?,
        ["info"] => {
            let mut client =
                introspect::connect(url.as_deref().ok_or("no --url or DATABASE_URL")?)?;
            let caps = introspect::caps(&mut client)?;
            println!(
                "PostgreSQL {}.{}",
                caps.version / 10_000,
                caps.version % 10_000
            );
            println!("vector extension available: {}", caps.vector);
        }
        ["diff", file] => {
            let (_, state) = load(file)?;
            let plan = diff::plan(&state, &introspect::state(&mut connect()?)?, false)?;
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
        ["push", file] => {
            let (source, state) = load(file)?;
            let mut client = connect()?;
            let prune = flags.contains(&"--prune");
            let plan = diff::plan(&state, &introspect::state(&mut client)?, prune)?;
            if !plan.destructive.is_empty() && !flags.contains(&"--accept-data-loss") {
                return Err(format!(
                    "this push can lose data; pass --accept-data-loss to run it:\n  {}",
                    plan.destructive.join("\n  ")
                )
                .into());
            }
            if plan.statements.is_empty() {
                println!("already up to date");
                return Ok(());
            }
            let applied = plan.statements.join(";\n");
            let mut transaction = client.transaction()?;
            introspect::apply(&mut transaction, &plan)?;
            transaction.batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS public.{LEDGER} (id bigserial PRIMARY KEY, \
                 applied_at timestamptz NOT NULL DEFAULT now(), sql text NOT NULL, schema text NOT NULL)"
            ))?;
            transaction.execute(
                &format!("INSERT INTO public.{LEDGER} (sql, schema) VALUES ($1, $2)"),
                &[&applied, &source],
            )?;
            transaction.commit()?;
            println!("applied {} statements", plan.statements.len());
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
