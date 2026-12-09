//! Schema file commands: validate, format, pull, diff and push.
use db_client::{Client, request_id};
use db_core::{
    AdminCatalog, Value,
    wire::{Operation, Output},
};
use db_schema::{
    Schema,
    diff::{LEDGER, Options, Plan, plan},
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
                             Make the database match FILE in one transaction
  schema history             List the pushes recorded in the database
  schema rollback [--accept-data-loss]
                             Push the schema recorded before the latest push";

fn load(path: &str) -> Result<Schema> {
    let source = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    Ok(db_schema::parse_at(&source, Path::new(path)).map_err(|error| format!("{path}:{error}"))?)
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

fn now_micros() -> Result<i64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_micros()
        .try_into()?)
}

/// A schema request refused before anything was sent to the database.
#[derive(Debug)]
pub(crate) struct Rejected(String);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Rejected {}

/// Studio: the database's schema as text.
pub(crate) fn pull_json(client: &mut Client) -> Result<serde_json::Value> {
    let (schema, notes) = introspect(&catalog(client)?)?;
    Ok(serde_json::json!({"kind":"Schema","source":print(&schema),"notes":notes}))
}

/// Studio: plans `source` against the live catalog and runs it in one transaction, rolled
/// back unless `commit`. A committing plan that discards data needs `accept_data_loss`.
pub(crate) fn push_json(
    client: &mut Client,
    source: &str,
    prune: bool,
    accept_data_loss: bool,
    commit: bool,
) -> Result<serde_json::Value> {
    let schema = parse(source).map_err(|error| Rejected(format!("schema:{error}")))?;
    let options = Options {
        prune,
        now_micros: now_micros()?,
    };
    let live = catalog(client)?;
    let mut planned = plan(&schema, &live, options).map_err(|error| Rejected(error.to_string()))?;
    if commit && !planned.destructive.is_empty() && !accept_data_loss {
        return Err(
            Rejected("This change discards data; accept the data loss to apply it".into()).into(),
        );
    }
    let mut warnings = Vec::new();
    if !planned.is_empty() {
        if commit {
            planned.record(&live, source, "", options.now_micros);
        }
        warnings = execute(client, &planned, commit)?;
    }
    Ok(serde_json::json!({
        "kind":"SchemaPlan",
        "applied":commit && !planned.is_empty(),
        "summary":planned.summary,
        "destructive":planned.destructive,
        "notes":planned.notes,
        "warnings":warnings,
    }))
}

/// One recorded push.
struct Entry {
    at: String,
    destructive: bool,
    summary: String,
    schema: String,
}

/// The recorded pushes, oldest first. Empty when nothing was ever pushed with history.
fn history(client: &mut Client) -> Result<Vec<Entry>> {
    if !catalog(client)?.tables.iter().any(|t| t.name == LEDGER) {
        return Ok(Vec::new());
    }
    let query = format!(
        "SELECT CAST(applied_at AS TEXT) AS at, destructive, summary, schema FROM \"{LEDGER}\" ORDER BY applied_at"
    );
    let Output::Rows { rows, .. } = client.execute(
        None,
        request_id(),
        Operation::Sql {
            query,
            params: Vec::new(),
        },
    )?
    else {
        return Err("unexpected history response".into());
    };
    rows.into_iter()
        .map(|row| match <[Value; 4]>::try_from(row) {
            Ok(
                [
                    Value::Text(at),
                    Value::Bool(destructive),
                    Value::Text(summary),
                    Value::Text(schema),
                ],
            ) => Ok(Entry {
                at,
                destructive,
                summary,
                schema,
            }),
            _ => Err("unexpected history row".into()),
        })
        .collect()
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
    let allowed: &[&str] = match command {
        "push" => &["--accept-data-loss", "--prune"],
        "rollback" => &["--accept-data-loss"],
        _ => &[],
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
            let text = db_schema::format_at(&source, Path::new(file))
                .map_err(|error| format!("{file}:{error}"))?;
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
        ("history", []) => {
            let entries = history(&mut connect()?)?;
            if entries.is_empty() {
                println!("no pushes recorded");
            }
            for entry in entries {
                let lost = if entry.destructive {
                    "  (discarded data)"
                } else {
                    ""
                };
                println!("{}{lost}", entry.at);
                for line in entry.summary.lines() {
                    println!("  {line}");
                }
            }
        }
        ("rollback", []) => {
            let mut client = connect()?;
            let entries = history(&mut client)?;
            let [.., target, _] = entries.as_slice() else {
                return Err("there is no earlier push to roll back to".into());
            };
            let schema = parse(&target.schema).map_err(|e| format!("recorded schema: {e}"))?;
            // Collections added since then are dropped, which is why this prunes.
            let options = Options {
                prune: true,
                now_micros: now_micros()?,
            };
            let live = catalog(&mut client)?;
            let mut planned = plan(&schema, &live, options)?;
            if planned.is_empty() {
                println!("database already matches the schema of {}", target.at);
                return Ok(());
            }
            if !planned.destructive.is_empty() && !flags.contains(&"--accept-data-loss") {
                report(&planned, &[]);
                return Err(
                    "this rollback discards data; rerun with --accept-data-loss to allow it".into(),
                );
            }
            let label = format!("rollback to {}", target.at);
            planned.record(&live, &target.schema, &label, options.now_micros);
            let warnings =
                execute(&mut client, &planned, true).inspect_err(|_| report(&planned, &[]))?;
            println!("rolled back to {}:", target.at);
            report(&planned, &warnings);
        }
        ("diff" | "push", [file]) => {
            let schema = load(file)?;
            let source = fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
            let mut client = connect()?;
            let options = Options {
                prune: flags.contains(&"--prune"),
                now_micros: now_micros()?,
            };
            let live = catalog(&mut client)?;
            let mut planned = plan(&schema, &live, options)?;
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
            if push {
                planned.record(&live, &source, "", options.now_micros);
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
  crate that depends on db-orm (`mod unified_db;`). TypeScript: DIR/unified_db.ts and the
  runtime it runs on (DIR/runtime/, the native client in runtime/native.ts), which is written
  once and is then yours to edit; nothing to install. Connect with
  new UnifiedDb(await connect(\"client.json\", SCHEMA)). --emit-ir also writes
  DIR/schema.json, the language-neutral schema model every generator consumes.
usage: generate FILE --out DIR --lang mermaid|drawio [--diagrams LIST]
  Writes diagrams of the schema: er, class, usecase, sequence (LIST, comma separated; default
  all). mermaid: one .mmd file each. drawio: DIR/schema.drawio with a page each.";

const MARKER: &str = "@generated";

/// Whether a file is one a generator wrote: the marker is in its first line.
fn generated(path: &Path) -> Result<bool> {
    Ok(fs::read_to_string(path)?
        .lines()
        .next()
        .is_some_and(|line| line.contains(MARKER)))
}

/// `generate FILE --out DIR [--lang LANG] [--emit-ir]`: offline, reads only the schema file.
pub fn generate(args: &[String]) -> Result<()> {
    let (mut file, mut out, mut lang, mut emit_ir) = (None, None, "rust", false);
    let mut diagrams = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out = Some(args.next().ok_or(GENERATE_USAGE)?),
            "--lang" => lang = args.next().ok_or(GENERATE_USAGE)?,
            "--diagrams" => diagrams = Some(args.next().ok_or(GENERATE_USAGE)?),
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
    if let Some(format) = db_schema::diagram::Format::named(lang) {
        let kinds = match diagrams {
            Some(list) => db_schema::diagram::kinds(list)?,
            None => db_schema::diagram::Kind::ALL.to_vec(),
        };
        let files = db_schema::diagram::generate(&schema, format, &kinds)
            .map_err(|error| format!("{file}: {error}"))?;
        // Checked before any is written, so nothing is half replaced.
        for item in &files {
            let target = out.join(&item.path);
            if target.exists() && !generated(&target)? {
                return Err(format!(
                    "{} exists and was not generated; refusing to replace it",
                    target.display()
                )
                .into());
            }
        }
        fs::create_dir_all(out)?;
        for item in files {
            let target = out.join(&item.path);
            fs::write(&target, item.body)?;
            println!("wrote {}", target.display());
        }
        return Ok(());
    }
    if diagrams.is_some() {
        return Err(GENERATE_USAGE.into());
    }
    let (name, source) = match lang {
        "rust" => ("unified_db.rs", db_schema::generate::rust(&schema)),
        "typescript" | "ts" => ("unified_db.ts", db_schema::generate::typescript(&schema)),
        _ => return Err(GENERATE_USAGE.into()),
    };
    let source = source.map_err(|error| format!("{file}: {error}"))?;
    fs::create_dir_all(out)?;
    let target = out.join(name);
    // Only a file this command wrote is replaced.
    if target.exists() && !generated(&target)? {
        return Err(format!(
            "{} exists and was not generated; refusing to replace it",
            target.display()
        )
        .into());
    }
    fs::write(&target, source)?;
    println!("wrote {}: {} models", target.display(), schema.models.len());
    if lang != "rust" {
        // The runtime and the native-engine client, written once and then the user's.
        let mut owned = db_schema::owned::typescript_runtime();
        owned.extend(db_schema::owned::typescript_adapters("native")?);
        for (path, placed) in db_schema::owned::place(out, &owned, false, false)? {
            if placed == db_schema::owned::Placed::Written {
                println!("wrote {}", path.display());
            }
        }
    }
    if emit_ir {
        let ir = out.join("schema.json");
        fs::write(&ir, serde_json::to_string_pretty(&schema)?)?;
        println!("wrote {}", ir.display());
    }
    Ok(())
}
