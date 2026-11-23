//! Schema file commands: validate, format, pull, diff and push.
use db_client::{Client, request_id};
use db_core::{
    AdminCatalog,
    wire::{Operation, Output},
};
use db_schema::{
    Schema,
    diff::{Options, Plan, plan},
    introspect, parse, print,
};
use std::{fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const USAGE: &str = "schema commands:
  schema validate FILE       Check a schema file without connecting
  schema format FILE         Rewrite a schema file with standard spacing; comments are kept
  schema lsp                 Serve the Language Server Protocol on standard input and output
  schema pull [FILE]         Write the database's schema to a new FILE, or print it
  schema diff FILE           Show what push would change; runs it and rolls back
  schema push FILE [--accept-data-loss] [--prune]
                             Make the database match FILE in one transaction";

fn load(path: &str) -> Result<Schema> {
    let source = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    Ok(parse(&source).map_err(|error| format!("{path}:{error}"))?)
}

fn catalog(client: &mut Client) -> Result<AdminCatalog> {
    match client.execute(None, request_id(), Operation::AdminCatalog)? {
        Output::AdminCatalog(catalog) => Ok(catalog),
        _ => Err("unexpected catalog response".into()),
    }
}

/// Runs the plan in one transaction and returns the migration's warnings. Without `commit`
/// the transaction is rolled back, which makes this an exact dry run.
fn execute(client: &mut Client, plan: &Plan, commit: bool) -> Result<Vec<String>> {
    let transaction = client.begin()?;
    let mut warnings = Vec::new();
    let mut run = || -> Result<()> {
        for operation in plan.operations.clone() {
            if let Output::MigrationPreview(preview) =
                client.execute(Some(transaction), request_id(), operation)?
            {
                warnings.extend(preview.warnings);
            }
        }
        Ok(())
    };
    let outcome = run();
    if outcome.is_err() || !commit {
        // The server also discards the transaction when the connection closes.
        let _ = client.rollback(transaction);
        outcome?;
        return Ok(warnings);
    }
    let id = request_id();
    // Printed before the commit so a lost response can be reconciled, never replayed.
    eprintln!("request_id={id}");
    client.commit(transaction, id)?;
    Ok(warnings)
}

fn report(plan: &Plan, warnings: &[String]) {
    for line in &plan.summary {
        println!("  {line}");
    }
    for line in &plan.destructive {
        println!("  data loss: {line}");
    }
    for line in plan.notes.iter().chain(warnings) {
        println!("  note: {line}");
    }
}

/// `args` starts at the subcommand. `connect` is only called by commands that need a server.
pub fn run(args: &[String], connect: &dyn Fn() -> Result<Client>) -> Result<()> {
    let flags: Vec<&str> = args
        .iter()
        .skip(1)
        .map(String::as_str)
        .filter(|a| a.starts_with("--"))
        .collect();
    let files: Vec<&str> = args
        .iter()
        .skip(1)
        .map(String::as_str)
        .filter(|a| !a.starts_with("--"))
        .collect();
    let command = args.first().map(String::as_str).ok_or(USAGE)?;
    let allowed: &[&str] = if command == "push" {
        &["--accept-data-loss", "--prune"]
    } else {
        &[]
    };
    if flags.iter().any(|flag| !allowed.contains(flag)) {
        return Err(USAGE.into());
    }
    match (command, files.as_slice()) {
        ("validate", [file]) => {
            let schema = load(file)?;
            println!(
                "schema is valid: {} models, {} enums",
                schema.models.len(),
                schema.enums.len()
            );
        }
        ("lsp", []) => {
            db_schema::lsp::serve(std::io::stdin().lock(), std::io::stdout().lock())?;
        }
        ("format", [file]) => {
            let source = fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
            let text = db_schema::format(&source).map_err(|error| format!("{file}:{error}"))?;
            if source != text {
                fs::write(file, text)?;
                println!("formatted {file}");
            }
        }
        ("pull", files) if files.len() <= 1 => {
            let (schema, notes) = introspect(&catalog(&mut connect()?)?)?;
            for note in notes {
                eprintln!("note: {note}");
            }
            let text = print(&schema);
            match files.first() {
                Some(file) if Path::new(file).exists() => {
                    return Err(
                        format!("{file} exists; pull to a new path or print to stdout").into(),
                    );
                }
                Some(file) => {
                    fs::write(file, text)?;
                    println!("wrote {file}: {} models", schema.models.len());
                }
                None => print!("{text}"),
            }
        }
        ("diff" | "push", [file]) => {
            let schema = load(file)?;
            let mut client = connect()?;
            let options = Options {
                prune: flags.contains(&"--prune"),
                now_micros: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_micros()
                    .try_into()?,
            };
            let planned = plan(&schema, &catalog(&mut client)?, options)?;
            if planned.is_empty() {
                println!("database already matches {file}");
                report(&planned, &[]);
                return Ok(());
            }
            let push = command == "push";
            if push && !planned.destructive.is_empty() && !flags.contains(&"--accept-data-loss") {
                report(&planned, &[]);
                return Err(
                    "this push discards data; rerun with --accept-data-loss to allow it".into(),
                );
            }
            let warnings =
                execute(&mut client, &planned, push).inspect_err(|_| report(&planned, &[]))?;
            println!("{}", if push { "applied:" } else { "would apply:" });
            report(&planned, &warnings);
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

pub const GENERATE_USAGE: &str =
    "usage: generate FILE --out DIR [--lang rust|typescript] [--emit-ir]
  Writes a typed client for the schema in FILE. Rust (the default): DIR/unified_db.rs, for a
  crate that depends on db-orm (`mod unified_db;`). TypeScript: DIR/unified_db.ts, for a
  project that depends on the unified-db-client package. --emit-ir also writes
  DIR/schema.json, the language-neutral schema model every generator consumes.";

const MARKER: &str = "// @generated";

/// `generate FILE --out DIR [--lang LANG] [--emit-ir]`: offline, reads only the schema file.
pub fn generate(args: &[String]) -> Result<()> {
    let (mut file, mut out, mut lang, mut emit_ir) = (None, None, "rust", false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(args.next().ok_or(GENERATE_USAGE)?),
            "--lang" => lang = args.next().ok_or(GENERATE_USAGE)?,
            "--emit-ir" => emit_ir = true,
            value if !value.starts_with("--") && file.is_none() => file = Some(value),
            _ => return Err(GENERATE_USAGE.into()),
        }
    }
    let (file, out) = (
        file.ok_or(GENERATE_USAGE)?,
        Path::new(out.ok_or(GENERATE_USAGE)?),
    );
    let schema = load(file)?;
    let (name, source) = match lang {
        "rust" => ("unified_db.rs", db_schema::generate::rust(&schema)),
        "typescript" | "ts" => ("unified_db.ts", db_schema::generate::typescript(&schema)),
        _ => return Err(GENERATE_USAGE.into()),
    };
    let source = source.map_err(|error| format!("{file}: {error}"))?;
    fs::create_dir_all(out)?;
    let target = out.join(name);
    // Only a file this command wrote is replaced.
    if target.exists() && !fs::read_to_string(&target)?.starts_with(MARKER) {
        return Err(format!(
            "{} exists and was not generated; refusing to replace it",
            target.display()
        )
        .into());
    }
    fs::write(&target, source)?;
    println!("wrote {}: {} models", target.display(), schema.models.len());
    if emit_ir {
        let ir = out.join("schema.json");
        fs::write(&ir, serde_json::to_string_pretty(&schema)?)?;
        println!("wrote {}", ir.display());
    }
    Ok(())
}
