//! Local web adapter. Credentials remain in Rust; every operation uses the mTLS SDK.
use db_client::{Client, ClientConfig};
use db_core::{
    Value,
    wire::{Operation, Output, TableInfo},
};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::{
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_INPUT: u64 = db_core::wire::MAX_FRAME as u64;
pub(crate) mod hosted;
mod profiles;
pub fn profile_request(path: &Path) -> Result<()> {
    profiles::run(path)
}
const STUDIO_PROTOCOL: u16 = 4;
const STUDIO_COMPATIBILITY: &str = "Studio requires server protocol 4. The database may still be running an older binary. From this checkout, run `cargo run -p db-admin --bin unified-db -- restart`, then launch Studio again. Export memory-only data before restarting a database that contains it.";

fn check_capabilities(output: &Output) -> Result<()> {
    if matches!(output, Output::Capabilities(capabilities) if capabilities.studio_version == STUDIO_PROTOCOL)
    {
        Ok(())
    } else {
        Err(STUDIO_COMPATIBILITY.into())
    }
}

fn client_config(path: &Path) -> Result<ClientConfig> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_INPUT + 1)
        .read_to_string(&mut text)?;
    Ok(serde_json::from_value(db_core::parse_json(&text)?)?)
}

pub fn launch(client: &Path, port: u16, open: bool) -> Result<()> {
    let directory = std::env::var_os("UNIFIED_DB_STUDIO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studio"));
    if !directory.join("server.ts").is_file() {
        return Err("Studio sources unavailable. Set UNIFIED_DB_STUDIO_DIR to the checkout's studio directory".into());
    }
    let config = client_config(client)?;
    let mut connection = Client::connect(&config)?;
    let capabilities = connection
        .execute(None, db_client::request_id(), Operation::Capabilities)
        .map_err(|error| format!("{STUDIO_COMPATIBILITY} Handshake failed: {error}"))?;
    check_capabilities(&capabilities)?;
    drop(connection);
    if !directory.join("node_modules/react/package.json").is_file() {
        println!("Installing Studio's pinned Bun dependencies…");
        let status = Command::new("bun")
            .args(["install", "--frozen-lockfile"])
            .current_dir(&directory)
            .status()
            .map_err(|error| format!("Install Bun (https://bun.sh) to run Studio: {error}"))?;
        if !status.success() {
            return Err("Studio dependency installation failed".into());
        }
    }
    let mut command = Command::new("bun");
    command
        .arg("run")
        .arg("server.ts")
        .arg("--client")
        .arg(std::path::absolute(client)?)
        .arg("--bridge")
        .arg(std::env::current_exe()?)
        .arg("--port")
        .arg(port.to_string())
        // Preserve config paths relative to the caller, matching the other SDK interfaces.
        .arg("--working-directory")
        .arg(std::env::current_dir()?)
        .current_dir(&directory);
    if open {
        command.arg("--open");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().into())
    }
    #[cfg(not(unix))]
    {
        if command.status()?.success() {
            Ok(())
        } else {
            Err("Studio exited with an error".into())
        }
    }
}

pub fn run(args: &[String]) -> Result<()> {
    if args.first().is_some_and(|arg| arg == "--hosted") {
        return hosted::launch(&args[1..]);
    }
    let mut client = PathBuf::from("data/local-dev/client.json");
    let mut port = 5555;
    let mut open = true;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--client" => client = args.next().ok_or("--client needs a path")?.into(),
            "--web-port" => port = args.next().ok_or("--web-port needs a number")?.parse()?,
            "--no-open" => open = false,
            _ => return Err(format!("Unknown Studio option: {arg}").into()),
        }
    }
    launch(&client, port, open)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Native {
        operation: String,
        transaction: Option<String>,
    },
    Catalog,
    Browse {
        transaction: Option<String>,
        table: String,
        page: usize,
        page_size: usize,
        sort: Option<String>,
        descending: bool,
    },
    Sql {
        query: String,
        parameters: String,
        transaction: Option<String>,
    },
    Outcome {
        id: String,
    },
    SchemaPull,
    SchemaDiff {
        source: String,
        prune: bool,
    },
    SchemaPush {
        source: String,
        prune: bool,
        accept_data_loss: bool,
    },
}
#[derive(Deserialize)]
struct Request {
    request_id: String,
    #[serde(flatten)]
    action: Action,
}

fn request(text: &str) -> Result<Request> {
    let request: Request = serde_json::from_value(db_core::wire::parse_protocol_json(text)?)?;
    if request.request_id.is_empty()
        || request.request_id.len() > 128
        || !request
            .request_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("Invalid request ID".into());
    }
    Ok(request)
}

fn browse_query(
    tables: &[TableInfo],
    name: &str,
    page: usize,
    page_size: usize,
    sort: Option<&str>,
    descending: bool,
) -> Result<String> {
    if page > 10_000 || ![25, 50, 100].contains(&page_size) {
        return Err("Page limit exceeded".into());
    }
    let table = tables
        .iter()
        .find(|table| table.name == name)
        .ok_or("Table is unavailable")?;
    if table.columns.is_empty() {
        return Err("This table has no fully readable columns; query authorized JSON paths in the SQL console".into());
    }
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let columns = table
        .columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut order = Vec::new();
    if let Some(sort) = sort {
        if !table.columns.iter().any(|column| column.name == sort) {
            return Err("Sort column is unavailable".into());
        }
        order.push(format!(
            "{} {}",
            quote(sort),
            if descending { "DESC" } else { "ASC" }
        ));
    }
    for key in &table.primary_key {
        if Some(key.as_str()) != sort {
            order.push(quote(key));
        }
    }
    let order = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    Ok(format!(
        "SELECT {columns} FROM {}{order} LIMIT {} OFFSET {}",
        name.split('.').map(quote).collect::<Vec<_>>().join("."),
        page_size + 1,
        page * page_size
    ))
}

fn perform(client: &mut Client, request: &Request) -> Result<Output> {
    Ok(match &request.action {
        Action::Native {
            operation,
            transaction,
        } => {
            db_core::wire::parse_protocol_json(operation)?;
            let operation: Operation = serde_json::from_str(operation)?;
            let transaction = transaction.as_deref().map(str::parse::<u64>).transpose()?;
            client.execute(transaction, &request.request_id, operation)?
        }
        Action::Catalog => client.execute(None, &request.request_id, Operation::Catalog)?,
        Action::Browse {
            transaction,
            table,
            page,
            page_size,
            sort,
            descending,
        } => {
            let owner = transaction.as_deref().map(str::parse::<u64>).transpose()?;
            let tx = owner.map_or_else(|| client.begin(), Ok)?;
            let result = (|| -> Result<Output> {
                let Output::Catalog(tables) =
                    client.execute(Some(tx), db_client::request_id(), Operation::Catalog)?
                else {
                    return Err("Unexpected catalog response".into());
                };
                let query = browse_query(
                    &tables,
                    table,
                    *page,
                    *page_size,
                    sort.as_deref(),
                    *descending,
                )?;
                Ok(client.execute(
                    Some(tx),
                    &request.request_id,
                    Operation::Sql {
                        query,
                        params: vec![],
                    },
                )?)
            })();
            let rollback = if owner.is_none() {
                client.rollback(tx)
            } else {
                Ok(())
            };
            let output = result?;
            rollback?;
            output
        }
        Action::Sql {
            query,
            parameters,
            transaction,
        } => {
            let params: Vec<Value> =
                serde_json::from_value(db_core::wire::parse_protocol_json(parameters)?)?;
            client.execute(
                transaction.as_deref().map(str::parse::<u64>).transpose()?,
                &request.request_id,
                Operation::Sql {
                    query: query.clone(),
                    params,
                },
            )?
        }
        Action::Outcome { id } => client.execute(
            None,
            &request.request_id,
            Operation::Outcome { id: id.clone() },
        )?,
        Action::SchemaPull | Action::SchemaDiff { .. } | Action::SchemaPush { .. } => {
            return Err("Schema requests have no native output".into());
        }
    })
}

/// Schema requests answer with their own JSON; everything else is one native output.
fn answer(client: &mut Client, request: &Request) -> Result<Json> {
    match &request.action {
        Action::SchemaPull => crate::schema::pull_json(client),
        Action::SchemaDiff { source, prune } => {
            crate::schema::push_json(client, source, *prune, false, false)
        }
        Action::SchemaPush {
            source,
            prune,
            accept_data_loss,
        } => crate::schema::push_json(client, source, *prune, *accept_data_loss, true),
        _ => response(perform(client, request)?),
    }
}

fn cell(value: &Value) -> Json {
    if let Value::File(db_core::FileValue::Inline(bytes)) = value {
        return json!({"kind":"File", "text":format!("{} bytes inline", bytes.len()), "raw":"", "deferred":true});
    }
    let encoded = serde_json::to_value(value).expect("server returned a valid value");
    let (kind, text) = match value {
        Value::Null => ("Null".to_string(), "NULL".to_string()),
        Value::Text(text) => ("Text".into(), text.clone()),
        _ => {
            let (kind, data) = encoded
                .as_object()
                .and_then(|object| object.iter().next())
                .expect("tagged value");
            // Times are shown as SQL text shows them; `raw` keeps the exact integers.
            let readable = match value {
                Value::Timestamp(_) | Value::Date(_) | Value::Time(_) | Value::Interval { .. } => {
                    db_core::cast_text(value).ok()
                }
                _ => None,
            };
            (
                kind.clone(),
                readable.unwrap_or_else(|| serde_json::to_string(data).expect("valid value")),
            )
        }
    };
    json!({"kind":kind, "text":text, "raw":serde_json::to_string(value).expect("valid value")})
}

fn response(output: Output) -> Result<Json> {
    let encoded = serde_json::to_value(&output)?;
    let (kind, payload) = if let Some(kind) = encoded.as_str() {
        (kind.to_string(), Json::Null)
    } else {
        let (kind, payload) = encoded
            .as_object()
            .and_then(|o| o.iter().next())
            .ok_or("Invalid native output")?;
        (kind.clone(), payload.clone())
    };
    let data_raw = serde_json::to_string(&payload)?;
    // Keep one exact payload copy; pretty diagnostics must not overflow the frame.
    let raw = if data_raw.len() <= 64 * 1024 {
        serde_json::to_string_pretty(&output)?
    } else {
        String::new()
    };
    let mut result = match output {
        Output::Catalog(tables) => json!({"kind":"Catalog", "tables": tables}),
        Output::Rows {
            columns,
            rows,
            affected,
        } => {
            json!({"kind":"Rows", "columns":columns, "rows":rows.iter().map(|row| row.iter().map(cell).collect::<Vec<_>>()).collect::<Vec<_>>(), "affected":affected.to_string(), "raw":raw})
        }
        Output::Receipt(_) => json!({"kind":"Receipt", "raw":raw}),
        Output::Outcome(receipt) => json!({"kind":"Outcome", "found":receipt.is_some(), "raw":raw}),
        _ => json!({"kind":kind}),
    };
    result["raw"] = json!(raw);
    result["data_raw"] = json!(data_raw);
    Ok(result)
}

fn error_response(error: &(dyn std::error::Error + 'static)) -> Json {
    if error.is::<crate::schema::Rejected>() {
        return json!({"ok":false,"error":error.to_string(),"error_code":"SchemaRejected","unknown_outcome":false});
    }
    let code = error
        .downcast_ref::<db_client::ClientError>()
        .and_then(|error| {
            if let db_client::ClientError::Database(error) = error {
                let encoded = serde_json::to_value(error).ok()?;
                encoded
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| encoded.as_object()?.keys().next().cloned())
            } else {
                None
            }
        });
    let uncertain = code.as_deref().is_none_or(|code| {
        matches!(
            code,
            "CommitUnknown"
                | "UploadUnknown"
                | "ReceiptExpired"
                | "StorageUnavailable"
                | "Corruption"
        )
    });
    json!({"ok":false,"error":error.to_string(),"error_code":code,"unknown_outcome":uncertain})
}

fn request_error(error: &(dyn std::error::Error + 'static), action: &Action) -> Json {
    let handshake = matches!(action, Action::Native { operation, .. }
        if matches!(serde_json::from_str::<Operation>(operation), Ok(Operation::Capabilities)));
    if handshake
        && matches!(
            error.downcast_ref::<db_client::ClientError>(),
            Some(db_client::ClientError::Transport { .. } | db_client::ClientError::Protocol(_))
        )
    {
        // Capability discovery cannot mutate data, even when an older server closes its socket.
        json!({"ok":false,"error":format!("{STUDIO_COMPATIBILITY} Handshake failed: {error}"),"error_code":"StudioHandshakeFailed","unknown_outcome":false})
    } else {
        error_response(error)
    }
}

/// A browser tab owns one native connection; EOF or a poisoned transport drops all its transactions.
pub fn bridge_session(path: &Path) -> Result<()> {
    let (database, namespace) = profiles::defaults(path, "default")?;
    bridge_context_session(path, "default", &database, &namespace)
}
pub fn bridge_session_args(args: &[String]) -> Result<()> {
    let path = Path::new(args.first().ok_or("Studio client path missing")?);
    let mut connection = "default";
    let mut database = "default";
    let mut namespace = "public";
    let mut options = args[1..].iter();
    while let Some(option) = options.next() {
        let value = options.next().ok_or("Studio context value missing")?;
        match option.as_str() {
            "--connection" => connection = value,
            "--database" => database = value,
            "--namespace" => namespace = value,
            _ => return Err("Unknown Studio session option".into()),
        }
    }
    bridge_context_session(path, connection, database, namespace)
}
fn connect_context(path: &Path, profile: &str, database: &str, namespace: &str) -> Result<Client> {
    let config = profiles::resolve(path, profile)?;
    let mut client = Client::connect(&config)?;
    let capabilities = client.execute(None, db_client::request_id(), Operation::Capabilities)?;
    check_capabilities(&capabilities)?;
    client.execute(
        None,
        db_client::request_id(),
        Operation::DatabaseSelect {
            name: database.into(),
        },
    )?;
    client.execute(
        None,
        db_client::request_id(),
        Operation::NamespaceSelect {
            name: namespace.into(),
        },
    )?;
    Ok(client)
}
fn bridge_context_session(
    path: &Path,
    profile: &str,
    database: &str,
    namespace: &str,
) -> Result<()> {
    let mut client = None;
    let mut input = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    loop {
        let mut bytes = Vec::new();
        let read = input
            .by_ref()
            .take(MAX_INPUT + 1)
            .read_until(b'\n', &mut bytes)?;
        if read == 0 {
            return Ok(());
        }
        if bytes.len() as u64 > MAX_INPUT || bytes.last() != Some(&b'\n') {
            return Err("Studio frame exceeds 16 MiB or is incomplete".into());
        }
        let request = request(std::str::from_utf8(&bytes)?)?;
        let start = Instant::now();
        let result = if let Some(client) = client.as_mut() {
            answer(client, &request)
        } else {
            match connect_context(path, profile, database, namespace) {
                Ok(mut connected) => {
                    let result = answer(&mut connected, &request);
                    client = Some(connected);
                    result
                }
                Err(error) => {
                    let envelope = json!({"ok":false,"kind":"Error","request_id":request.request_id,"elapsed_ms":start.elapsed().as_millis(),"error":format!("Workspace connection failed before submitting request: {error}"),"error_code":"StudioContextFailed","unknown_outcome":false});
                    serde_json::to_writer(&mut stdout, &envelope)?;
                    stdout.write_all(b"\n")?;
                    stdout.flush()?;
                    return Ok(());
                }
            }
        };
        let poisoned = result.as_ref().err().is_some_and(|error| {
            error
                .downcast_ref::<db_client::ClientError>()
                .is_some_and(|error| {
                    matches!(
                        error,
                        db_client::ClientError::Transport { .. }
                            | db_client::ClientError::Protocol(_)
                    )
                })
        });
        let mut envelope = match result {
            Ok(mut value) => {
                value["ok"] = json!(true);
                value
            }
            Err(error) => request_error(error.as_ref(), &request.action),
        };
        envelope["request_id"] = json!(request.request_id);
        envelope["elapsed_ms"] = json!(start.elapsed().as_millis());
        let bytes = encode_response(&envelope, db_core::wire::MAX_FRAME).unwrap_or_else(|_| {
            serde_json::to_vec(&json!({"ok":false,"request_id":request.request_id,"error":"Studio response exceeds 16 MiB; narrow the query"})).expect("valid error response")
        });
        stdout.write_all(&bytes)?;
        stdout.write_all(b"\n")?;
        stdout.flush()?;
        if poisoned {
            return Err("Studio transport stopped; request outcome may be unknown".into());
        }
    }
}

fn encode_response(value: &Json, limit: usize) -> Result<Vec<u8>> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.bytes.len().saturating_add(bytes.len()) > self.limit {
                return Err(std::io::Error::other(
                    "Studio response exceeds 16 MiB; narrow the query",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut output, value)?;
    Ok(output.bytes)
}

/// One bounded request per process; transport errors are never retried.
pub fn bridge(path: &Path) -> Result<()> {
    let mut text = String::new();
    std::io::stdin()
        .take(MAX_INPUT + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_INPUT {
        return Err("Studio request exceeds 16 MiB".into());
    }
    let request = request(&text)?;
    let start = Instant::now();
    let result = (|| {
        let config = client_config(path)?;
        let mut client = Client::connect(&config)?;
        answer(&mut client, &request)
    })();
    let envelope = match result {
        Ok(mut value) => {
            value["ok"] = json!(true);
            value
        }
        Err(error) => request_error(error.as_ref(), &request.action),
    };
    let mut envelope = envelope;
    envelope["request_id"] = json!(request.request_id);
    envelope["elapsed_ms"] = json!(start.elapsed().as_millis());
    let bytes = encode_response(&envelope, db_core::wire::MAX_FRAME).unwrap_or_else(|_| {
        serde_json::to_vec(&json!({"ok":false,"request_id":request.request_id,"error":"Studio response exceeds 16 MiB; narrow the query"})).expect("valid error response")
    });
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&bytes)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn maximum_inline_files_have_one_exact_payload_and_bounded_display_cells() {
        let value = Value::File(db_core::FileValue::Inline(vec![
            255;
            db_core::MAX_FILE_BYTES
        ]));
        let result = super::response(Output::Rows {
            columns: vec!["file".into()],
            rows: vec![vec![value.clone()]],
            affected: 0,
        })
        .unwrap();
        assert_eq!(result["rows"][0][0]["deferred"], true);
        assert_eq!(result["rows"][0][0]["raw"], "");
        assert!(
            result["rows"][0][0]["text"]
                .as_str()
                .unwrap()
                .contains("2097152")
        );
        assert_eq!(result["raw"], "");
        assert!(super::encode_response(&result, db_core::wire::MAX_FRAME).is_ok());
        let decoded: serde_json::Value =
            serde_json::from_str(result["data_raw"].as_str().unwrap()).unwrap();
        assert_eq!(
            decoded["rows"][0][0]["File"]["Inline"]
                .as_array()
                .unwrap()
                .len(),
            db_core::MAX_FILE_BYTES
        );
        drop((result, decoded));
        let access = super::response(Output::FileAccess(db_core::FileAccess::Inline(
            vec![255; db_core::MAX_FILE_BYTES],
        )))
        .unwrap();
        assert!(super::encode_response(&access, db_core::wire::MAX_FRAME).is_ok());
    }
    #[test]
    fn file_envelopes_exceed_json_document_limit_without_expanding_json_values() {
        let operation = serde_json::to_string(&db_core::wire::Operation::Insert {
            table: "files".into(),
            row: std::collections::BTreeMap::from([(
                "file".into(),
                Value::Bytes(vec![255; db_core::MAX_FILE_BYTES]),
            )]),
        })
        .unwrap();
        assert!(operation.len() > 1024 * 1024);
        let body = serde_json::json!({"request_id":"file-upload", "action":"native", "operation":operation}).to_string();
        assert!(super::request(&body).is_ok());
        let decoded: db_core::wire::Operation = serde_json::from_str(&operation).unwrap();
        assert!(matches!(decoded, db_core::wire::Operation::Insert { .. }));
        assert!(db_core::wire::parse_protocol_json(&operation).is_ok());
        assert!(db_core::parse_json(&format!("\"{}\"", "x".repeat(1024 * 1024))).is_err());
        assert!(db_core::wire::parse_protocol_json("{\"x\":1,\"x\":2}").is_err());
        assert!(super::request(&"x".repeat(db_core::wire::MAX_FRAME + 1)).is_err());
    }
    use super::*;
    #[test]
    fn studio_requires_a_matching_server_before_starting_the_web_process() {
        for version in [3, 4, 5] {
            let output = Output::Capabilities(db_core::Capabilities {
                studio_version: version,
                principal: "reader".into(),
                tenant: "team".into(),
                admin: false,
                limits: db_core::Limits::default(),
                features: vec![],
            });
            assert_eq!(
                check_capabilities(&output).is_ok(),
                version == STUDIO_PROTOCOL
            );
        }
        let error = check_capabilities(&Output::Ok).unwrap_err().to_string();
        assert!(error.contains("cargo run -p db-admin --bin unified-db -- restart"));
        assert!(error.contains("memory-only"));
    }
    #[test]
    fn unsupported_capability_handshake_is_read_only_but_writes_remain_unknown() {
        let error = db_client::ClientError::Transport {
            request_id: Some("retained-id".into()),
            source: std::io::ErrorKind::UnexpectedEof.into(),
        };
        let discovery = Action::Native {
            operation: "\"Capabilities\"".into(),
            transaction: None,
        };
        let response = request_error(&error, &discovery);
        assert_eq!(response["error_code"], "StudioHandshakeFailed");
        assert_eq!(response["unknown_outcome"], false);
        assert!(
            response["error"]
                .as_str()
                .unwrap()
                .contains("server protocol 4")
        );
        let mutation = Action::Native {
            operation: "\"Commit\"".into(),
            transaction: Some("1".into()),
        };
        assert_eq!(request_error(&error, &mutation)["unknown_outcome"], true);
        assert_eq!(
            request_error(
                &db_client::ClientError::Database(db_core::Error::Denied),
                &discovery
            )["error_code"],
            "Denied"
        );
    }
    #[test]
    fn known_transaction_failures_are_distinct_from_unknown_outcomes() {
        for error in [
            db_core::Error::SnapshotExpired,
            db_core::Error::Conflict,
            db_core::Error::NotFound,
        ] {
            let response = error_response(&db_client::ClientError::Database(error));
            assert_eq!(response["unknown_outcome"], false);
            assert!(response["error_code"].is_string());
        }
        for error in [
            db_core::Error::CommitUnknown,
            db_core::Error::UploadUnknown,
            db_core::Error::ReceiptExpired,
            db_core::Error::StorageUnavailable,
        ] {
            assert_eq!(
                error_response(&db_client::ClientError::Database(error))["unknown_outcome"],
                true
            );
        }
        assert_eq!(
            error_response(&db_client::ClientError::Protocol("lost frame"))["unknown_outcome"],
            true
        );
    }
    #[test]
    fn exact_values_are_displayed_without_javascript_rounding() {
        assert_eq!(cell(&Value::Int(i64::MAX))["text"], i64::MAX.to_string());
        let value = Value::Json(db_core::parse_json("{\"n\":9007199254740993}").unwrap());
        assert_eq!(cell(&value)["text"], "{\"n\":9007199254740993}");
        assert!(
            cell(&Value::Decimal {
                coefficient: i128::MAX,
                scale: 4
            })["text"]
                .as_str()
                .unwrap()
                .contains(&i128::MAX.to_string())
        );
        // Times read as SQL text; the exact integers stay in `raw`, and a value with
        // no text form falls back to its integers.
        let at = cell(&Value::Timestamp(1_795_428_000_250_000));
        assert_eq!(at["kind"], "Timestamp");
        assert_eq!(at["text"], "2026-11-23T10:00:00.250000Z");
        assert_eq!(at["raw"], "{\"Timestamp\":1795428000250000}");
        assert_eq!(cell(&Value::Date(20780))["text"], "2026-11-23");
        assert_eq!(
            cell(&Value::Time(36_930_300_000))["text"],
            "10:15:30.300000"
        );
        assert_eq!(
            cell(&Value::Timestamp(i64::MAX))["text"],
            i64::MAX.to_string()
        );
        let object = db_core::parse_json(
            r#"{"$serde_json::private::Number":"literal", "n":9007199254740993}"#,
        )
        .unwrap();
        let output = response(Output::Record {
            row: Some(std::collections::BTreeMap::from([(
                "doc".into(),
                Value::Json(object.clone()),
            )])),
            version: None,
        })
        .unwrap();
        let native = db_core::parse_json(output["data_raw"].as_str().unwrap()).unwrap();
        assert_eq!(native["row"]["doc"]["Json"], object);
    }
    #[test]
    fn browse_is_bounded_and_uses_only_authorized_identifiers() {
        assert!(
            request(r#"{"request_id":"a","action":"sql","query":"SELECT 1","parameters":"[]"}"#)
                .is_ok()
        );
        assert!(encode_response(&json!({"text":"too large"}), 5).is_err());
        let tables = vec![TableInfo {
            namespace: db_core::public_namespace(),
            name: "items".into(),
            columns: vec![db_core::wire::ColumnInfo {
                name: "id".into(),
                data_type: "Int".into(),
                nullable: false,
            }],
            primary_key: vec!["id".into()],
            storage: db_core::StoragePolicy::Durable,
        }];
        assert_eq!(
            browse_query(&tables, "items", 2, 25, None, false).unwrap(),
            "SELECT \"id\" FROM \"items\" ORDER BY \"id\" LIMIT 26 OFFSET 50"
        );
        assert!(browse_query(&tables, "items; DROP TABLE items", 0, 25, None, false).is_err());
        assert!(browse_query(&tables, "items", 0, 25, Some("secret"), false).is_err());
        assert!(browse_query(&tables, "items", usize::MAX, 100, None, false).is_err());
        assert!(browse_query(&tables, "items", 0, 1000, None, false).is_err());
        assert!(request(r#"{"request_id":"a","action":"sql","query":"SELECT 1","parameters":"[]","admin":true}"#).is_err());
        assert!(request(r#"{"request_id":"a","action":"sql","query":"SELECT 1","query":"SELECT 2","parameters":"[]"}"#).is_err());
    }
}
