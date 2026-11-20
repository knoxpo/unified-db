//! Opt-in black-box checks against built images; Docker is never needed by ordinary tests.
#![cfg(unix)]
use db_client::{Client, ClientConfig, request_id};
use db_core::{
    Column, DataType, StoragePolicy, Table, Value,
    wire::{Operation, Output},
};
use serde_json::json;
use std::{
    fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}
struct Resources {
    names: Vec<String>,
    volumes: Vec<String>,
}
impl Drop for Resources {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = Command::new("docker").args(["rm", "-f", name]).output();
        }
        for volume in &self.volumes {
            let _ = Command::new("docker")
                .args(["volume", "rm", volume])
                .output();
        }
    }
}
fn start(
    resources: &mut Resources,
    image: &str,
    volume: &str,
    platform: &str,
    config: &mut ClientConfig,
) -> String {
    let name = format!("udb-smoke-{}", request_id());
    resources.names.push(name.clone());
    docker(&[
        "run",
        "-d",
        "--name",
        &name,
        "--platform",
        platform,
        "--mount",
        &format!("type=volume,src={volume},dst=/fixture"),
        "-p",
        "127.0.0.1::6432",
        image,
        "/fixture/server.json",
    ]);
    config.address = docker(&["port", &name, "6432/tcp"]);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(mut client) = Client::connect(config)
            && client
                .execute(None, request_id(), Operation::Status)
                .is_ok()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "container readiness failed: {}",
            docker(&["logs", &name])
        );
        thread::sleep(Duration::from_millis(100));
    }
    name
}
fn expect_rows(client: &mut Client, table: &str, count: usize) {
    let output = client
        .execute(
            None,
            request_id(),
            Operation::Scan {
                table: table.into(),
            },
        )
        .unwrap();
    assert!(matches!(output,Output::Records(rows) if rows.len()==count));
}
fn copy_fixture(resources: &mut Resources, source: &Path, image: &str, platform: &str) -> String {
    let volume = format!("udb-smoke-{}", request_id());
    resources.volumes.push(volume.clone());
    docker(&["volume", "create", &volume]);
    docker(&[
        "run",
        "--rm",
        "--platform",
        platform,
        "--user",
        "0:0",
        "--mount",
        &format!("type=bind,src={},dst=/input,readonly", source.display()),
        "--mount",
        &format!("type=volume,src={volume},dst=/fixture"),
        "--entrypoint",
        "/bin/sh",
        image,
        "-ec",
        "cp -R /input/. /fixture/; chown -R 65532:65532 /fixture; chmod 700 /fixture",
    ]);
    volume
}
#[test]
#[ignore = "requires built Docker images; set UDB_CONTAINER_PLATFORM and run --ignored"]
fn database_images_preserve_auth_durability_volatile_semantics_and_shutdown() {
    let platform = std::env::var("UDB_CONTAINER_PLATFORM").unwrap_or_else(|_| "linux/arm64".into());
    let alpine = std::env::var("UDB_ALPINE_IMAGE").unwrap_or_else(|_| "unified-db:alpine".into());
    let distroless =
        std::env::var("UDB_DISTROLESS_IMAGE").unwrap_or_else(|_| "unified-db:distroless".into());
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let profile = directory.path().join("profile");
    let init = Command::new(env!("CARGO_BIN_EXE_unified-db"))
        .arg("--home")
        .arg(&profile)
        .arg("init")
        .output()
        .unwrap();
    assert!(init.status.success());
    let mut config: ClientConfig =
        serde_json::from_slice(&fs::read(profile.join("client.json")).unwrap()).unwrap();
    let mut server: serde_json::Value =
        serde_json::from_slice(&fs::read(profile.join("server.json")).unwrap()).unwrap();
    server["listen"] = json!("0.0.0.0:6432");
    server["data_dir"] = json!("/fixture/data");
    server["backup_root"] = json!("/fixture/backups");
    server["key_file"] = json!("/fixture/keys/database.key");
    server["tls_cert"] = json!("/fixture/certs/server.pem");
    server["tls_key"] = json!("/fixture/certs/server.key");
    server["client_ca"] = json!("/fixture/certs/ca.pem");
    fs::write(
        profile.join("server.json"),
        serde_json::to_vec(&server).unwrap(),
    )
    .unwrap();
    let mut resources = Resources {
        names: Vec::new(),
        volumes: Vec::new(),
    };
    let volume = copy_fixture(&mut resources, &profile, &alpine, &platform);
    for image in [&alpine, &distroless] {
        assert_eq!(
            docker(&["image", "inspect", "--format", "{{.Config.User}}", image]),
            "65532:65532"
        );
    }
    let first = start(&mut resources, &alpine, &volume, &platform, &mut config);
    let mut client = Client::connect(&config).unwrap();
    for (name, storage) in [
        ("durable", StoragePolicy::Durable),
        ("volatile", StoragePolicy::MemoryOnly),
    ] {
        let table = Table::new(
            name,
            vec![Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            }],
            vec!["id".into()],
            storage,
        );
        client
            .execute(None, request_id(), Operation::CreateTable(table))
            .unwrap();
        client
            .execute(
                None,
                format!("insert-{name}"),
                Operation::Insert {
                    table: name.into(),
                    row: [("id".into(), Value::Text("one".into()))].into(),
                },
            )
            .unwrap();
        expect_rows(&mut client, name, 1);
    }
    // A different independently generated CA/client must never authenticate.
    let stranger = directory.path().join("stranger");
    assert!(
        Command::new(env!("CARGO_BIN_EXE_unified-db"))
            .arg("--home")
            .arg(&stranger)
            .arg("init")
            .status()
            .unwrap()
            .success()
    );
    let mut wrong: ClientConfig =
        serde_json::from_slice(&fs::read(stranger.join("client.json")).unwrap()).unwrap();
    wrong.address = config.address.clone();
    assert!(Client::connect(&wrong).is_err());
    drop(client);
    docker(&["stop", "--time", "30", &first]);
    assert_eq!(
        docker(&["inspect", "--format", "{{.State.ExitCode}}", &first]),
        "0"
    );
    let second = start(&mut resources, &distroless, &volume, &platform, &mut config);
    let mut client = Client::connect(&config).unwrap();
    expect_rows(&mut client, "durable", 1);
    expect_rows(&mut client, "volatile", 0);
    assert!(matches!(
        client
            .execute(
                None,
                request_id(),
                Operation::Outcome {
                    id: "insert-durable".into()
                }
            )
            .unwrap(),
        Output::Outcome(Some(_))
    ));
    let no_shell = Command::new("docker")
        .args(["exec", &second, "/bin/sh", "-c", "true"])
        .output()
        .unwrap();
    assert!(!no_shell.status.success());
    for command in ["cargo", "rustc", "cc"] {
        assert!(
            !Command::new("docker")
                .args(["exec", &second, command, "--version"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    drop(client);
    docker(&["stop", "--time", "30", &second]);
    assert_eq!(
        docker(&["inspect", "--format", "{{.State.ExitCode}}", &second]),
        "0"
    );
    let third = start(&mut resources, &alpine, &volume, &platform, &mut config);
    let mut client = Client::connect(&config).unwrap();
    expect_rows(&mut client, "durable", 1);
    drop(client);
    docker(&["stop", "--time", "30", &third]);
    docker(&[
        "run",
        "--rm",
        "--platform",
        &platform,
        "--user",
        "0:0",
        "--mount",
        &format!("type=volume,src={volume},dst=/fixture"),
        "--entrypoint",
        "/bin/sh",
        &alpine,
        "-ec",
        "chmod 644 /fixture/keys/database.key",
    ]);
    let bad = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--platform",
            &platform,
            "--mount",
            &format!("type=volume,src={volume},dst=/fixture"),
            &distroless,
            "/fixture/server.json",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("private permissions"));
}
