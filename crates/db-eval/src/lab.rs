//! Disposable Docker resources. Only run-owned containers/volumes are removed.
use crate::{Failure, Result, engine::Kind, transport::Endpoint};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};

pub fn command(program: &str, args: &[&str]) -> Result<Output> {
    let output = Command::new(program).args(args).output()?;
    if !output.status.success() {
        return Err(Failure::error(&format!(
            "{program} failed (exit {:?}); command output withheld",
            output.status.code()
        )));
    }
    Ok(output)
}
pub fn docker(args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&command("docker", args)?.stdout)
        .trim()
        .to_owned())
}
pub fn capture(program: &str, args: &[&str]) -> Value {
    match Command::new(program).args(args).output() {
        Ok(o) => {
            json!({"exit":o.status.code(),"stdout":String::from_utf8_lossy(&o.stdout),"stderr":String::from_utf8_lossy(&o.stderr)})
        }
        Err(e) => json!({"unavailable":e.kind().to_string()}),
    }
}
pub const IMAGES: [(Kind, &str); 4] = [
    (Kind::Postgres, "postgres:17-alpine"),
    (Kind::Redis, "redis:7-alpine"),
    (
        Kind::Elasticsearch,
        "docker.elastic.co/elasticsearch/elasticsearch:8.17.0",
    ),
    (Kind::Meilisearch, "getmeili/meilisearch:v1.12"),
];
pub fn image(kind: Kind, unified: &str) -> Result<String> {
    let reference = IMAGES
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, s)| *s)
        .unwrap_or(unified);
    let id = docker(&["image", "inspect", reference, "--format", "{{.Id}}"])?;
    if id.len() != 71
        || !id.starts_with("sha256:")
        || !id[7..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Failure::error("image identity must be a SHA-256 digest"));
    }
    Ok(id)
}
pub fn prepare_tls(root: &Path) -> Result<()> {
    fs::create_dir(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
    }
    let path = |name: &str| root.join(name).to_string_lossy().into_owned();
    command(
        "openssl",
        &[
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            &path("ca.key"),
            "-out",
            &path("ca.pem"),
            "-days",
            "2",
            "-subj",
            "/CN=udb-eval-ephemeral-ca",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
        ],
    )?;
    for (name, cn, ext) in [
        (
            "server",
            "localhost",
            "subjectAltName=DNS:localhost,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n",
        ),
        ("admin", "postgres", "extendedKeyUsage=clientAuth\n"),
        ("bench", "bench", "extendedKeyUsage=clientAuth\n"),
    ] {
        command(
            "openssl",
            &[
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                &path(&format!("{name}.key")),
                "-out",
                &path(&format!("{name}.csr")),
                "-subj",
                &format!("/CN={cn}"),
            ],
        )?;
        fs::write(root.join(format!("{name}.ext")), ext)?;
        command(
            "openssl",
            &[
                "x509",
                "-req",
                "-in",
                &path(&format!("{name}.csr")),
                "-CA",
                &path("ca.pem"),
                "-CAkey",
                &path("ca.key"),
                "-CAcreateserial",
                "-out",
                &path(&format!("{name}.pem")),
                "-days",
                "2",
                "-extfile",
                &path(&format!("{name}.ext")),
            ],
        )?;
    }
    // Keys remain behind the private parent. PostgreSQL copies its key with mode 0600.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["server.key", "admin.key", "bench.key", "ca.key"] {
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o600))?;
        }
    }
    let random = command("openssl", &["rand", "-hex", "32"])?;
    fs::write(root.join("token"), &random.stdout)?;
    let random = command("openssl", &["rand", "32"])?;
    fs::write(root.join("database.key"), &random.stdout)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in ["token", "database.key"] {
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}
fn fingerprint(root: &Path, name: &str) -> Result<String> {
    let der = command(
        "openssl",
        &[
            "x509",
            "-in",
            root.join(format!("{name}.pem")).to_str().unwrap(),
            "-outform",
            "DER",
        ],
    )?;
    Ok(format!("{:x}", Sha256::digest(&der.stdout)))
}
pub struct Lab {
    pub name: String,
    pub volume: String,
    pub admin: Endpoint,
    pub bench: Endpoint,
    pub image: String,
    pub directory: PathBuf,
    pub private_directory: PathBuf,
    pub secrets: Vec<String>,
    pub kind: Kind,
}
pub struct Profile<'a> {
    pub name: &'a str,
    pub unified_service_admission_bytes: Option<usize>,
}
impl Lab {
    pub fn refresh_ports(&mut self) -> Result<()> {
        let port = match self.kind {
            Kind::Unified => 6432,
            Kind::Postgres => 5432,
            Kind::Redis => 6379,
            Kind::Elasticsearch => 9200,
            Kind::Meilisearch => 7700,
        };
        let address = docker(&["port", &self.name, &format!("{port}/tcp")])?;
        self.admin.address = address.clone();
        self.bench.address = address;
        Ok(())
    }
    pub fn start(
        root: &Path,
        tls: &Path,
        kind: Kind,
        profile: Profile<'_>,
        pinned_image: &str,
        sequence: usize,
        plaintext: bool,
    ) -> Result<Self> {
        let admission = profile.unified_service_admission_bytes;
        let profile = profile.name;
        let unique = format!("udbeval-{}-{sequence}", std::process::id());
        if docker(&["container", "inspect", &unique]).is_ok()
            || docker(&["volume", "inspect", &format!("{unique}-data")]).is_ok()
        {
            return Err(Failure::error(
                "refusing to adopt pre-existing benchmark resources",
            ));
        }
        let directory = root.join(&unique);
        fs::create_dir(&directory)?;
        let private_directory = tls.join(&unique);
        fs::create_dir(&private_directory)?;
        if !pinned_image.starts_with("sha256:") || pinned_image.len() != 71 {
            return Err(Failure::error("container requires a pinned image identity"));
        }
        let image = pinned_image.to_owned();
        let endpoint = |name: &str| Endpoint {
            address: "".into(),
            server_name: "localhost".into(),
            ca_cert: tls.join("ca.pem"),
            client_cert: Some(tls.join(format!("{name}.pem"))),
            client_key: Some(tls.join(format!("{name}.key"))),
            credential_file: Some(tls.join("token")),
            username: if name == "admin" {
                "postgres".into()
            } else {
                "bench".into()
            },
            database: "postgres".into(),
            plaintext,
        };
        let mut lab = Self {
            name: unique.clone(),
            volume: format!("{unique}-data"),
            admin: endpoint("admin"),
            bench: endpoint("bench"),
            image,
            directory,
            private_directory,
            secrets: Vec::new(),
            kind,
        };
        let token = fs::read_to_string(tls.join("token"))?.trim().to_owned();
        lab.secrets.push(token.clone());
        let mut identities = serde_json::Map::new();
        identities.insert(
            fingerprint(tls, "admin")?,
            json!({"principal":"operator","tenant":"benchmark","admin":true}),
        );
        identities.insert(
            fingerprint(tls, "bench")?,
            json!({"principal":"bench","tenant":"benchmark","admin":false}),
        );
        let mut args = vec![
            "run".to_owned(),
            "-d".into(),
            "--name".into(),
            lab.name.clone(),
            "--label".into(),
            format!("udb-eval.owner={unique}"),
            "--cpus".into(),
            "2".into(),
            "--memory".into(),
            if profile == "constrained" {
                "1g".into()
            } else {
                "6g".into()
            },
            "--memory-swap".into(),
            if profile == "constrained" {
                "1g".into()
            } else {
                "6g".into()
            },
            "--pids-limit".into(),
            "512".into(),
        ];
        let (port, mount) = match kind {
            Kind::Unified => (6432, "/var/lib/unified-db"),
            Kind::Postgres => (5432, "/var/lib/postgresql/data"),
            Kind::Redis => (6379, "/data"),
            Kind::Elasticsearch => (9200, "/usr/share/elasticsearch/data"),
            Kind::Meilisearch => (7700, "/meili_data"),
        };
        args.extend([
            "-p".into(),
            format!("127.0.0.1::{port}"),
            "-v".into(),
            format!("{}:{mount}", lab.volume),
        ]);
        // Docker copies a staging directory, never the CA signing key, into containers.
        let certs = lab.private_directory.join("certs");
        fs::create_dir(&certs)?;
        for file in ["server.pem", "server.key", "ca.pem", "database.key"] {
            fs::copy(tls.join(file), certs.join(file))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for file in ["server.pem", "server.key", "ca.pem"] {
                fs::set_permissions(certs.join(file), fs::Permissions::from_mode(0o644))?;
            }
        }
        let config_dir = lab
            .private_directory
            .to_str()
            .ok_or_else(|| Failure::error("configuration path encoding"))?;
        args.extend(["-v".into(), format!("{config_dir}:/eval:ro")]);
        let mut tail: Vec<String> = vec![];
        match kind {
            Kind::Unified => {
                if plaintext {
                    return Err(Failure::error("Unified DB plaintext track is N/A"));
                }
                let mut limits = db_core::Limits::default();
                if profile == "service" {
                    limits.instance_bytes = admission;
                }
                crate::write_json(&lab.directory.join("server-limits.json"), &limits)?;
                fs::write(lab.private_directory.join("server.json"),serde_json::to_vec_pretty(&json!({"listen":"0.0.0.0:6432","data_dir":"/var/lib/unified-db/data","key_file":"/run/eval/database.key","tls_cert":"/eval/certs/server.pem","tls_key":"/eval/certs/server.key","client_ca":"/eval/certs/ca.pem","identities":identities,"backup_root":"/var/lib/unified-db/backups","max_connections":64,"limits":limits})).unwrap())?;
                // Prepare the synthetic volume/key, then replace PID 1 with a non-root server.
                args.extend([
                    "--user".into(),
                    "0:0".into(),
                    "--entrypoint".into(),
                    "sh".into(),
                ]);
                tail.extend(["-c".into(), "mkdir -p /run/eval /var/lib/unified-db/data /var/lib/unified-db/backups && cp /eval/certs/database.key /run/eval/database.key && chmod 600 /run/eval/database.key && chown -R 65532:65532 /run/eval /var/lib/unified-db && exec su-exec 65532:65532 /usr/local/bin/db-server /eval/server.json".into()]);
            }
            Kind::Postgres => {
                if plaintext {
                    return Err(Failure::error(
                        "PostgreSQL certificate authentication has no equivalent plaintext track",
                    ));
                }
                fs::write(
                    lab.private_directory.join("pg_hba.conf"),
                    if plaintext {
                        "local all all trust\nhost all all 0.0.0.0/0 trust\n"
                    } else {
                        "local all all trust\nhostssl all all 0.0.0.0/0 cert clientcert=verify-full\nhostnossl all all 0.0.0.0/0 reject\n"
                    },
                )?;
                args.extend([
                    "-e".into(),
                    "POSTGRES_HOST_AUTH_METHOD=reject".into(),
                    "-e".into(),
                    format!("POSTGRES_PASSWORD={token}"),
                    "--entrypoint".into(),
                    "sh".into(),
                ]);
                tail.extend(["-c".into(),format!("cp /eval/certs/server.key /tmp/eval-server.key && chown postgres:postgres /tmp/eval-server.key && chmod 600 /tmp/eval-server.key && exec docker-entrypoint.sh postgres -c ssl={} -c ssl_cert_file=/eval/certs/server.pem -c ssl_key_file=/tmp/eval-server.key -c ssl_ca_file=/eval/certs/ca.pem -c hba_file=/eval/pg_hba.conf -c fsync=on -c synchronous_commit=on",if plaintext{"off"}else{"on"})]);
            }
            Kind::Redis => {
                fs::write(
                    lab.private_directory.join("redis.conf"),
                    format!(
                        "bind 0.0.0.0\nprotected-mode yes\nport {}\n{}\nappendonly no\nsave \"\"\nuser default off\nuser postgres on >{token} ~bench:* +@all\nuser bench on >{token} ~bench:* +get +set +pexpire +pttl\n",
                        if plaintext { 6379 } else { 0 },
                        if plaintext {
                            String::new()
                        } else {
                            "tls-port 6379\ntls-cert-file /eval/certs/server.pem\ntls-key-file /eval/certs/server.key\ntls-ca-cert-file /eval/certs/ca.pem\ntls-auth-clients yes".into()
                        }
                    ),
                )?;
                tail.extend(["redis-server".into(), "/eval/redis.conf".into()]);
            }
            Kind::Elasticsearch => {
                lab.admin.username = "elastic".into();
                args.extend([
                    "-e".into(),
                    "discovery.type=single-node".into(),
                    "-e".into(),
                    "xpack.security.enabled=true".into(),
                    "-e".into(),
                    format!("ELASTIC_PASSWORD={token}"),
                    "-e".into(),
                    format!(
                        "ES_JAVA_OPTS=-Xms{} -Xmx{}",
                        if profile == "constrained" {
                            "384m"
                        } else {
                            "2g"
                        },
                        if profile == "constrained" {
                            "384m"
                        } else {
                            "2g"
                        }
                    ),
                    "-e".into(),
                    "xpack.security.enrollment.enabled=false".into(),
                ]);
                if !plaintext {
                    args.extend(["-e".into(),"xpack.security.http.ssl.enabled=true".into(),"-e".into(),"xpack.security.http.ssl.key=/usr/share/elasticsearch/config/eval/server.key".into(),"-e".into(),"xpack.security.http.ssl.certificate=/usr/share/elasticsearch/config/eval/server.pem".into(),"-v".into(),format!("{}:/usr/share/elasticsearch/config/eval:ro",certs.display())]);
                }
                lab.admin.client_cert = None;
                lab.admin.client_key = None;
                lab.bench.client_cert = None;
                lab.bench.client_key = None;
                // API keys are created through the bootstrap connection after readiness.
            }
            Kind::Meilisearch => {
                args.extend([
                    "-e".into(),
                    format!("MEILI_MASTER_KEY={token}"),
                    "-e".into(),
                    "MEILI_ENV=production".into(),
                    "-e".into(),
                    "MEILI_NO_ANALYTICS=true".into(),
                ]);
                if !plaintext {
                    args.extend([
                        "-e".into(),
                        "MEILI_SSL_CERT_PATH=/eval/certs/server.pem".into(),
                        "-e".into(),
                        "MEILI_SSL_KEY_PATH=/eval/certs/server.key".into(),
                    ]);
                }
                lab.admin.username = String::new();
                lab.bench.username = String::new();
                lab.admin.client_cert = None;
                lab.admin.client_key = None;
                lab.bench.client_cert = None;
                lab.bench.client_key = None;
            }
        }
        docker(&[
            "volume",
            "create",
            "--label",
            &format!("udb-eval.owner={unique}"),
            &lab.volume,
        ])?;
        args.push(lab.image.clone());
        args.extend(tail);
        if let Err(e) = docker(&args.iter().map(String::as_str).collect::<Vec<_>>()) {
            let _ = lab.cleanup();
            return Err(e);
        }
        let address = docker(&["port", &lab.name, &format!("{port}/tcp")])?;
        lab.admin.address = address.clone();
        lab.bench.address = address;
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            if std::net::TcpStream::connect(&lab.admin.address).is_ok() {
                break;
            }
            if Instant::now() > deadline {
                lab.snapshot("startup-failed");
                return Err(Failure::error("container startup deadline"));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(lab)
    }
    pub fn snapshot(&self, label: &str) {
        let data = match self.kind {
            Kind::Unified => "/var/lib/unified-db/data",
            Kind::Postgres => "/var/lib/postgresql/data",
            Kind::Redis => "/data",
            Kind::Elasticsearch => "/usr/share/elasticsearch/data",
            Kind::Meilisearch => "/meili_data",
        };
        for (name, args) in [
            (
                "inspect",
                vec!["inspect", "--format", "{{json .State}}", &self.name],
            ),
            (
                "stats",
                vec!["stats", "--no-stream", "--format", "{{json .}}", &self.name],
            ),
            ("logs", vec!["logs", "--tail", "200", &self.name]),
            ("data-kib", vec!["exec", &self.name, "du", "-sk", data]),
            ("filesystem", vec!["exec", &self.name, "df", "-Pk", data]),
            (
                "limits",
                vec![
                    "inspect",
                    "--format",
                    "memory={{.HostConfig.Memory}} swap={{.HostConfig.MemorySwap}} nano_cpus={{.HostConfig.NanoCpus}} image={{.Image}}",
                    &self.name,
                ],
            ),
        ] {
            let mut value = serde_json::to_string(&capture("docker", &args)).unwrap();
            for secret in self.secrets.iter().filter(|s| !s.is_empty()) {
                value = value.replace(secret, "[REDACTED]");
            }
            let _ = fs::write(self.directory.join(format!("{label}-{name}.json")), value);
        }
    }
    pub fn cleanup(&self) -> Result<()> {
        let owner = docker(&[
            "inspect",
            "--format",
            "{{index .Config.Labels \"udb-eval.owner\"}}",
            &self.name,
        ]);
        if owner.is_ok_and(|owner| owner == self.name) {
            docker(&["rm", "-f", &self.name])?;
        }
        let owner = docker(&[
            "volume",
            "inspect",
            "--format",
            "{{index .Labels \"udb-eval.owner\"}}",
            &self.volume,
        ])?;
        if owner != self.name {
            return Err(Failure::error("refusing to remove unowned volume"));
        }
        docker(&["volume", "rm", &self.volume])?;
        Ok(())
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        self.snapshot("final");
        let _ = self.cleanup();
    }
}
