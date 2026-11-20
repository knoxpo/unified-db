//! Opt-in end-to-end HTTP checks. All application and assertion logic remains Rust.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
struct Running {
    child: Child,
    port: u16,
    _directory: tempfile::TempDir,
    docker: Option<(String, String)>,
}
impl Drop for Running {
    fn drop(&mut self) {
        if let Some((name, volume)) = &self.docker {
            let _ = Command::new("docker").args(["rm", "-f", name]).output();
            let _ = Command::new("docker")
                .args(["volume", "rm", volume])
                .output();
            let _ = Command::new("docker")
                .args(["volume", "rm", &format!("{volume}-default-state")])
                .output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
struct Response {
    status: u16,
    body: String,
    cookie: String,
}
impl Running {
    fn request(
        &self,
        path: &str,
        body: Option<&Value>,
        cookie: &str,
        csrf: &str,
        origin: &str,
    ) -> Response {
        let headers = self._directory.path().join("headers");
        let mut command = Command::new("curl");
        command
            .args([
                "--silent",
                "--show-error",
                "--max-time",
                "15",
                "--dump-header",
            ])
            .arg(&headers)
            .args([
                "--write-out",
                "\n%{http_code}",
                "--header",
                "Host: studio.example",
                "--header",
                "Content-Type: application/json",
                "--header",
                "X-Studio-Session: 11111111-1111-4111-8111-111111111111",
                "--header",
                "X-Studio-Connection: 11111111-1111-4111-8111-111111111111",
                "--header",
                &format!("Origin: {origin}"),
                "--header",
                &format!("Cookie: {cookie}"),
                "--header",
                &format!("X-Studio-CSRF: {csrf}"),
            ])
            .arg(format!("http://127.0.0.1:{}{path}", self.port));
        if body.is_some() {
            command.args(["--data-binary", "@-"]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(body) = body {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(body).unwrap())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "curl failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let (body, status) = text.rsplit_once('\n').unwrap();
        let cookie = fs::read_to_string(headers)
            .unwrap()
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("set-cookie")
                    .then(|| value.trim().split(';').next().unwrap().to_string())
            })
            .unwrap_or_default();
        Response {
            status: status.parse().unwrap(),
            body: body.into(),
            cookie,
        }
    }
    fn login(&self, name: &str, password: &str) -> (String, String) {
        let result = self.request(
            "/api/auth/login",
            Some(&json!({"username":name,"password":password})),
            "",
            "",
            "https://studio.example",
        );
        assert_eq!(result.status, 200, "{}", result.body);
        let value: Value = serde_json::from_str(&result.body).unwrap();
        (result.cookie, value["csrf"].as_str().unwrap().into())
    }
    fn post(&self, path: &str, body: &Value, session: &(String, String)) -> Response {
        self.request(
            path,
            Some(body),
            &session.0,
            &session.1,
            "https://studio.example",
        )
    }
}
fn private(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
struct LiveDatabase {
    config: db_client::ClientConfig,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<thread::JoinHandle<std::io::Result<()>>>,
}
impl LiveDatabase {
    fn new(path: &Path, container: bool) -> Self {
        assert!(
            Command::new(env!("CARGO_BIN_EXE_unified-db"))
                .arg("--home")
                .arg(path)
                .arg("init")
                .output()
                .unwrap()
                .status
                .success()
        );
        let mut server: db_server::ServerConfig =
            serde_json::from_slice(&fs::read(path.join("server.json")).unwrap()).unwrap();
        server.listen = "0.0.0.0:0".into();
        let server = db_server::Server::bind(server).unwrap();
        let port = server.local_addr().unwrap().port();
        let mut config: db_client::ClientConfig =
            serde_json::from_slice(&fs::read(path.join("client.json")).unwrap()).unwrap();
        config.address = format!(
            "{}:{port}",
            if container {
                "host.docker.internal"
            } else {
                "127.0.0.1"
            }
        );
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal = stop.clone();
        let worker = thread::spawn(move || server.run(signal));
        Self {
            config,
            stop,
            worker: Some(worker),
        }
    }
    fn upload(&self, address: Option<String>) -> Value {
        json!({"action":"save","revision":0,"request_id":db_client::request_id(),"profile":{"id":"11111111-1111-4111-8111-111111111111","name":"private","config":{"address":address.unwrap_or_else(||self.config.address.clone()),"server_name":"localhost","timeout_ms":10000,"ca_cert":"uploaded","client_cert":"uploaded","client_key":"uploaded"},"default_database":"default","default_namespace":"public"},"credentials":{"ca_cert":fs::read_to_string(&self.config.ca_cert).unwrap(),"client_cert":fs::read_to_string(&self.config.client_cert).unwrap(),"client_key":fs::read_to_string(&self.config.client_key).unwrap()}})
    }
}
impl Drop for LiveDatabase {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap().unwrap();
        }
    }
}
#[test]
#[ignore = "requires Bun and localhost sockets; run cargo test -p db-admin --test hosted_http -- --ignored"]
fn hosted_login_empty_connections_private_uploads_and_revocation() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    private(&dir.path().join("key"), &[42; 32]);
    private(&dir.path().join("password"), b"bootstrap password");
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log = fs::File::create(dir.path().join("server.log")).unwrap();
    let mut launcher = Command::new(env!("CARGO_BIN_EXE_db-admin"));
    launcher
        .args(["studio", "--hosted"])
        .env("STUDIO_PUBLIC_URL", "https://studio.example")
        .env("STUDIO_PORT", port.to_string())
        .env("STUDIO_STATE_DIR", dir.path().join("state"))
        .env("STUDIO_RUNTIME_DIR", dir.path().join("run"))
        .env("STUDIO_KEY_FILE", dir.path().join("key"))
        .env("STUDIO_BOOTSTRAP_USERNAME", "admin")
        .env(
            "STUDIO_BOOTSTRAP_PASSWORD_FILE",
            dir.path().join("password"),
        );
    let mut container = None;
    if let Ok(image) = std::env::var("UDB_STUDIO_IMAGE") {
        let name = format!("udb-studio-http-{}", db_client::request_id());
        let volume = format!("{name}-state");
        assert!(
            Command::new("docker")
                .args(["volume", "create", &volume])
                .status()
                .unwrap()
                .success()
        );
        let platform =
            std::env::var("UDB_CONTAINER_PLATFORM").unwrap_or_else(|_| "linux/arm64".into());
        let alpine =
            std::env::var("UDB_ALPINE_IMAGE").unwrap_or_else(|_| "unified-db:alpine".into());
        assert!(Command::new("docker").args(["run", "--rm", "--platform", &platform, "--user", "0:0", "--mount", &format!("type=bind,src={},dst=/input,readonly", dir.path().display()), "--mount", &format!("type=volume,src={volume},dst=/fixture"), "--entrypoint", "/bin/sh", &alpine, "-ec", "cp /input/key /input/password /fixture/; chown -R 65532:65532 /fixture; chmod 700 /fixture"]).status().unwrap().success());
        launcher = Command::new("docker");
        launcher.args([
            "run",
            "--name",
            &name,
            "--platform",
            &platform,
            "--read-only",
            "--add-host",
            "host.docker.internal:host-gateway",
            "--mount",
            &format!("type=volume,src={volume},dst=/fixture"),
            "--mount",
            &format!("type=volume,src={volume}-default-state,dst=/var/lib/unified-db-studio"),
            "--tmpfs",
            "/run/unified-db-studio:uid=65532,gid=65532,mode=0700,size=256m",
            "--tmpfs",
            "/tmp:uid=65532,gid=65532,mode=0700,size=32m",
            "-p",
            &format!("127.0.0.1:{port}:5555"),
            "-e",
            "STUDIO_PUBLIC_URL=https://studio.example",
            "-e",
            "STUDIO_KEY_FILE=/fixture/key",
            "-e",
            "STUDIO_BOOTSTRAP_USERNAME=admin",
            "-e",
            "STUDIO_BOOTSTRAP_PASSWORD_FILE=/fixture/password",
            &image,
        ]);
        container = Some((name, volume));
    }
    let child = launcher
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let mut server = Running {
        child,
        port,
        _directory: dir,
        docker: container,
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if Command::new("curl")
            .args([
                "--silent",
                "--fail",
                "--max-time",
                "1",
                "--header",
                "Host: studio.example",
                "--output",
                "/dev/null",
            ])
            .arg(format!("http://127.0.0.1:{port}/"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
        {
            break;
        }
        assert!(
            server.child.try_wait().unwrap().is_none(),
            "host failed: {}",
            fs::read_to_string(server._directory.path().join("server.log")).unwrap()
        );
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(50));
    }
    let html = server.request("/", None, "", "", "https://studio.example");
    assert_eq!(html.status, 200);
    assert!(html.body.contains("studio-hosted"));
    assert!(!html.body.contains("bootstrap password"));
    let admin = server.login("admin", "bootstrap password");
    let list = json!({"action":"list","request_id":"11111111-1111-4111-8111-111111111111"});
    let response = server.post("/api/connections", &list, &admin);
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap()["connections"],
        json!([])
    );
    assert_ne!(
        server
            .request(
                "/api/connections",
                Some(&list),
                &admin.0,
                "wrong",
                "https://studio.example"
            )
            .status,
        200
    );
    assert_eq!(
        server
            .request(
                "/api/connections",
                Some(&list),
                &admin.0,
                &admin.1,
                "https://attacker.example"
            )
            .status,
        403
    );
    assert_eq!(
        server
            .post(
                "/api/accounts",
                &json!({"action":"create_user","username":"alice","password":"temporary password"}),
                &admin
            )
            .status,
        200
    );
    let alice = server.login("alice", "temporary password");
    assert_ne!(server.post("/api/connections", &list, &alice).status, 200);
    assert_eq!(
        server
            .post(
                "/api/auth/password",
                &json!({"current_password":"temporary password","password":"permanent password"}),
                &alice
            )
            .status,
        200
    );
    assert_ne!(server.post("/api/connections", &list, &alice).status, 200);
    let alice = server.login("alice", "permanent password");
    assert_eq!(
        server
            .post("/api/accounts", &json!({"action":"users"}), &alice)
            .status,
        403
    );
    let first = LiveDatabase::new(
        &server._directory.path().join("first-db"),
        server.docker.is_some(),
    );
    let second = LiveDatabase::new(
        &server._directory.path().join("second-db"),
        server.docker.is_some(),
    );
    let result = server.post("/api/connections", &first.upload(None), &admin);
    assert_eq!(result.status, 200, "{}", result.body);
    assert!(!result.body.contains("BEGIN"));
    let result = server.post("/api/connections", &list, &alice);
    assert_eq!(
        serde_json::from_str::<Value>(&result.body).unwrap()["connections"],
        json!([])
    );
    assert_eq!(
        server
            .post("/api/connections", &second.upload(None), &alice)
            .status,
        200
    );
    let sql = |query: &str| json!({"request_id":db_client::request_id(),"action":"sql","query":query,"parameters":"[]"});
    for (session, secret) in [(&admin, "admin-only"), (&alice, "alice-only")] {
        for query in [
            "CREATE TABLE isolated (id TEXT PRIMARY KEY, secret TEXT NOT NULL)".to_string(),
            format!("INSERT INTO isolated VALUES ('one','{secret}')"),
        ] {
            let result = server.post("/api/request", &sql(&query), session);
            assert_eq!(result.status, 200, "{}", result.body);
            assert_eq!(
                serde_json::from_str::<Value>(&result.body).unwrap()["ok"],
                true,
                "{}",
                result.body
            );
        }
    }
    for (session, own, other) in [
        (&admin, "admin-only", "alice-only"),
        (&alice, "alice-only", "admin-only"),
    ] {
        let result = server.post("/api/request", &sql("SELECT secret FROM isolated"), session);
        assert!(result.body.contains(own), "{}", result.body);
        assert!(!result.body.contains(other));
    }
    let begin = server.post(
        "/api/request",
        &json!({"request_id":db_client::request_id(),"action":"native","operation":"\"Begin\""}),
        &admin,
    );
    let transaction = serde_json::from_str::<Value>(&begin.body).unwrap()["data_raw"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        server
            .post("/api/connections", &first.upload(None), &admin)
            .status,
        200
    );
    let mut retained = sql("SELECT secret FROM isolated");
    retained["transaction"] = json!(transaction);
    let retained = server.post("/api/request", &retained, &admin);
    assert!(
        retained.body.contains("admin-only"),
        "A rejected stale profile edit retired a live transaction: {}",
        retained.body
    );
    let mut stolen = sql("SELECT secret FROM isolated");
    stolen["transaction"] = json!(transaction);
    let result = server.post("/api/request", &stolen, &alice);
    assert_eq!(
        serde_json::from_str::<Value>(&result.body).unwrap()["ok"],
        false
    );
    server.post("/api/request",&json!({"request_id":db_client::request_id(),"action":"native","operation":"\"Rollback\"","transaction":transaction}),&admin);
    let extra = server.post(
        "/api/request",
        &sql("CREATE TABLE admin_extra (id TEXT PRIMARY KEY)"),
        &admin,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&extra.body).unwrap()["ok"],
        true
    );
    let telemetry = json!({"request_id":db_client::request_id()});
    let deadline = Instant::now() + Duration::from_secs(20);
    let admin_telemetry = loop {
        let response = server.post("/api/telemetry", &telemetry, &admin);
        if response.body.contains("admin_extra") {
            break response;
        }
        assert!(
            Instant::now() < deadline,
            "telemetry did not warm: {}",
            response.body
        );
        thread::sleep(Duration::from_millis(200));
    };
    assert!(
        admin_telemetry.body.contains("admin_extra"),
        "{}",
        admin_telemetry.body
    );
    assert!(
        !server
            .post("/api/telemetry", &telemetry, &alice)
            .body
            .contains("admin_extra")
    );
    let mut replacement = second.upload(None);
    replacement["revision"] = json!(1);
    assert_eq!(
        server.post("/api/connections", &replacement, &admin).status,
        200
    );
    for session in [&admin, &alice] {
        let result = server.post("/api/request", &sql("SELECT secret FROM isolated"), session);
        assert!(result.body.contains("alice-only"), "{}", result.body);
        assert!(!result.body.contains("admin-only"));
    }
    let users = server.post("/api/accounts", &json!({"action":"users"}), &admin);
    let users: Value = serde_json::from_str(&users.body).unwrap();
    let alice_id = users["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["username"] == "alice")
        .unwrap()["id"]
        .clone();
    assert_eq!(server.post("/api/accounts", &json!({"action":"reset_user","user_id":alice_id,"password":"replacement password"}), &admin).status, 200);
    assert_ne!(server.post("/api/connections", &list, &alice).status, 200);
    assert_eq!(
        server.post("/api/auth/logout", &json!({}), &admin).status,
        200
    );
    assert_ne!(server.post("/api/connections", &list, &admin).status, 200);
    let logs = fs::read_to_string(server._directory.path().join("server.log")).unwrap();
    assert!(!logs.contains("PRIVATE KEY"));
    assert!(!logs.contains("bootstrap password"));
    if let Some((name, _)) = &server.docker {
        assert!(
            Command::new("docker")
                .args(["restart", "--time", "30", name])
                .status()
                .unwrap()
                .success()
        );
        thread::sleep(Duration::from_secs(2));
        let admin = server.login("admin", "bootstrap password");
        let result = server.post("/api/connections", &list, &admin);
        assert_eq!(
            serde_json::from_str::<Value>(&result.body).unwrap()["connections"][0]["name"],
            "private"
        );
    }
}
