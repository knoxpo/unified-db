// Shared transport fixture; each integration binary uses a different subset.
#![allow(dead_code)]
use db_client::{Client, ClientConfig};
use db_core::{Column, DataType, StoragePolicy, Table, Value, wire::Output};
use db_server::{Identity, Server, ServerConfig, ServerHandle, fingerprint};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};
use tempfile::TempDir;

struct Certificates {
    directory: TempDir,
}
fn certificates() -> &'static Certificates {
    static CERTIFICATES: OnceLock<Certificates> = OnceLock::new();
    CERTIFICATES.get_or_init(|| {
        let directory = TempDir::new().unwrap();
        openssl(directory.path(), &["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=Unified DB test CA", "-days", "1", "-sha256", "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign"]);
        for name in ["server", "admin", "reader", "tenant-b", "unmapped"] {
            let key = format!("{name}.key");
            let csr = format!("{name}.csr");
            let cert = format!("{name}.pem");
            openssl(directory.path(), &["req", "-newkey", "rsa:2048", "-nodes", "-keyout", &key, "-out", &csr, "-subj", &format!("/CN={name}")]);
            let extended = if name == "server" { "serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1" } else { "clientAuth" };
            fs::write(directory.path().join("extensions"), format!("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\nextendedKeyUsage={extended}\n")).unwrap();
            openssl(directory.path(), &["x509", "-req", "-in", &csr, "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-out", &cert, "-days", "1", "-sha256", "-extfile", "extensions"]);
        }
        Certificates { directory }
    })
}
fn openssl(directory: &Path, args: &[&str]) {
    let output = Command::new("openssl")
        .current_dir(directory)
        .args(args)
        .output()
        .expect("OpenSSL executable is required for mTLS integration tests");
    assert!(
        output.status.success(),
        "OpenSSL failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
pub(crate) fn certificate(name: &str) -> PathBuf {
    certificates().directory.path().join(format!("{name}.pem"))
}
pub(crate) fn key(name: &str) -> PathBuf {
    certificates().directory.path().join(format!("{name}.key"))
}
pub(crate) fn cert_fingerprint(name: &str) -> String {
    let certificate = CertificateDer::from_pem_file(certificate(name)).unwrap();
    fingerprint(certificate.as_ref())
}
pub(crate) fn mappings() -> BTreeMap<String, Identity> {
    [
        ("admin", "admin", "tenant-a", true),
        ("reader", "reader", "tenant-a", false),
        ("tenant-b", "other", "tenant-b", true),
    ]
    .into_iter()
    .map(|(cert, principal, tenant, admin)| {
        (
            cert_fingerprint(cert),
            Identity {
                principal: principal.into(),
                tenant: tenant.into(),
                admin,
            },
        )
    })
    .collect()
}
pub(crate) struct Running {
    pub(crate) _directory: TempDir,
    pub(crate) address: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<std::io::Result<()>>>,
    pub(crate) handle: ServerHandle,
    max_inflight_bytes: usize,
    limits: db_core::Limits,
    user_access: Option<db_server::UserAccess>,
    pub(crate) user_address: Option<String>,
    request_capacity: Option<usize>,
}
impl Running {
    pub(crate) fn new() -> Self {
        Self::with_frame_budget(64 * 1024 * 1024)
    }
    pub(crate) fn with_frame_budget(max_inflight_bytes: usize) -> Self {
        Self::configured(max_inflight_bytes, db_core::Limits::default())
    }
    pub(crate) fn configured(max_inflight_bytes: usize, limits: db_core::Limits) -> Self {
        Self::in_directory(
            TempDir::new().unwrap(),
            max_inflight_bytes,
            limits,
            None,
            None,
        )
    }
    /// Admits only this many requests at once, so tests can fill the server.
    pub(crate) fn with_request_capacity(requests: usize) -> Self {
        Self::in_directory(
            TempDir::new().unwrap(),
            64 * 1024 * 1024,
            db_core::Limits::default(),
            None,
            Some(requests),
        )
    }
    /// With the listener for people as well. `listen` is replaced by a free local port.
    pub(crate) fn with_user_access(limits: db_core::Limits, access: db_server::UserAccess) -> Self {
        let access = db_server::UserAccess {
            listen: "127.0.0.1:0".into(),
            ..access
        };
        Self::in_directory(
            TempDir::new().unwrap(),
            64 * 1024 * 1024,
            limits,
            Some(access),
            None,
        )
    }
    fn in_directory(
        directory: TempDir,
        max_inflight_bytes: usize,
        limits: db_core::Limits,
        user_access: Option<db_server::UserAccess>,
        request_capacity: Option<usize>,
    ) -> Self {
        let database_key = directory.path().join("database.key");
        if !database_key.exists() {
            fs::write(&database_key, [71; 32]).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&database_key, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let server = Server::bind(ServerConfig {
            listen: "127.0.0.1:0".into(),
            data_dir: directory.path().join("data"),
            key_file: database_key,
            tls_cert: certificate("server"),
            tls_key: key("server"),
            client_ca: certificate("ca"),
            identities: mappings(),
            max_connections: 16,
            socket_timeout_ms: 3000,
            backup_root: Some(directory.path().join("backups")),
            limits: limits.clone(),
            max_inflight_bytes,
            user_access: user_access.clone(),
            request_capacity,
        })
        .unwrap();
        let handle = server.handle();
        let address = server.local_addr().unwrap().to_string();
        let user_address = server.user_addr().map(|address| address.to_string());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = std::thread::spawn(move || server.run(flag));
        Self {
            _directory: directory,
            address,
            stop,
            worker: Some(worker),
            handle,
            max_inflight_bytes,
            limits,
            user_access,
            user_address,
            request_capacity,
        }
    }
    /// For the user access listener, with the named device certificate when one is required.
    pub(crate) fn user_config(&self, device: Option<&str>) -> db_client::UserConfig {
        db_client::UserConfig {
            address: self
                .user_address
                .clone()
                .expect("user access is configured"),
            server_name: "localhost".into(),
            ca_cert: certificate("ca"),
            client_cert: device.map(certificate),
            client_key: device.map(key),
            timeout_ms: 3000,
        }
    }
    pub(crate) fn data_path(&self) -> PathBuf {
        self._directory.path().join("data")
    }
    pub(crate) fn config(&self, identity: &str) -> ClientConfig {
        ClientConfig {
            address: self.address.clone(),
            server_name: "localhost".into(),
            ca_cert: certificate("ca"),
            client_cert: certificate(identity),
            client_key: key(identity),
            timeout_ms: 3000,
        }
    }
    pub(crate) fn client(&self, identity: &str) -> Client {
        Client::connect(&self.config(identity)).unwrap()
    }
    pub(crate) fn restart(mut self) -> Self {
        self.stop_and_join();
        let directory = std::mem::replace(&mut self._directory, TempDir::new().unwrap());
        let max_inflight_bytes = self.max_inflight_bytes;
        let limits = self.limits.clone();
        let user_access = self.user_access.clone();
        let request_capacity = self.request_capacity;
        drop(self);
        Self::in_directory(
            directory,
            max_inflight_bytes,
            limits,
            user_access,
            request_capacity,
        )
    }
    pub(crate) fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap().unwrap();
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
pub(crate) fn table(name: &str, storage: StoragePolicy) -> Table {
    Table::new(
        name,
        vec![
            Column {
                name: "id".into(),
                data_type: DataType::Text,
                nullable: false,
            },
            Column {
                name: "secret".into(),
                data_type: DataType::Text,
                nullable: false,
            },
        ],
        vec!["id".into()],
        storage,
    )
}
pub(crate) fn row(id: &str, secret: &str) -> db_core::Row {
    BTreeMap::from([
        ("id".into(), Value::Text(id.into())),
        ("secret".into(), Value::Text(secret.into())),
    ])
}
pub(crate) fn receipt(output: Output) -> db_core::CommitReceipt {
    if let Output::Receipt(r) = output {
        r
    } else {
        panic!("expected receipt, got {output:?}");
    }
}
/// A handshaken connection for tests that write and read protocol frames themselves.
pub(crate) fn raw_stream(
    config: &ClientConfig,
) -> rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream> {
    raw_tls(
        &config.address,
        &config.server_name,
        Some((&config.client_cert, &config.client_key)),
    )
}

/// The same, with or without a client certificate.
pub(crate) fn raw_tls(
    address: &str,
    server_name: &str,
    client: Option<(&Path, &Path)>,
) -> rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream> {
    use rustls::pki_types::{PrivateKeyDer, ServerName};
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_file_iter(certificate("ca")).unwrap() {
        roots.add(certificate.unwrap()).unwrap();
    }
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_root_certificates(roots);
    let tls = match client {
        Some((certificate, key)) => {
            let chain = CertificateDer::pem_file_iter(certificate)
                .unwrap()
                .map(Result::unwrap)
                .collect();
            tls.with_client_auth_cert(chain, PrivateKeyDer::from_pem_file(key).unwrap())
                .unwrap()
        }
        None => tls.with_no_client_auth(),
    };
    let socket = std::net::TcpStream::connect(address).unwrap();
    let name = ServerName::try_from(server_name.to_string()).unwrap();
    rustls::StreamOwned::new(
        rustls::ClientConnection::new(Arc::new(tls), name).unwrap(),
        socket,
    )
}
