#![cfg(unix)]
use db_client::{Client, ClientConfig, request_id};
use db_core::{
    Value,
    wire::{Operation, Output},
};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Output as ProcessOutput, Stdio},
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const BIN: &str = env!("CARGO_BIN_EXE_unified-db");

struct Local {
    directory: tempfile::TempDir,
    root: PathBuf,
    port: u16,
}
impl Local {
    fn new() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let root = directory.path().join("home");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        Self {
            directory,
            root,
            port,
        }
    }
    fn command(&self, args: &[&str]) -> ProcessOutput {
        let output = command(&self.root, args);
        if !output.status.success() {
            eprintln!(
                "command {args:?}, server log: {}",
                fs::read_to_string(self.root.join("logs/server.log")).unwrap_or_default()
            );
        }
        output
    }
    fn start(&self) {
        success(self.command(&["start", "--port", &self.port.to_string()]));
    }
    fn client(&self) -> ClientConfig {
        serde_json::from_slice(&fs::read(self.root.join("client.json")).unwrap()).unwrap()
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        let _ = self.command(&["stop"]);
        let _ = self.directory.path();
    }
}
fn command(root: &Path, args: &[&str]) -> ProcessOutput {
    Command::new(BIN)
        .arg("--home")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}
fn success(output: ProcessOutput) -> String {
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn one_command_bootstraps_mtls_and_restart_preserves_durable_rows() {
    let local = Local::new();
    local.start();
    assert!(success(local.command(&["status"])).contains("Ready: true"));
    assert!(success(local.command(&["start"])).contains("already running"));
    let mut invalid = UnixStream::connect(local.root.join("control.sock")).unwrap();
    invalid.write_all(b"invalid!\n").unwrap();
    drop(invalid);
    assert!(success(local.command(&["status"])).contains("Ready: true"));
    let key = fs::read(local.root.join("keys/database.key")).unwrap();
    success(local.command(&[
        "sql",
        "CREATE TABLE smoke (id TEXT PRIMARY KEY, message TEXT NOT NULL)",
    ]));
    success(local.command(&["sql", "INSERT INTO smoke VALUES ('one','durable')"]));
    let result: serde_json::Value = serde_json::from_str(&success(
        local.command(&["sql", "SELECT message FROM smoke"]),
    ))
    .unwrap();
    assert_eq!(result["Rows"]["rows"][0][0]["Text"], "durable");
    success(local.command(&["restart"]));
    assert_eq!(fs::read(local.root.join("keys/database.key")).unwrap(), key);
    let result: serde_json::Value = serde_json::from_str(&success(
        local.command(&["sql", "SELECT message FROM smoke"]),
    ))
    .unwrap();
    assert_eq!(result["Rows"]["rows"][0][0]["Text"], "durable");
    let outside = tempfile::tempdir_in("/tmp").unwrap();
    let output = Command::new(BIN)
        .env("UNIFIED_DB_HOME", &local.root)
        .current_dir(outside.path())
        .arg("status")
        .output()
        .unwrap();
    assert!(success(output).contains("Ready: true"));
    success(local.command(&["stop"]));
    assert!(!local.command(&["status"]).status.success());
    assert!(success(local.command(&["stop"])).contains("not running"));
}

#[test]
fn independent_profiles_do_not_trust_each_others_certificates() {
    let first = Local::new();
    let second = Local::new();
    first.start();
    success(second.command(&["init", "--port", &second.port.to_string()]));
    let mut config = second.client();
    config.address = first.client().address;
    assert!(Client::connect(&config).is_err());
    let mut client = Client::connect(&first.client()).unwrap();
    assert!(
        matches!(client.execute(None, request_id(), Operation::Sql { query:"SELECT 1".into(), params:Vec::new() }).unwrap(), Output::Rows { rows, .. } if rows == vec![vec![Value::Int(1)]])
    );
}

#[test]
fn busy_port_fails_without_replacing_existing_keys_or_claiming_readiness() {
    let local = Local::new();
    success(local.command(&["init", "--port", &local.port.to_string()]));
    let key = fs::read(local.root.join("keys/database.key")).unwrap();
    let _listener = TcpListener::bind(("127.0.0.1", local.port)).unwrap();
    let started = local.command(&["start"]);
    assert!(!started.status.success());
    assert!(!String::from_utf8_lossy(&started.stdout).contains("ready"));
    assert_eq!(fs::read(local.root.join("keys/database.key")).unwrap(), key);
    assert!(local.root.join("logs/server.log").is_file());
}

#[test]
fn studio_bridge_uses_mtls_exact_values_receipts_and_bounded_pages() {
    use std::process::Stdio;
    let local = Local::new();
    local.start();
    let bridge = |body: serde_json::Value| -> serde_json::Value {
        let mut process = Command::new(BIN)
            .arg("_studio-request")
            .arg(local.root.join("client.json"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        process
            .stdin
            .take()
            .unwrap()
            .write_all(serde_json::to_string(&body).unwrap().as_bytes())
            .unwrap();
        serde_json::from_str(&success(process.wait_with_output().unwrap())).unwrap()
    };
    let sql = |query: &str, id: &str| {
        bridge(
            serde_json::json!({"action":"sql", "request_id":id, "query":query, "parameters":"[]"}),
        )
    };
    assert_eq!(
        sql(
            "CREATE TABLE studio (id BIGINT PRIMARY KEY, value TEXT NOT NULL)",
            "studio-create"
        )["kind"],
        "Receipt"
    );
    for id in 0..26 {
        assert_eq!(
            sql(
                &format!(
                    "INSERT INTO studio VALUES ({}, 'value')",
                    9_007_199_254_740_993_i64 + id
                ),
                &format!("studio-insert-{id}")
            )["kind"],
            "Receipt"
        );
    }
    let catalog = bridge(serde_json::json!({"action":"catalog", "request_id":"studio-catalog"}));
    assert_eq!(catalog["tables"][0]["name"], "studio");
    let browse = |page| {
        bridge(
            serde_json::json!({"action":"browse", "request_id":format!("studio-page-{page}"), "table":"studio", "page":page, "page_size":25, "sort":null, "descending":false}),
        )
    };
    let first = browse(0);
    assert_eq!(first["rows"].as_array().unwrap().len(), 26);
    assert_eq!(first["rows"][0][0]["text"], "9007199254740993");
    let second = browse(1);
    assert_eq!(second["rows"].as_array().unwrap().len(), 1);
    assert_eq!(second["rows"][0][0]["text"], "9007199254741018");
    let outcome = bridge(
        serde_json::json!({"action":"outcome", "request_id":"studio-reconcile", "id":"studio-insert-0"}),
    );
    assert_eq!(outcome["found"], true);
    let invalid = bridge(
        serde_json::json!({"action":"browse", "request_id":"studio-invalid", "table":"studio", "page":0, "page_size":1001, "sort":null, "descending":false}),
    );
    assert_eq!(invalid["ok"], false);
    assert_eq!(
        sql("SELECT COUNT(*) FROM studio", "studio-count")["rows"][0][0]["text"],
        "26"
    );
}

struct StudioSession {
    child: Child,
    input: Option<ChildStdin>,
    responses: Receiver<String>,
    reader: Option<JoinHandle<()>>,
}
impl StudioSession {
    fn new(local: &Local) -> Self {
        let mut child = Command::new(BIN)
            .arg("_studio-session")
            .arg(local.root.join("client.json"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = child.stdout.take().unwrap();
        let (send, responses) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            responses,
            reader: Some(reader),
        }
    }
    fn send(&mut self, request: &serde_json::Value) {
        let input = self.input.as_mut().unwrap();
        serde_json::to_writer(&mut *input, request).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }
    fn exchange(&mut self, request: serde_json::Value) -> serde_json::Value {
        self.send(&request);
        let line = self
            .responses
            .recv_timeout(Duration::from_secs(10))
            .expect("Rust Studio bridge must return one response frame");
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["request_id"], request["request_id"]);
        response
    }
    fn native(&mut self, transaction: Option<&str>, operation: Operation) -> serde_json::Value {
        self.native_id(transaction, operation, &request_id())
    }
    fn native_id(
        &mut self,
        transaction: Option<&str>,
        operation: Operation,
        id: &str,
    ) -> serde_json::Value {
        self.exchange(serde_json::json!({"request_id":id,"action":"native","transaction":transaction,"operation":serde_json::to_string(&operation).unwrap()}))
    }
    fn sql(&mut self, transaction: Option<&str>, query: &str) -> serde_json::Value {
        self.native(
            transaction,
            Operation::Sql {
                query: query.into(),
                params: vec![],
            },
        )
    }
    fn begin(&mut self) -> String {
        let response = self.native(None, Operation::Begin);
        assert_eq!(response["kind"], "Transaction");
        response["data_raw"].as_str().unwrap().into()
    }
    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "Rust Studio bridge must stop after disconnect"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn eof(mut self) -> ExitStatus {
        self.input.take();
        self.wait()
    }
    fn kill(mut self) {
        self.child.kill().unwrap();
        self.wait();
    }
}
impl Drop for StudioSession {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[test]
fn persistent_studio_tabs_isolate_transactions_savepoints_and_exact_native_values() {
    let local = Local::new();
    local.start();
    let mut first = StudioSession::new(&local);
    let mut second = StudioSession::new(&local);
    assert_eq!(
        first.sql(
            None,
            "CREATE TABLE studio_tx (id BIGINT PRIMARY KEY, value TEXT NOT NULL)"
        )["kind"],
        "Receipt"
    );
    let tx = first.begin();
    assert_eq!(
        first.sql(
            Some(&tx),
            "INSERT INTO studio_tx VALUES (9007199254740993, 'kept')"
        )["ok"],
        true
    );
    let own = first.sql(Some(&tx), "SELECT id FROM studio_tx");
    assert_eq!(own["rows"][0][0]["text"], "9007199254740993");
    assert!(
        own["data_raw"]
            .as_str()
            .unwrap()
            .contains("9007199254740993")
    );
    let sql_action = first.exchange(serde_json::json!({"request_id":"tx-sql-action","action":"sql","transaction":tx,"query":"SELECT id FROM studio_tx","parameters":"[]"}));
    assert_eq!(sql_action["rows"][0][0]["text"], "9007199254740993");
    let browse_action = first.exchange(serde_json::json!({"request_id":"tx-browse-action","action":"browse","transaction":tx,"table":"studio_tx","page":0,"page_size":25,"sort":null,"descending":false}));
    assert_eq!(browse_action["rows"][0][0]["text"], "9007199254740993");
    assert_eq!(
        second.sql(None, "SELECT COUNT(*) FROM studio_tx")["rows"][0][0]["text"],
        "0"
    );
    let foreign = second.sql(Some(&tx), "SELECT id FROM studio_tx");
    assert_eq!(foreign["ok"], false);
    assert!(foreign["error"].as_str().unwrap().contains("not found"));
    let savepoint = first.native(Some(&tx), Operation::Savepoint);
    let savepoint: u64 = serde_json::from_str(savepoint["data_raw"].as_str().unwrap()).unwrap();
    assert_eq!(
        first.sql(
            Some(&tx),
            "INSERT INTO studio_tx VALUES (9007199254740994, 'discarded')"
        )["ok"],
        true
    );
    assert_eq!(
        first.native(Some(&tx), Operation::RollbackTo { savepoint })["ok"],
        true
    );
    assert_eq!(
        first.sql(Some(&tx), "SELECT COUNT(*) FROM studio_tx")["rows"][0][0]["text"],
        "1"
    );
    let commit = first.native_id(Some(&tx), Operation::Commit, "studio-explicit-commit");
    assert_eq!(commit["kind"], "Receipt");
    assert_eq!(
        second.native(
            None,
            Operation::Outcome {
                id: "studio-explicit-commit".into()
            }
        )["found"],
        true
    );
    assert_eq!(
        second.sql(None, "SELECT COUNT(*) FROM studio_tx")["rows"][0][0]["text"],
        "1"
    );
    assert!(first.eof().success());
    assert!(second.eof().success());
}

#[test]
fn studio_disconnect_rolls_back_and_lost_commit_responses_reconcile_without_replay() {
    let local = Local::new();
    local.start();
    let mut observer = StudioSession::new(&local);
    assert_eq!(
        observer.sql(
            None,
            "CREATE TABLE studio_disconnect (id BIGINT PRIMARY KEY, value TEXT NOT NULL)"
        )["kind"],
        "Receipt"
    );
    let mut abandoned = StudioSession::new(&local);
    let tx = abandoned.begin();
    assert_eq!(
        abandoned.sql(
            Some(&tx),
            "INSERT INTO studio_disconnect VALUES (1, 'EOF rollback')"
        )["ok"],
        true
    );
    assert!(abandoned.eof().success());
    let mut killed = StudioSession::new(&local);
    let killed_tx = killed.begin();
    assert_eq!(
        killed.sql(
            Some(&killed_tx),
            "INSERT INTO studio_disconnect VALUES (2, 'kill rollback')"
        )["ok"],
        true
    );
    killed.kill();
    assert_eq!(
        observer.sql(None, "SELECT COUNT(*) FROM studio_disconnect")["rows"][0][0]["text"],
        "0"
    );
    assert_eq!(
        observer.native(
            None,
            Operation::Outcome {
                id: "never-committed".into()
            }
        )["found"],
        false
    );
    let mut reconnect = StudioSession::new(&local);
    assert_eq!(
        reconnect.sql(Some(&tx), "SELECT * FROM studio_disconnect")["ok"],
        false
    );
    let tx = reconnect.begin();
    assert_eq!(
        reconnect.sql(
            Some(&tx),
            "INSERT INTO studio_disconnect VALUES (9007199254740993, 'committed once')"
        )["ok"],
        true
    );
    reconnect.send(&serde_json::json!({"request_id":"lost-studio-commit-response","action":"native","transaction":tx,"operation":"\"Commit\""}));
    // Drop the response deliberately; receipt lookup, never mutation replay, resolves the outcome.
    assert!(reconnect.eof().success());
    assert_eq!(
        observer.native(
            None,
            Operation::Outcome {
                id: "lost-studio-commit-response".into()
            }
        )["found"],
        true
    );
    assert_eq!(
        observer.sql(None, "SELECT COUNT(*) FROM studio_disconnect")["rows"][0][0]["text"],
        "1"
    );
    assert_eq!(
        observer.sql(None, "SELECT id FROM studio_disconnect")["rows"][0][0]["text"],
        "9007199254740993"
    );
    assert!(observer.eof().success());
}

#[test]
fn persistent_studio_bridge_rejects_oversized_and_incomplete_input_frames() {
    let local = Local::new();
    local.start();
    for frame in [
        vec![b' '; db_core::wire::MAX_FRAME + 1],
        b"{\"request_id\":\"incomplete\",\"action\":\"catalog\"}".to_vec(),
    ] {
        let mut session = StudioSession::new(&local);
        // The child may close stdin immediately upon detecting the oversized frame.
        let _ = session.input.as_mut().unwrap().write_all(&frame);
        session.input.take();
        assert!(!session.wait().success());
        assert!(
            session
                .responses
                .recv_timeout(Duration::from_secs(1))
                .is_err()
        );
    }
    let mut session = StudioSession::new(&local);
    assert_eq!(session.native(None, Operation::Capabilities)["ok"], true);
    assert!(session.eof().success());
}
