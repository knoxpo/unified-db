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

/// The schema file workflow against a real server: push converges, diff is a dry run,
/// pull round-trips, and data loss needs explicit consent.
#[test]
fn schema_push_diff_and_pull_work_over_the_native_protocol() {
    let local = Local::new();
    local.start();
    let file = local.directory.path().join("schema.udb");
    let path = file.to_str().unwrap();
    let v1 = r#"
        enum Role { ADMIN MEMBER }
        model User {
          id    Int  @id
          email Text @unique
          role  Role @default(MEMBER)
          nick  Text?
          posts Post[]
          @@map("users")
        }
        model Post {
          id       Int  @id
          authorId Int
          title    Text
          author   User @relation(fields: [authorId], references: [id], onDelete: Cascade)
          @@namespace("blog")
          @@index([title])
        }
    "#;
    fs::write(&file, v1).unwrap();
    assert!(success(local.command(&["schema", "validate", path])).contains("2 models, 1 enums"));

    // A dry run reports the plan and leaves the database untouched.
    let preview = success(local.command(&["schema", "diff", path]));
    assert!(
        preview.contains("would apply:") && preview.contains("create collection blog.Post"),
        "{preview}"
    );
    assert!(
        !local
            .command(&["sql", "SELECT id FROM users"])
            .status
            .success()
    );

    let applied = local.command(&["schema", "push", path]);
    assert!(String::from_utf8_lossy(&applied.stderr).contains("request_id="));
    assert!(success(applied).contains("applied:"));
    assert!(success(local.command(&["schema", "push", path])).contains("already matches"));
    success(local.command(&["sql", "INSERT INTO users VALUES (1, 'a@x', 'ADMIN', NULL)"]));
    success(local.command(&["sql", "INSERT INTO blog.\"Post\" VALUES (10, 1, 'hello')"]));
    // The relation is enforced by the core, not by the tool.
    assert!(
        !local
            .command(&["sql", "INSERT INTO blog.\"Post\" VALUES (11, 2, 'orphan')"])
            .status
            .success()
    );

    // Pulling prints a schema that plans nothing against the same database.
    let pulled = local.directory.path().join("pulled.udb");
    success(local.command(&["schema", "pull", pulled.to_str().unwrap()]));
    let text = fs::read_to_string(&pulled).unwrap();
    assert!(
        text.contains("@relation(fields: [authorId], references: [id], onDelete: Cascade)"),
        "{text}"
    );
    assert!(
        success(local.command(&["schema", "diff", pulled.to_str().unwrap()]))
            .contains("already matches")
    );
    assert!(
        !local
            .command(&["schema", "pull", pulled.to_str().unwrap()])
            .status
            .success()
    );

    // Dropping a field is refused until the loss is accepted; rows and renames survive.
    let v2 = v1
        .replace("nick  Text?", "")
        .replace("email Text @unique", "mail Text @unique @was(\"email\")");
    fs::write(&file, v2).unwrap();
    let refused = local.command(&["schema", "push", path]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--accept-data-loss"));
    success(local.command(&["schema", "push", path, "--accept-data-loss"]));
    let result: serde_json::Value =
        serde_json::from_str(&success(local.command(&["sql", "SELECT mail FROM users"]))).unwrap();
    assert_eq!(result["Rows"]["rows"][0][0]["Text"], "a@x");
    assert!(
        !local
            .command(&["sql", "SELECT nick FROM users"])
            .status
            .success()
    );

    // Studio's bridge runs the same plan: diff is a dry run, push commits, and a push that
    // discards data needs consent.
    let mut session = StudioSession::new(&local);
    let has_extra = || {
        local
            .command(&["sql", "SELECT extra FROM users"])
            .status
            .success()
    };
    let pulled =
        session.exchange(serde_json::json!({"request_id":request_id(),"action":"schema_pull"}));
    assert_eq!(pulled["kind"], "Schema", "{pulled}");
    let live = pulled["source"].as_str().unwrap().to_string();
    let wider = live.replacen("  mail  Text\n", "  mail  Text\n  extra Text?\n", 1);
    assert_ne!(wider, live, "{live}");
    let diff = |source: &str| serde_json::json!({"request_id":request_id(),"action":"schema_diff","source":source,"prune":false});
    let same = session.exchange(diff(&live));
    assert_eq!(
        (&same["ok"], &same["summary"]),
        (&serde_json::json!(true), &serde_json::json!([])),
        "{same}"
    );
    let preview = session.exchange(diff(&wider));
    assert_eq!(preview["applied"], false, "{preview}");
    assert_eq!(preview["summary"].as_array().unwrap().len(), 1, "{preview}");
    assert!(!has_extra());
    let mut ask = |source: &str, accept: bool| {
        session.exchange(serde_json::json!({"request_id":request_id(),"action":"schema_push","source":source,"prune":false,"accept_data_loss":accept}))
    };
    assert_eq!(ask(&wider, false)["applied"], true);
    assert!(has_extra());
    let refused = ask(&live, false);
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("discards data"));
    // Nothing was submitted, so the outcome is known.
    assert_eq!(refused["unknown_outcome"], false);
    assert!(has_extra());
    assert_eq!(ask(&live, true)["applied"], true);
    assert!(!has_extra());
    let broken = ask("model A {\n  id Money @id\n}\n", false);
    assert!(
        broken["error"]
            .as_str()
            .unwrap()
            .contains("schema:2:3: unknown type `Money`"),
        "{broken}"
    );
    assert_eq!(broken["unknown_outcome"], false);
    drop(session);

    let invalid = local.directory.path().join("invalid.udb");
    fs::write(&invalid, "model A {\n  id Money @id\n}\n").unwrap();
    let rejected = local.command(&["schema", "validate", invalid.to_str().unwrap()]);
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("invalid.udb:2:3: unknown type `Money`")
    );
}

/// The ORM runtime over the real protocol: a lone write returns only a receipt, so every
/// write must run in an explicit transaction to see its rows; this proves it does.
#[test]
fn the_orm_runtime_works_over_the_native_protocol() {
    use db_orm::{Filter, Nested, Node, Orm, OrmError, Quantifier, Query, Write};
    let local = Local::new();
    local.start();
    let source = include_str!("../../db-orm/src/shop.udb");
    let file = local.directory.path().join("shop.udb");
    fs::write(&file, source).unwrap();
    success(local.command(&["schema", "push", file.to_str().unwrap()]));
    let out = local.directory.path().join("generated");
    let generated = success(local.command(&[
        "generate",
        file.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
        "--emit-ir",
    ]));
    assert!(generated.contains("5 models"));
    assert!(
        fs::read_to_string(out.join("unified_db.rs"))
            .unwrap()
            .starts_with("// @generated")
    );

    // Diagrams are generated the same way, and never replace a file somebody else wrote.
    let diagrams = |list: &str| {
        local.command(&[
            "generate",
            file.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--lang",
            "mermaid",
            "--diagrams",
            list,
        ])
    };
    assert!(success(diagrams("er")).contains("er.mmd"));
    let er = fs::read_to_string(out.join("er.mmd")).unwrap();
    assert!(er.starts_with("%% @generated") && er.contains("erDiagram"));
    success(diagrams("er"));
    fs::write(out.join("class.mmd"), "classDiagram\n").unwrap();
    let refused = diagrams("er,class");
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("was not generated"));
    assert_eq!(
        fs::read_to_string(out.join("class.mmd")).unwrap(),
        "classDiagram\n"
    );
    assert!(!diagrams("er,flow").status.success());

    // The emitted schema model is all a client in any language needs to describe the data.
    let client = Client::connect(&local.client()).unwrap();
    let mut orm = Orm::from_json(
        client,
        &fs::read_to_string(out.join("schema.json")).unwrap(),
    )
    .unwrap();
    let text = |value: &str| Value::Text(value.into());
    let pairs = |pairs: &[(&str, Value)]| -> Vec<(String, Value)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    let ann = Write {
        values: pairs(&[("email", text("ann@x")), ("name", text("Ann"))]),
        nested: vec![(
            "posts".into(),
            Nested::Create(vec![
                Write {
                    values: pairs(&[("id", Value::Int(1)), ("title", text("native protocol"))]),
                    nested: vec![],
                },
                Write {
                    values: pairs(&[("id", Value::Int(2)), ("title", text("second"))]),
                    nested: vec![],
                },
            ]),
        )],
    };
    let created = orm.create("User", ann, &Query::default()).unwrap();
    assert!(matches!(created["id"], Node::Value(Value::Uuid(_))));
    assert_eq!(created["role"], Node::Value(text("MEMBER")));

    let with_posts = Query {
        filter: Some(Filter::Relation {
            relation: "posts".into(),
            quantifier: Quantifier::Some,
            filter: Some(Box::new(Filter::eq("title", text("second")))),
        }),
        include: vec![(
            "posts".into(),
            Query {
                order: vec![("id".into(), true)],
                ..Query::default()
            },
        )],
        ..Query::default()
    };
    let users = orm.find_many("User", &with_posts).unwrap();
    let Node::Many(posts) = &users[0]["posts"] else {
        panic!()
    };
    assert_eq!(
        posts.iter().map(|p| p["id"].clone()).collect::<Vec<_>>(),
        [Node::Value(Value::Int(2)), Node::Value(Value::Int(1))]
    );
    assert_eq!(
        orm.update_many("Post", None, pairs(&[("views", Value::Int(3))]))
            .unwrap(),
        2
    );
    assert_eq!(
        orm.search("Post", "post_text", "protocol", 5)
            .unwrap()
            .len(),
        1
    );

    // A failed transaction leaves no rows, and the connection stays usable.
    let failed: Result<(), OrmError> = orm.transaction(|orm| {
        orm.create(
            "User",
            Write {
                values: pairs(&[("email", text("bob@x")), ("name", text("Bob"))]),
                nested: vec![],
            },
            &Query::default(),
        )?;
        orm.create(
            "User",
            Write {
                values: pairs(&[("email", text("ann@x")), ("name", text("Duplicate"))]),
                nested: vec![],
            },
            &Query::default(),
        )?;
        Ok(())
    });
    assert!(failed.is_err());
    assert_eq!(orm.count("User", None).unwrap(), 1);
    // Rows written through the ORM are ordinary rows to every other adapter.
    let result: serde_json::Value = serde_json::from_str(&success(local.command(&[
        "sql",
        "SELECT \"title\" FROM blog.\"Post\" WHERE \"views\" = 3 ORDER BY \"id\"",
    ])))
    .unwrap();
    assert_eq!(result["Rows"]["rows"][0][0]["Text"], "native protocol");
}

/// The TypeScript runtime and a generated TypeScript client against a started server: its own
/// TLS, framing, lossless numbers, SQL and transactions, with no Rust client in between.
/// Opt-in because it needs Node 22.18 or later on PATH.
#[test]
#[ignore = "needs Node 22.18+; run with --ignored"]
fn the_typescript_client_works_over_the_native_protocol() {
    let local = Local::new();
    local.start();
    let package = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../clients/typescript");
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("../db-orm/src/shop.udb");
    success(local.command(&["schema", "push", schema.to_str().unwrap()]));
    let output = Command::new("node")
        .args(["--test", "test/client.test.ts"])
        .current_dir(&package)
        .env("UNIFIED_DB_CLIENT", local.root.join("client.json"))
        .output()
        .expect("node is on PATH");
    let report = success(output);
    // The end-to-end case ran rather than being skipped, and nothing else was skipped either.
    assert!(
        report.contains("pass 8") && report.contains("skipped 0"),
        "{report}"
    );
    // Rows written by the TypeScript client are ordinary rows to every other adapter.
    let result: serde_json::Value = serde_json::from_str(&success(
        local.command(&["sql", "SELECT \"email\" FROM \"User\" ORDER BY \"email\""]),
    ))
    .unwrap();
    let emails: Vec<&str> = result["Rows"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[0]["Text"].as_str().unwrap())
        .collect();
    assert_eq!(emails, ["ann@x", "cy@x", "dee@x"]);
}

#[test]
fn the_schema_language_server_speaks_over_standard_streams() {
    use std::io::Write as _;
    // Offline: no profile, no server, and nothing but protocol frames on standard output.
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(BIN)
        .arg("--home")
        .arg(home.path())
        .args(["schema", "lsp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let frame = |message: serde_json::Value| {
        let body = message.to_string();
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let uri = "file:///schema.udb";
    let text = "model User {\n  id Uuid @id\n  email Text @unknown\n}\n";
    let input = [
        frame(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})),
        frame(serde_json::json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {"uri": uri, "text": text}}})),
        frame(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/completion", "params": {"textDocument": {"uri": uri}, "position": {"line": 2, "character": 14}}})),
        frame(serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "shutdown"})),
        frame(serde_json::json!({"jsonrpc": "2.0", "method": "exit"})),
    ]
    .concat();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let out = success(output);
    assert!(out.starts_with("Content-Length: "), "{out}");
    assert!(out.contains("\"documentFormattingProvider\":true"));
    assert!(out.contains("textDocument/publishDiagnostics"));
    assert!(out.contains(&format!(
        "{:?}",
        db_schema::parse(text).unwrap_err().message
    )));
    assert!(out.contains("\"label\":\"unique\""));
    assert!(out.contains("\"id\":3"));

    // `schema format` keeps comments, which the canonical printer cannot.
    let file = home.path().join("schema.udb");
    fs::write(
        &file,
        "// users\nmodel   User {\n id  Uuid   @id // key\n}\n",
    )
    .unwrap();
    success(command(
        home.path(),
        &["schema", "format", file.to_str().unwrap()],
    ));
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "// users\nmodel User {\n  id Uuid @id // key\n}\n"
    );
}

/// Declared JSON types and search settings through the command line and a real server:
/// the shape is enforced on SQL writes, a settings change updates the index in place, and
/// a pulled schema plans nothing.
#[test]
fn json_types_and_search_settings_are_pushed_over_the_native_protocol() {
    let local = Local::new();
    local.start();
    let file = local.directory.path().join("schema.udb");
    let path = file.to_str().unwrap();
    let v1 = r#"
        type Address {
          street Text
          zip    Text?
        }
        model Customer {
          id      Int @id
          name    Text
          address Address
          @@search(name: "customer_text", fields: [name], facets: [name], limit: 20)
        }
        model Scratch {
          id Int @id
          @@storage(MemoryOnly)
        }
    "#;
    fs::write(&file, v1).unwrap();
    assert!(success(local.command(&["schema", "push", path])).contains("applied:"));
    success(local.command(&[
        "sql",
        r#"INSERT INTO "Customer" VALUES (1, 'ann', JSON '{"street":"1 Main"}')"#,
    ]));
    for bad in [r#"{"zip":"1"}"#, r#"{"street":"x","floor":2}"#] {
        let sql = format!(r#"INSERT INTO "Customer" VALUES (2, 'bob', JSON '{bad}')"#);
        assert!(!local.command(&["sql", &sql]).status.success(), "{bad}");
    }

    fs::write(&file, v1.replace("limit: 20", "limit: 5, typo: true")).unwrap();
    let applied = success(local.command(&["schema", "push", path]));
    assert!(
        applied.contains("set search settings of customer_text on Customer")
            && !applied.contains("index customer_text"),
        "{applied}"
    );
    assert!(success(local.command(&["schema", "push", path])).contains("already matches"));

    let pulled = local.directory.path().join("pulled.udb");
    let pulled = pulled.to_str().unwrap();
    success(local.command(&["schema", "pull", pulled]));
    let text = fs::read_to_string(pulled).unwrap();
    assert!(
        text.contains("limit: 5") && text.contains("typo: true") && text.contains("MemoryOnly"),
        "{text}"
    );
    assert!(success(local.command(&["schema", "diff", pulled])).contains("already matches"));
}

/// Every push is recorded in the database in the same transaction, and a rollback pushes the
/// schema recorded before the latest one. Neither pull nor prune touches the record.
#[test]
fn pushes_are_recorded_and_can_be_rolled_back() {
    let local = Local::new();
    local.start();
    let file = local.directory.path().join("schema.udb");
    let path = file.to_str().unwrap();
    let v1 = "model Item {\n  id Int @id\n  name Text\n}\n";
    let v2 =
        "model Item {\n  id Int @id\n  name Text\n  note Text?\n}\nmodel Tag {\n  id Int @id\n}\n";
    assert!(success(local.command(&["schema", "history"])).contains("no pushes recorded"));
    assert!(
        !local.command(&["schema", "rollback"]).status.success(),
        "nothing to roll back to"
    );

    fs::write(&file, v1).unwrap();
    // A dry run records nothing.
    success(local.command(&["schema", "diff", path]));
    assert!(success(local.command(&["schema", "history"])).contains("no pushes recorded"));
    success(local.command(&["schema", "push", path]));
    success(local.command(&["sql", "INSERT INTO \"Item\" VALUES (1, 'one')"]));
    fs::write(&file, v2).unwrap();
    success(local.command(&["schema", "push", path]));
    // A push that changes nothing adds no entry.
    success(local.command(&["schema", "push", path]));
    let history = success(local.command(&["schema", "history"]));
    assert_eq!(history.matches("create collection").count(), 2, "{history}");
    assert!(history.contains("add Item.note"), "{history}");

    // The record is invisible to pull and survives a prune.
    let pulled = local.directory.path().join("pulled.udb");
    success(local.command(&["schema", "pull", pulled.to_str().unwrap()]));
    assert!(
        !fs::read_to_string(&pulled)
            .unwrap()
            .contains("_schema_migrations")
    );
    assert!(
        success(local.command(&["schema", "push", path, "--prune"])).contains("already matches")
    );

    // Going back drops what the later push added, so it needs consent.
    let refused = local.command(&["schema", "rollback"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--accept-data-loss"));
    let rolled = success(local.command(&["schema", "rollback", "--accept-data-loss"]));
    assert!(
        rolled.contains("drop collection Tag") && rolled.contains("drop Item.note"),
        "{rolled}"
    );
    fs::write(&file, v1).unwrap();
    assert!(success(local.command(&["schema", "push", path])).contains("already matches"));
    // Rows of the surviving collection are kept.
    assert!(success(local.command(&["sql", "SELECT name FROM \"Item\""])).contains("one"));
    let history = success(local.command(&["schema", "history"]));
    assert!(
        history.contains("rollback to ") && history.contains("(discarded data)"),
        "{history}"
    );

    // A schema file cannot claim the record.
    fs::write(
        &file,
        "model Ledger {\n  id Int @id\n  @@map(\"_schema_migrations\")\n}\n",
    )
    .unwrap();
    let claimed = local.command(&["schema", "push", path]);
    assert!(String::from_utf8_lossy(&claimed.stderr).contains("reserved"));
}
