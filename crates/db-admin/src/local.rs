//! Local development lifecycle. The server and UI share the normal mTLS SDK path.
#[cfg(unix)]
mod daemon;
#[cfg(unix)]
mod profile;

use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "Unified DB — local database, terminal interface, and web Studio

  unified-db                 Start the local database and open its interface
  unified-db start           Start in the background (initialize on first use)
  unified-db ui              Start if needed and open the connected interface
  unified-db studio          Start if needed and open the Bun/React web interface
  unified-db status          Check authenticated connectivity and database status
  unified-db sql SQL [JSON]  Run one SQL statement; optional tagged parameter array
  unified-db schema ...      Validate, format, pull, diff or push a schema file
  unified-db generate FILE --out DIR   Write a typed client (--lang rust|typescript)
  unified-db stop            Stop gracefully, preserving durable records
  unified-db restart         Stop and start the local server
  unified-db init            Create a private local profile without starting it

Options: --home DIR (default: $UNIFIED_DB_HOME or ~/.unified-db)
         --port PORT (new profiles only; default 6432)
         --web-port PORT (Studio only; default 5555; 0 chooses a free port)
         --no-open (Studio only; print URL without opening a browser)
Examples: unified-db sql 'SELECT 1;'
          unified-db --home ./test-db --port 7432 start

Local profiles generate their own TLS certificates and encryption key in Rust.
The interface supports SQL and connection/server settings. No config is needed
for the default local profile. The database remains experimental.";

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
                "--help" | "-h" | "help" => {
                    command = Some("help".into());
                    break;
                }
                value if command.is_none() => {
                    command = Some(value.to_string());
                    if matches!(value, "sql" | "schema" | "generate") {
                        rest.extend(args.cloned());
                        break;
                    }
                }
                _ => {
                    return Err(
                        format!("Unexpected argument {argument}. Use unified-db --help").into(),
                    );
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
    let options = Options::parse(arguments)?;
    if options.command == "help" {
        println!("{HELP}");
        return Ok(());
    }
    if !matches!(
        options.command.as_str(),
        "init"
            | "start"
            | "stop"
            | "restart"
            | "status"
            | "ui"
            | "tui"
            | "studio"
            | "sql"
            | "schema"
            | "generate"
            | "_serve"
    ) {
        return Err(format!(
            "Unknown command '{}'. Use unified-db --help",
            options.command
        )
        .into());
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
            if options.arguments.is_empty() {
                return Err(crate::schema::USAGE.into());
            }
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
                return Err("usage: unified-db sql SQL [PARAMETERS_JSON]".into());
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
        _ => unreachable!(),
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
