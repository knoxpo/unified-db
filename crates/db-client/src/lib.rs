//! Synchronous, mutually authenticated SDK for the native protocol.
//!
//! A request outside a transaction that loses its connection is resent under the same request
//! ID on a new connection; the server applies a write at most once per ID. A lost `Commit` is
//! reconciled with one `Outcome` lookup. When neither settles it, the transport error keeps the
//! request ID and the outcome is unknown: it does not establish rollback.

use db_core::{
    CommitReceipt, Error, Key, Row, Value,
    wire::{self, Operation, Output, Request, Response},
};
use rustls::{
    ClientConfig as TlsConfig, ClientConnection, RootCertStore, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn default_timeout() -> u64 {
    30_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientConfig {
    pub address: String,
    pub server_name: String,
    pub ca_cert: PathBuf,
    pub client_cert: PathBuf,
    pub client_key: PathBuf,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}

/// The user access listener: a password, and a device certificate where the server asks for one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    pub address: String,
    pub server_name: String,
    pub ca_cert: PathBuf,
    #[serde(default)]
    pub client_cert: Option<PathBuf>,
    #[serde(default)]
    pub client_key: Option<PathBuf>,
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}

struct Endpoint {
    address: String,
    server_name: String,
    ca_cert: PathBuf,
    client: Option<(PathBuf, PathBuf)>,
    timeout_ms: u64,
    login: Option<(String, wire::Secret)>,
}

#[derive(Debug)]
pub enum ClientError {
    Configuration(&'static str),
    Transport {
        request_id: Option<String>,
        source: io::Error,
    },
    Database(Error),
    Protocol(&'static str),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(message) => write!(f, "client configuration: {message}"),
            Self::Transport {
                request_id: Some(id),
                ..
            } => write!(f, "request outcome unknown; reconcile request {id}"),
            Self::Transport {
                request_id: None,
                source,
            } => write!(f, "connection unavailable: {:?}", source.kind()),
            Self::Database(error) => error.fmt(f),
            Self::Protocol(message) => write!(f, "protocol: {message}"),
        }
    }
}

impl std::error::Error for ClientError {}
pub type Result<T> = std::result::Result<T, ClientError>;

type Stream = StreamOwned<ClientConnection, TcpStream>;

/// Resends after the first transport failure, with 50 ms then 200 ms pauses.
const RETRIES: u32 = 2;

pub struct Client {
    stream: Stream,
    usable: bool,
    config: Endpoint,
    /// Connection context to restore after a reconnect, so a resent request cannot land in
    /// another database or namespace.
    database: Option<String>,
    namespace: Option<String>,
    /// Transactions and copy jobs owned by the current connection. They end with it, so
    /// nothing is resent while any is open.
    handles: BTreeSet<u64>,
}

/// These are not deduplicated by request ID on the server, so they are never resent.
fn resendable(operation: &Operation) -> bool {
    !matches!(
        operation,
        Operation::Checkpoint
            | Operation::Backup { .. }
            | Operation::RotateKey { .. }
            | Operation::CopyBegin { .. }
            | Operation::CopyNext { .. }
            | Operation::CopyCancel { .. }
            | Operation::DatabaseCreate { .. }
            | Operation::ApplyDatabaseChange { .. }
    )
}

impl Client {
    pub fn storage_connections(&mut self) -> Result<Vec<db_core::StorageConnection>> {
        match self.execute(None, request_id(), Operation::StorageConnections)? {
            Output::StorageConnections(connections) => Ok(connections),
            _ => Err(ClientError::Protocol("expected storage connections")),
        }
    }
    pub fn file_access(
        &mut self,
        table: &str,
        key: Key,
        field: &str,
    ) -> Result<db_core::FileAccess> {
        match self.execute(
            None,
            request_id(),
            Operation::FileAccess {
                table: table.into(),
                key,
                field: field.into(),
            },
        )? {
            Output::FileAccess(access) => Ok(access),
            _ => Err(ClientError::Protocol("expected file access")),
        }
    }
    pub fn connect(config: &ClientConfig) -> Result<Self> {
        Self::through(Endpoint {
            address: config.address.clone(),
            server_name: config.server_name.clone(),
            ca_cert: config.ca_cert.clone(),
            client: Some((config.client_cert.clone(), config.client_key.clone())),
            timeout_ms: config.timeout_ms,
            login: None,
        })
    }

    /// Connects to the server's user access listener and logs in. A refused login is
    /// `Database(Denied)` whatever the reason. The password is kept in memory for the life of
    /// the client, so a reconnect can log in again.
    pub fn connect_user(config: &UserConfig, username: &str, password: &str) -> Result<Self> {
        let client = match (&config.client_cert, &config.client_key) {
            (Some(certificate), Some(key)) => Some((certificate.clone(), key.clone())),
            (None, None) => None,
            _ => {
                return Err(ClientError::Configuration(
                    "client_cert and client_key go together",
                ));
            }
        };
        Self::through(Endpoint {
            address: config.address.clone(),
            server_name: config.server_name.clone(),
            ca_cert: config.ca_cert.clone(),
            client,
            timeout_ms: config.timeout_ms,
            login: Some((username.into(), wire::Secret::new(password))),
        })
    }

    fn through(config: Endpoint) -> Result<Self> {
        Ok(Self {
            stream: open(&config)?,
            usable: true,
            config,
            database: None,
            namespace: None,
            handles: BTreeSet::new(),
        })
    }

    /// A new connection with the previous database and namespace selected again.
    fn reconnect(&mut self) -> Result<()> {
        self.usable = false;
        self.stream = open(&self.config)?;
        self.usable = true;
        // The saved context outlives a failed restore: a later attempt must select it again
        // rather than resend into the default database or namespace.
        let saved = (self.database.clone(), self.namespace.clone());
        let selections = [
            saved
                .0
                .clone()
                .map(|name| Operation::DatabaseSelect { name }),
            saved
                .1
                .clone()
                .map(|name| Operation::NamespaceSelect { name }),
        ];
        for operation in selections.into_iter().flatten() {
            let restored = self.send(&Request {
                version: wire::VERSION,
                request_id: request_id(),
                transaction: None,
                deadline_ms: None,
                operation,
            });
            if let Err(error) = restored {
                self.usable = false;
                (self.database, self.namespace) = saved;
                return Err(error);
            }
        }
        Ok(())
    }
}

fn open(config: &Endpoint) -> Result<Stream> {
    if config.timeout_ms == 0 || config.timeout_ms > 600_000 {
        return Err(ClientError::Configuration(
            "timeout_ms must be between 1 and 600000",
        ));
    }
    let tls = tls_config(config)?;
    let name = ServerName::try_from(config.server_name.clone())
        .map_err(|_| ClientError::Configuration("invalid server_name"))?;
    let addresses = config
        .address
        .to_socket_addrs()
        .map_err(|source| ClientError::Transport {
            request_id: None,
            source,
        })?;
    let timeout = Duration::from_millis(config.timeout_ms);
    let mut last_error = io::Error::new(io::ErrorKind::AddrNotAvailable, "no address");
    let mut socket = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => {
                socket = Some(stream);
                break;
            }
            Err(error) => last_error = error,
        }
    }
    let mut socket = socket.ok_or(ClientError::Transport {
        request_id: None,
        source: last_error,
    })?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(connection_error)?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(connection_error)?;
    socket.set_nodelay(true).map_err(connection_error)?;
    let mut connection = ClientConnection::new(tls, name)
        .map_err(|_| ClientError::Configuration("TLS initialization"))?;
    while connection.is_handshaking() {
        connection
            .complete_io(&mut socket)
            .map_err(connection_error)?;
    }
    let mut stream = StreamOwned::new(connection, socket);
    // The server certificate is verified by now, so the password goes only to that server.
    if let Some((username, password)) = &config.login {
        let login = Request {
            version: wire::VERSION,
            request_id: request_id(),
            transaction: None,
            deadline_ms: None,
            operation: Operation::Login {
                username: username.clone(),
                password: password.clone(),
            },
        };
        wire::write_frame(&mut stream, &login).map_err(connection_error)?;
        let reply: Response = wire::read_frame(&mut stream).map_err(connection_error)?;
        if reply.version != wire::VERSION || reply.request_id != login.request_id {
            return Err(ClientError::Protocol(
                "response version or request ID mismatch",
            ));
        }
        reply.result.map_err(ClientError::Database)?;
    }
    Ok(stream)
}

impl Client {
    /// Request IDs must be stable for a retried logical write.
    pub fn execute(
        &mut self,
        transaction: Option<u64>,
        request_id: impl Into<String>,
        operation: Operation,
    ) -> Result<Output> {
        self.request(Request {
            version: wire::VERSION,
            request_id: request_id.into(),
            transaction,
            deadline_ms: None,
            operation,
        })
    }

    pub fn request(&mut self, request: Request) -> Result<Output> {
        // `Busy` means none of it ran, so any request may be sent again after the wait.
        for _ in 0..RETRIES {
            match self.attempt(&request) {
                Err(ClientError::Database(Error::Busy { retry_after_ms })) => {
                    std::thread::sleep(Duration::from_millis(retry_after_ms.min(1000)));
                }
                settled => return settled,
            }
        }
        self.attempt(&request)
    }

    fn attempt(&mut self, request: &Request) -> Result<Output> {
        let mut error = match self.send(request) {
            Err(
                error @ ClientError::Transport {
                    request_id: Some(_),
                    ..
                },
            ) => error,
            settled => return settled,
        };
        let idle = self.handles.is_empty();
        self.handles.clear();
        if request.transaction.is_some() {
            // The transaction died with the connection; only a commit can have taken effect.
            // No receipt is not proof of rollback while the commit may still be running.
            if matches!(request.operation, Operation::Commit) && self.reconnect().is_ok() {
                let lookup = Request {
                    version: wire::VERSION,
                    request_id: request_id(),
                    transaction: None,
                    deadline_ms: None,
                    operation: Operation::Outcome {
                        id: request.request_id.clone(),
                    },
                };
                if let Ok(Output::Outcome(Some(receipt))) = self.send(&lookup) {
                    return Ok(Output::Receipt(receipt));
                }
            }
            return Err(error);
        }
        if !idle || !resendable(&request.operation) {
            return Err(error);
        }
        for attempt in 0..RETRIES {
            std::thread::sleep(Duration::from_millis(50 << (2 * attempt)));
            if self.reconnect().is_err() {
                continue;
            }
            match self.send(request) {
                Err(
                    again @ ClientError::Transport {
                        request_id: Some(_),
                        ..
                    },
                ) => error = again,
                settled => return settled,
            }
        }
        Err(error)
    }

    /// One attempt on the current connection.
    fn send(&mut self, request: &Request) -> Result<Output> {
        if !self.usable {
            return Err(ClientError::Protocol(
                "reconnect after a transport or framing failure",
            ));
        }
        let id = request.request_id.clone();
        if let Err(source) = wire::write_frame(&mut self.stream, request) {
            self.usable = false;
            return Err(ClientError::Transport {
                request_id: Some(id),
                source,
            });
        }
        let response: Response = match wire::read_frame(&mut self.stream) {
            Ok(response) => response,
            Err(source) => {
                self.usable = false;
                return Err(ClientError::Transport {
                    request_id: Some(id.clone()),
                    source,
                });
            }
        };
        if response.version != wire::VERSION || response.request_id != id {
            self.usable = false;
            return Err(ClientError::Protocol(
                "response version or request ID mismatch",
            ));
        }
        let output = response.result.map_err(ClientError::Database)?;
        self.observe(request, &output);
        Ok(output)
    }

    /// Sends every request before reading a reply, so the server can run them at once. Replies
    /// arrive in any order and are returned in the order the requests were given. Requests in
    /// one transaction still run in the order sent. At most `wire::MAX_IN_FLIGHT` requests,
    /// each with its own request ID. Nothing is resent: after a transport failure the outcome
    /// of every request is unknown.
    pub fn pipeline(
        &mut self,
        requests: Vec<Request>,
    ) -> Result<Vec<std::result::Result<Output, Error>>> {
        if !self.usable {
            return Err(ClientError::Protocol(
                "reconnect after a transport or framing failure",
            ));
        }
        let ids: BTreeSet<&str> = requests.iter().map(|r| r.request_id.as_str()).collect();
        if requests.len() > wire::MAX_IN_FLIGHT || ids.len() != requests.len() {
            return Err(ClientError::Configuration(
                "a pipeline takes at most 32 requests with distinct request IDs",
            ));
        }
        let lost = |client: &mut Self, source| {
            client.usable = false;
            client.handles.clear();
            ClientError::Transport {
                request_id: requests.first().map(|r| r.request_id.clone()),
                source,
            }
        };
        for request in &requests {
            if let Err(source) = wire::write_frame(&mut self.stream, request) {
                return Err(lost(self, source));
            }
        }
        let mut results: Vec<Option<std::result::Result<Output, Error>>> =
            requests.iter().map(|_| None).collect();
        for _ in &requests {
            let response: Response = match wire::read_frame(&mut self.stream) {
                Ok(response) => response,
                Err(source) => return Err(lost(self, source)),
            };
            let slot = requests
                .iter()
                .position(|r| r.request_id == response.request_id)
                .filter(|at| response.version == wire::VERSION && results[*at].is_none());
            let Some(at) = slot else {
                self.usable = false;
                return Err(ClientError::Protocol(
                    "response version or request ID mismatch",
                ));
            };
            if let Ok(output) = &response.result {
                self.observe(&requests[at], output);
            }
            results[at] = Some(response.result);
        }
        Ok(results.into_iter().flatten().collect())
    }

    /// Tracks what the connection now holds, for reconnects.
    fn observe(&mut self, request: &Request, output: &Output) {
        match (&request.operation, output, request.transaction) {
            (_, Output::Transaction(id) | Output::CopyStarted(id), _) => {
                self.handles.insert(*id);
            }
            (Operation::Commit | Operation::Rollback, _, Some(id)) => {
                self.handles.remove(&id);
            }
            (Operation::CopyCancel { job }, _, _) => {
                self.handles.remove(job);
            }
            (Operation::CopyNext { job }, Output::CopyProgress(progress), _)
                if progress.complete =>
            {
                self.handles.remove(job);
            }
            (Operation::DatabaseSelect { name }, _, _) => {
                self.database = Some(name.clone());
                self.namespace = None;
            }
            (Operation::NamespaceSelect { name }, _, _) => self.namespace = Some(name.clone()),
            _ => {}
        }
    }

    /// Text search with filters, facet counts, ordering, paging and highlights.
    pub fn search(
        &mut self,
        transaction: Option<u64>,
        request: db_core::SearchRequest,
    ) -> Result<wire::WireSearchResponse> {
        match self.execute(transaction, request_id(), Operation::SearchRequest(request))? {
            Output::SearchResponse(response) => Ok(response),
            _ => Err(ClientError::Protocol("expected a search response")),
        }
    }

    /// Indexed terms that complete `prefix`, most frequent first.
    pub fn suggest(
        &mut self,
        transaction: Option<u64>,
        table: &str,
        index: &str,
        field: Option<&str>,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<db_core::SearchSuggestion>> {
        let operation = Operation::SearchSuggest {
            table: table.into(),
            index: index.into(),
            field: field.map(Into::into),
            prefix: prefix.into(),
            limit,
        };
        match self.execute(transaction, request_id(), operation)? {
            Output::Suggestions(suggestions) => Ok(suggestions),
            _ => Err(ClientError::Protocol("expected suggestions")),
        }
    }

    pub fn begin(&mut self) -> Result<u64> {
        match self.execute(None, request_id(), Operation::Begin)? {
            Output::Transaction(id) => Ok(id),
            _ => Err(ClientError::Protocol("expected transaction handle")),
        }
    }

    pub fn commit(
        &mut self,
        transaction: u64,
        request_id: impl Into<String>,
    ) -> Result<db_core::CommitReceipt> {
        match self.execute(Some(transaction), request_id, Operation::Commit)? {
            Output::Receipt(receipt) => Ok(receipt),
            _ => Err(ClientError::Protocol("expected commit receipt")),
        }
    }

    pub fn rollback(&mut self, transaction: u64) -> Result<()> {
        match self.execute(Some(transaction), request_id(), Operation::Rollback)? {
            Output::Ok => Ok(()),
            _ => Err(ClientError::Protocol("expected rollback result")),
        }
    }

    pub fn sql(
        &mut self,
        transaction: Option<u64>,
        query: impl Into<String>,
        params: Vec<Value>,
    ) -> Result<Output> {
        self.execute(
            transaction,
            request_id(),
            Operation::Sql {
                query: query.into(),
                params,
            },
        )
    }

    /// A separate connection can cancel a transaction owned by the same principal and tenant.
    pub fn cancel(&mut self, transaction: u64) -> Result<()> {
        match self.execute(Some(transaction), request_id(), Operation::Cancel)? {
            Output::Ok => Ok(()),
            _ => Err(ClientError::Protocol("expected cancellation result")),
        }
    }

    pub fn range(
        &mut self,
        transaction: Option<u64>,
        table: impl Into<String>,
        start: Option<Key>,
        end: Option<Key>,
        limit: usize,
    ) -> Result<Vec<Row>> {
        match self.execute(
            transaction,
            request_id(),
            Operation::Range {
                table: table.into(),
                start,
                end,
                limit,
            },
        )? {
            Output::Records(rows) => Ok(rows),
            _ => Err(ClientError::Protocol("expected range records")),
        }
    }

    /// Run operations atomically, discarding individual operation results.
    /// `Some` identifies committed mutations; `None` means no writes and no receipt.
    /// No-write results have no replay receipt; a later retry may evaluate them again.
    /// A false CAS is a successful conditional no-op, not a batch-aborting error.
    pub fn atomic_batch(
        &mut self,
        request_id: impl Into<String>,
        operations: Vec<Operation>,
    ) -> Result<Option<CommitReceipt>> {
        match self.execute(None, request_id, Operation::AtomicBatch { operations })? {
            Output::Receipt(receipt) => Ok(Some(receipt)),
            Output::Ok => Ok(None),
            _ => Err(ClientError::Protocol(
                "expected a batch receipt or no-write result",
            )),
        }
    }

    /// Pull one receipt at a time; each chunk is a separate atomic transaction.
    /// Reuse `ingest_id`, `start_offset`, and the same input when replaying a chunk.
    pub fn ingest_chunks<I: IntoIterator<Item = Row>>(
        &mut self,
        table: impl Into<String>,
        rows: I,
        ingest_id: impl Into<String>,
        start_offset: usize,
        chunk_rows: usize,
    ) -> Result<IngestStream<'_, I::IntoIter>> {
        let ingest_id = ingest_id.into();
        let table = table.into();
        if table.is_empty()
            || table.len() > 256
            || ingest_id.is_empty()
            || ingest_id.len() > 128
            || !(1..=1000).contains(&chunk_rows)
        {
            return Err(ClientError::Configuration(
                "ingestion needs an ID of 1..128 bytes and 1..1000 rows per chunk",
            ));
        }
        Ok(IngestStream {
            client: self,
            rows: rows.into_iter().peekable(),
            table,
            ingest_id,
            offset: start_offset,
            chunk_rows,
            done: false,
        })
    }
}

#[derive(Debug, Clone)]
pub struct IngestChunk {
    pub start_offset: usize,
    pub rows: usize,
    pub receipt: CommitReceipt,
}

pub struct IngestStream<'a, I: Iterator<Item = Row>> {
    client: &'a mut Client,
    rows: std::iter::Peekable<I>,
    table: String,
    ingest_id: String,
    offset: usize,
    chunk_rows: usize,
    done: bool,
}

impl<I: Iterator<Item = Row>> IngestStream<'_, I> {
    pub fn next_offset(&self) -> usize {
        self.offset
    }
    /// Completed chunks remain committed. This prevents submission of another chunk.
    pub fn cancel(&mut self) {
        self.done = true;
    }
}

impl<I: Iterator<Item = Row>> Iterator for IngestStream<'_, I> {
    type Item = Result<IngestChunk>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.rows.peek().is_none() {
            return None;
        }
        let mut operations = Vec::new();
        let mut bytes = 0usize;
        while operations.len() < self.chunk_rows {
            let Some(row) = self.rows.peek() else {
                break;
            };
            let mut count = ByteBudget(0);
            if serde_json::to_writer(&mut count, row).is_err() {
                self.done = true;
                return Some(Err(ClientError::Configuration(
                    "ingest row exceeds the 8 MiB buffer limit",
                )));
            }
            if bytes + count.0 > 8 * 1024 * 1024 {
                break;
            }
            bytes += count.0;
            operations.push(Operation::Insert {
                table: self.table.clone(),
                row: self.rows.next().unwrap(),
            });
        }
        let rows = operations.len();
        let Some(next_offset) = self.offset.checked_add(rows) else {
            self.done = true;
            return Some(Err(ClientError::Configuration("ingest offset overflow")));
        };
        let id = format!("{}:{}", self.ingest_id, self.offset);
        match self.client.atomic_batch(id, operations) {
            Ok(Some(receipt)) => {
                let chunk = IngestChunk {
                    start_offset: self.offset,
                    rows,
                    receipt,
                };
                self.offset = next_offset;
                Some(Ok(chunk))
            }
            Ok(None) => {
                self.done = true;
                Some(Err(ClientError::Protocol(
                    "nonempty ingestion chunk returned no commit receipt",
                )))
            }
            Err(error) => {
                self.done = true;
                Some(Err(error))
            }
        }
    }
}

struct ByteBudget(usize);
impl Write for ByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .filter(|n| *n <= 8 * 1024 * 1024)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ingest buffer limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Convenience IDs for fresh operations. Persist an application-generated ID for durable retry.
pub fn request_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{time}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The files a TLS configuration is built from, as read now.
type Material = (Vec<u8>, Option<(Vec<u8>, Vec<u8>)>);

/// One TLS configuration per set of certificate files, shared by every connection in the
/// process, so a reconnect skips parsing them and resumes the earlier TLS session. The files
/// are read on every connect and compared whole, so replacing them takes effect at once.
fn tls_config(config: &Endpoint) -> Result<Arc<TlsConfig>> {
    // ponytail: a few entries, oldest dropped; a process rarely holds more identities.
    static SHARED: Mutex<Vec<(Material, Arc<TlsConfig>)>> = Mutex::new(Vec::new());
    let read = |path: &Path| {
        std::fs::read(path).map_err(|_| ClientError::Configuration("cannot read certificate PEM"))
    };
    let material: Material = (
        read(&config.ca_cert)?,
        match &config.client {
            Some((certificate, key)) => Some((read(certificate)?, read(key)?)),
            None => None,
        },
    );
    let mut shared = SHARED
        .lock()
        .map_err(|_| ClientError::Configuration("TLS configuration cache"))?;
    if let Some((_, tls)) = shared.iter().find(|(known, _)| *known == material) {
        return Ok(tls.clone());
    }
    let mut roots = RootCertStore::empty();
    for cert in certificates(&material.0)? {
        roots
            .add(cert)
            .map_err(|_| ClientError::Configuration("invalid CA certificate"))?;
    }
    if roots.is_empty() {
        return Err(ClientError::Configuration("empty CA certificate file"));
    }
    // Dependencies may enable another provider; native TLS always uses Ring.
    let tls = TlsConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| ClientError::Configuration("TLS protocol versions"))?
        .with_root_certificates(roots);
    let tls = Arc::new(match &material.1 {
        Some((certificate, key)) => {
            let certificates = certificates(certificate)?;
            if certificates.is_empty() {
                return Err(ClientError::Configuration("empty client certificate file"));
            }
            let private_key = PrivateKeyDer::from_pem_slice(key)
                .map_err(|_| ClientError::Configuration("invalid or missing client private key"))?;
            tls.with_client_auth_cert(certificates, private_key)
                .map_err(|_| ClientError::Configuration("client certificate/key mismatch"))?
        }
        None => tls.with_no_client_auth(),
    });
    if shared.len() >= 8 {
        shared.remove(0);
    }
    shared.push((material, tls.clone()));
    Ok(tls)
}

fn certificates(pem: &[u8]) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>> {
    CertificateDer::pem_slice_iter(pem)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| ClientError::Configuration("invalid certificate PEM"))
}

fn connection_error(source: io::Error) -> ClientError {
    ClientError::Transport {
        request_id: None,
        source,
    }
}
