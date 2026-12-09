//! Local development lifecycle. The server and UI share the normal mTLS SDK path.
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod profile;

#[cfg_attr(not(unix), allow(unused_imports))]
use db_schema::cli::{App, Command, SHELLS, UsageError};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The `unified-db` command line: help pages, completions and the unknown-command hint all
/// come from this table.
pub static APP: App = App {
    bin: "unified-db",
    logo: "UNIFIED DB",
    name: "Unified DB",
    tagline: "experimental local database, terminal interface, and web Studio",
    version: env!("CARGO_PKG_VERSION"),
    commands: &[
        Command::new(
            "start",
            "",
            "Start in the background (initialize on first use)",
        )
        .flags(&[("--port PORT", "Port for a new profile (default 6432)")])
        .examples(&[
            "unified-db start",
            "unified-db --home ./test-db --port 7432 start",
        ])
        .notes(&[
            "Local profiles generate their own TLS certificates and encryption key.",
            "No config is needed for the default profile.",
        ]),
        Command::new("ui", "", "Start if needed and open the terminal interface").notes(&[
            "Needs an interactive terminal; `unified-db` with no command does the same.",
            "`tui` is another name for this command.",
        ]),
        Command::new("tui", "", "Start if needed and open the terminal interface").hidden(),
        Command::new("studio", "", "Start if needed and open the web Studio")
            .flags(&[
                (
                    "--web-port PORT",
                    "Studio port (default 5555; 0 chooses a free port)",
                ),
                ("--no-open", "Print the URL without opening a browser"),
            ])
            .examples(&[
                "unified-db studio",
                "unified-db studio --web-port 0 --no-open",
            ]),
        Command::new(
            "status",
            "",
            "Check authenticated connectivity and database status",
        )
        .notes(&["Fails when the local server is not running."]),
        Command::new("sql", "SQL [PARAMETERS_JSON]", "Run one SQL statement")
            .examples(&[
                "unified-db sql 'SELECT 1;'",
                "unified-db sql 'SELECT * FROM users WHERE id = $1;' '[{\"Int\":7}]'",
            ])
            .notes(&[
                "PARAMETERS_JSON is an optional tagged parameter array.",
                "The result is JSON on standard output; the request id goes to standard error.",
            ]),
        Command::new(
            "schema",
            "",
            "Validate, format, pull, diff or push a schema file",
        )
        .subcommands(&[
            Command::new("validate", "FILE", "Check a schema file without connecting"),
            Command::new(
                "format",
                "FILE",
                "Rewrite a schema file with standard spacing",
            )
            .notes(&["Comments are kept."]),
            Command::new(
                "lsp",
                "",
                "Serve the Language Server Protocol on stdin and stdout",
            ),
            Command::new(
                "pull",
                "[FILE]",
                "Write the database's schema to a new FILE, or print it",
            ),
            Command::new("diff", "FILE", "Show what push would change")
                .notes(&["Runs the push and rolls it back; nothing is kept."]),
            Command::new(
                "push",
                "FILE [--accept-data-loss] [--prune]",
                "Make the database match FILE in one transaction",
            )
            .flags(&[
                ("--accept-data-loss", "Run a push that can lose data"),
                (
                    "--prune",
                    "Also drop what the database has and FILE does not",
                ),
            ])
            .examples(&[
                "unified-db schema diff app.udb",
                "unified-db schema push app.udb",
            ]),
            Command::new("history", "", "List the pushes recorded in the database"),
            Command::new(
                "rollback",
                "[--accept-data-loss]",
                "Push the schema recorded before the latest push",
            )
            .flags(&[("--accept-data-loss", "Run a rollback that can lose data")]),
        ])
        .examples(&[
            "unified-db schema validate app.udb",
            "unified-db schema push app.udb",
        ]),
        Command::new(
            "generate",
            "FILE --out DIR",
            "Write a typed client or diagrams for a schema",
        )
        .flags(&[
            ("--out DIR", "Directory to write into"),
            (
                "--lang LANG",
                "rust (default), typescript, mermaid or drawio",
            ),
            (
                "--diagrams LIST",
                "With mermaid or drawio: er, class, usecase, sequence (default all)",
            ),
            (
                "--emit-ir",
                "Also write DIR/schema.json, the language-neutral schema model",
            ),
        ])
        .examples(&[
            "unified-db generate app.udb --out src/db",
            "unified-db generate app.udb --out web/db --lang typescript",
            "unified-db generate app.udb --out docs --lang mermaid --diagrams er,class",
        ])
        .notes(&[
            "Offline: reads only the schema file.",
            "rust: DIR/unified_db.rs, for a crate that depends on db-orm.",
            "typescript: DIR/unified_db.ts and DIR/runtime/, written once and then yours to edit.",
            "mermaid: one .mmd file per diagram. drawio: DIR/schema.drawio with a page each.",
        ]),
        Command::new("stop", "", "Stop gracefully, preserving durable records"),
        Command::new("restart", "", "Stop and start the local server"),
        Command::new(
            "init",
            "",
            "Create a private local profile without starting it",
        )
        .flags(&[("--port PORT", "Port for the new profile (default 6432)")]),
        Command::new(
            "completions",
            "bash|zsh|fish",
            "Print a shell completion script",
        )
        .subcommands(SHELLS)
        .examples(&[
            "unified-db completions zsh > \"${fpath[1]}/_unified-db\"",
            "unified-db completions bash > ~/.local/share/bash-completion/completions/unified-db",
            "unified-db completions fish > ~/.config/fish/completions/unified-db.fish",
            "source <(unified-db completions zsh)",
        ])
        .notes(&["Start a new shell after installing. The last example loads it for one session."]),
        Command::new("help", "[command]", "Show help for a command"),
        Command::new("_serve", "", "Run the local server in the foreground").hidden(),
    ],
    flags: &[
        (
            "--home DIR",
            "Database home (default: $UNIFIED_DB_HOME or ~/.unified-db)",
        ),
        ("--port PORT", "Port for a new profile (default 6432)"),
        (
            "--web-port PORT",
            "Studio port (default 5555; 0 chooses a free port)",
        ),
        (
            "--no-open",
            "Studio: print the URL without opening a browser",
        ),
        ("-h, --help", "Show this help"),
        ("-V, --version", "Print version"),
    ],
    examples: &[
        "unified-db",
        "unified-db sql 'SELECT 1;'",
        "unified-db --home ./test-db --port 7432 start",
    ],
    exit_codes: &[
        ("0", "Command completed"),
        (
            "1",
            "Command failed: cannot connect, rejected schema, SQL error",
        ),
        ("2", "Usage error: unknown command, bad flag, missing value"),
    ],
};

#[cfg(unix)]
fn lock_file(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && !metadata.file_type().is_file()
    {
        return Err("Expected a regular lifecycle lock file".into());
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?)
}

#[cfg(unix)]
struct Options {
    root: PathBuf,
    port: Option<u16>,
    web_port: u16,
    open: bool,
    command: String,
    arguments: Vec<String>,
}

#[cfg(unix)]
impl Options {
    fn parse(arguments: &[String]) -> Result<Self> {
        use std::io::IsTerminal;
        let root = std::env::var_os("UNIFIED_DB_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".unified-db"))
            });
        let mut root = root;
        let mut port = None;
        let mut web_port = 5555;
        let mut open = true;
        let mut command = None;
        let mut rest = Vec::new();
        let mut args = arguments.iter();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--web-port" => {
                    web_port = args.next().ok_or("--web-port needs a number")?.parse()?
                }
                "--no-open" => open = false,
                "--home" => root = Some(args.next().ok_or("--home needs a directory")?.into()),
                "--port" => {
                    let value: u16 = args.next().ok_or("--port needs a number")?.parse()?;
                    if value == 0 {
                        return Err("--port must be between 1 and 65535".into());
                    }
                    port = Some(value);
                }
                value if command.is_none() => {
                    command = Some(value.to_string());
                    if matches!(value, "sql" | "schema" | "generate") {
                        rest.extend(args.cloned());
                        break;
                    }
                }
                _ => {
                    return Err(UsageError(format!("unexpected argument '{argument}'")).into());
                }
            }
        }
        Ok(Self {
            root: root.ok_or("Set --home DIR or UNIFIED_DB_HOME to choose the database home")?,
            port,
            web_port,
            open,
            command: command.unwrap_or_else(|| {
                if std::io::stdin().is_terminal() {
                    "ui"
                } else {
                    "help"
                }
                .into()
            }),
            arguments: rest,
        })
    }
}

/// User-facing single-command local database workflow (macOS and Linux).
#[cfg(unix)]
pub fn run(arguments: &[String]) -> Result<()> {
    use db_client::{Client, request_id};
    use db_core::wire::Operation;
    let style = db_schema::cli::Style::for_stdout();
    if let Some(text) = APP.builtin(&style, arguments)? {
        db_schema::cli::emit(&text);
        return Ok(());
    }
    let options = Options::parse(arguments)?;
    // No command and no terminal to open the interface in.
    if options.command == "help" {
        db_schema::cli::emit(&APP.root_help(&style));
        return Ok(());
    }
    let profile = profile::Profile::at(&options.root)?;
    if options.command == "_serve" {
        return daemon::serve(&profile);
    }
    match options.command.as_str() {
        "init" | "start" | "ui" | "tui" | "studio" | "restart" => {
            if matches!(options.command.as_str(), "ui" | "tui") {
                use std::io::IsTerminal;
                if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                    return Err("The interface needs an interactive terminal. Use 'unified-db start' or 'unified-db sql ...' in scripts".into());
                }
            }
            if profile.ensure(options.port)? {
                println!(
                    "Initialized private local database at {}",
                    profile.root.display()
                );
            }
            if options.command == "init" {
                println!(
                    "Start it with unified-db --home '{}' start",
                    profile.root.display()
                );
                return Ok(());
            }
            if options.command == "restart" {
                daemon::stop(&profile)?;
            }
            let started = daemon::start(&profile)?;
            println!(
                "{} at {}",
                if started {
                    "Unified DB ready"
                } else {
                    "Unified DB already running"
                },
                profile.client()?.address
            );
            if options.command == "studio" {
                return crate::studio::launch(
                    &profile.client_path(),
                    options.web_port,
                    options.open,
                );
            }
            if matches!(options.command.as_str(), "ui" | "tui") {
                return crate::tui::run(&[
                    "--client".into(),
                    profile.client_path().display().to_string(),
                    "--server".into(),
                    profile.server_path().display().to_string(),
                ]);
            }
            println!(
                "Query: unified-db sql 'SELECT 1;'\nInterface: unified-db ui\nHome: {}",
                profile.root.display()
            );
        }
        "stop" => {
            if daemon::stop(&profile)? {
                println!("Unified DB stopped. Durable data is preserved.");
            } else {
                println!("Unified DB is not running.");
            }
        }
        "status" => {
            let status = daemon::status(&profile).map_err(|error| format!("Cannot connect to the local database: {error}. Run 'unified-db start'. Home: {}", profile.root.display()))?;
            println!(
                "Connected to {}\nHome: {}\nReady: {}  Tables: {}  Records: {}  Sequence: {}",
                profile.client()?.address,
                profile.root.display(),
                status.ready,
                status.tables,
                status.records,
                status.sequence
            );
        }
        "generate" => crate::schema::generate(&options.arguments)?,
        "schema" => {
            let offline = matches!(
                options.arguments.first().map(String::as_str),
                Some("validate" | "format" | "lsp")
            );
            let config = if offline {
                None
            } else {
                Some(profile.client().map_err(|error| {
                    format!("Local profile unavailable: {error}. Run 'unified-db start' first")
                })?)
            };
            crate::schema::run(&options.arguments, &|| {
                let config = config.as_ref().ok_or("this command does not connect")?;
                Ok(Client::connect(config).map_err(|error| {
                    format!(
                        "Cannot connect to {}: {error}. Run 'unified-db start'",
                        config.address
                    )
                })?)
            })?;
        }
        "sql" => {
            if !(1..=2).contains(&options.arguments.len()) {
                return Err(UsageError(
                    "sql takes one statement and an optional parameter array".into(),
                )
                .into());
            }
            let config = profile.client().map_err(|error| {
                format!("Local profile unavailable: {error}. Run 'unified-db start' first")
            })?;
            let params = if let Some(text) = options.arguments.get(1) {
                serde_json::from_value(db_core::wire::parse_protocol_json(text)?)?
            } else {
                Vec::new()
            };
            let mut client = Client::connect(&config).map_err(|error| {
                format!(
                    "Cannot connect to {}: {error}. Run 'unified-db start'",
                    config.address
                )
            })?;
            let id = request_id();
            eprintln!("request_id={id}");
            let output = client.execute(
                None,
                id,
                Operation::Sql {
                    query: options.arguments[0].clone(),
                    params,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        other => return Err(UsageError(format!("unknown command '{other}'")).into()),
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn run(_arguments: &[String]) -> Result<()> {
    Err("The local lifecycle command currently supports macOS and Linux. Use db-server and db-admin with explicit configs on this platform".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn option_parsing_keeps_sql_literal_and_rejects_invalid_ports() {
        let args = ["--home", "/tmp/profile", "sql", "SELECT '--port';", "[]"].map(str::to_string);
        let options = Options::parse(&args).unwrap();
        assert_eq!(options.arguments, ["SELECT '--port';", "[]"]);
        assert_eq!(options.root, PathBuf::from("/tmp/profile"));
        assert!(Options::parse(&["--port".into(), "0".into()]).is_err());
        assert!(Options::parse(&["--port".into(), "99999".into()]).is_err());
        assert!(run(&["unknown".into()]).is_err());
    }
}
