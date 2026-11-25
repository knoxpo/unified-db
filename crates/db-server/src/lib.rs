//! A bounded native-protocol listener. Every connection requires mutual TLS.
//!
//! Connections are tasks on an I/O runtime and hold no thread while idle. Requests run on a
//! bounded pool of worker threads, several at once per connection.
mod databases;
mod failures;
mod object_storage;
pub mod password;
mod telemetry;
mod users;

pub use users::{User, UserAccess, UserProof};

use db_core::{
    CopyJob, Database, Datum, Error, LabeledRow, OperationUsage, ResourceSample, Session,
    Transaction, Value,
    wire::{self, Operation, Output, Request, Response, WireSearchHit},
};
use rustls::{
    RootCertStore, ServerConfig as TlsConfig,
    pki_types::{CertificateDer, PrivateKeyDer, UnixTime, pem::PemObject},
    server::{WebPkiClientVerifier, danger::ClientCertVerifier},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    io::{self, Write},
    net::{IpAddr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::Poll,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, watch},
    task::JoinSet,
};

fn connections_default() -> usize {
    64
}
fn timeout_default() -> u64 {
    30_000
}
fn inflight_default() -> usize {
    64 * 1024 * 1024
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub principal: String,
    pub tenant: String,
    #[serde(default)]
    pub admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: String,
    pub data_dir: PathBuf,
    pub key_file: PathBuf,
    pub tls_cert: PathBuf,
    pub tls_key: PathBuf,
    pub client_ca: PathBuf,
    /// Lowercase SHA-256 fingerprint of the client's leaf certificate DER.
    pub identities: BTreeMap<String, Identity>,
    #[serde(default = "connections_default")]
    pub max_connections: usize,
    #[serde(default = "timeout_default")]
    pub socket_timeout_ms: u64,
    #[serde(default)]
    pub backup_root: Option<PathBuf>,
    #[serde(default)]
    pub limits: db_core::Limits,
    #[serde(default = "inflight_default")]
    pub max_inflight_bytes: usize,
    /// A second listener for people; absent, only certificate identities connect.
    #[serde(default)]
    pub user_access: Option<UserAccess>,
    /// Requests admitted at once, running or waiting for a worker. Past it a new request is
    /// answered `Busy` at once; requests in a transaction and those on connection state get
    /// twice this. Absent, four per worker thread.
    #[serde(default)]
    pub request_capacity: Option<usize>,
}

struct Cancellation {
    principal: String,
    tenant: String,
    database: String,
    token: Arc<AtomicBool>,
}

struct Core {
    database: Database,
    lifecycle_gate: Mutex<()>,
    copy_databases: Mutex<BTreeMap<u64, String>>,
    databases: Mutex<databases::DatabaseHosts>,
    tls: Arc<TlsConfig>,
    verifier: Arc<dyn ClientCertVerifier>,
    identities: RwLock<BTreeMap<String, Identity>>,
    users: Option<users::Door>,
    running: AtomicUsize,
    request_capacity: usize,
    shed_requests: AtomicU64,
    admitting: AtomicUsize,
    turned_away: AtomicUsize,
    cancellations: Mutex<BTreeMap<u64, Cancellation>>,
    next: AtomicU64,
    active: AtomicUsize,
    stopping: AtomicBool,
    max_connections: usize,
    timeout: Duration,
    backup_root: Option<PathBuf>,
    key_root: PathBuf,
    inflight_bytes: AtomicUsize,
    max_inflight_bytes: usize,
    max_request_bytes: usize,
    requests: AtomicU64,
    request_errors: AtomicU64,
    authorization_denials: AtomicU64,
    connection_errors: AtomicU64,
    rejected_connections: AtomicU64,
    request_micros: AtomicU64,
    /// Authentication failures before admission, audited per network and window.
    failures: Mutex<failures::Failures>,
    samplers: Mutex<BTreeMap<String, telemetry::Sampler>>,
    admission_limit: usize,
    telemetry: Mutex<BTreeMap<String, db_core::Result<ResourceSample>>>,
    operations: Mutex<BTreeMap<String, OperationUsage>>,
}

pub struct Server {
    listener: TcpListener,
    user_listener: Option<TcpListener>,
    core: Arc<Core>,
}

/// Trusted local control; no remote request can construct or modify identities.
#[derive(Clone)]
pub struct ServerHandle {
    core: Arc<Core>,
}

impl ServerHandle {
    pub fn database(&self) -> Database {
        self.core.database.clone()
    }

    pub fn replace_identities(&self, identities: BTreeMap<String, Identity>) -> io::Result<()> {
        validate_identities(&identities)?;
        if let Some(door) = &self.core.users {
            let users = door
                .users
                .read()
                .map_err(|_| io::Error::other("user lock unavailable"))?;
            users::validate(&users, &identities)?;
        }
        *self
            .core
            .identities
            .write()
            .map_err(|_| io::Error::other("identity lock unavailable"))? = identities;
        Ok(())
    }

    /// Replaces the people who may log in. A session whose user is gone, disabled or changed
    /// is refused at its next request.
    pub fn replace_users(&self, users: BTreeMap<String, User>) -> io::Result<()> {
        let door = self
            .core
            .users
            .as_ref()
            .ok_or_else(|| configuration("user access is not configured"))?;
        let identities = self
            .core
            .identities
            .read()
            .map_err(|_| io::Error::other("identity lock unavailable"))?;
        users::validate(&users, &identities)?;
        *door
            .users
            .write()
            .map_err(|_| io::Error::other("user lock unavailable"))? = users;
        Ok(())
    }

    pub fn active_connections(&self) -> usize {
        self.core.active.load(Ordering::Relaxed)
    }

    pub fn metrics(&self) -> BTreeMap<String, u64> {
        metrics(&self.core)
    }
}

impl Server {
    pub fn bind(config: ServerConfig) -> io::Result<Self> {
        if !(1..=4096).contains(&config.max_connections)
            || !(1..=600_000).contains(&config.socket_timeout_ms)
            || config.max_inflight_bytes < 1024
            || config.limits.request_bytes == 0
            || config.request_capacity == Some(0)
        {
            return Err(configuration("invalid connection or socket timeout limit"));
        }
        validate_identities(&config.identities)?;
        let key = read_database_key(&config.key_file)?;
        fs::create_dir_all(&config.data_dir)?;
        let data_dir = fs::canonicalize(&config.data_dir)?;
        let key_path = fs::canonicalize(&config.key_file)?;
        if key_path.starts_with(&data_dir) {
            return Err(configuration("database key must be outside data_dir"));
        }
        let key_root = key_path
            .parent()
            .ok_or_else(|| configuration("invalid key directory"))?
            .to_path_buf();
        let backup_root = config
            .backup_root
            .map(|root| {
                fs::create_dir_all(&root)?;
                let root = fs::canonicalize(root)?;
                if root.starts_with(&data_dir) {
                    return Err(configuration("backup_root must be outside data_dir"));
                }
                Ok(root)
            })
            .transpose()?;
        let mut roots = RootCertStore::empty();
        for cert in certificates(&config.client_ca)? {
            roots
                .add(cert)
                .map_err(|_| configuration("invalid client CA"))?;
        }
        if roots.is_empty() {
            return Err(configuration("empty client CA"));
        }
        // Dependencies may enable another provider; native TLS always uses Ring.
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|_| configuration("client certificate verifier"))?;
        let key = (
            key,
            PrivateKeyDer::from_pem_file(&config.tls_key)
                .map_err(|_| configuration("invalid or missing server TLS key"))?,
        );
        let tls = TlsConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| configuration("TLS protocol versions"))?
            .with_client_cert_verifier(verifier.clone())
            .with_single_cert(certificates(&config.tls_cert)?, key.1)
            .map_err(|_| configuration("invalid server TLS certificate or key"))?;
        let max_request_bytes = config.limits.request_bytes.min(wire::MAX_FRAME);
        let admission_limit = config.limits.budget().admission;
        let database = Database::open(&data_dir, key.0)
            .map_err(io::Error::other)?
            .with_limits(config.limits.clone())
            .with_object_storage(Arc::new(object_storage::S3Storage::new()?));
        let databases = databases::DatabaseHosts::open(
            database.clone(),
            data_dir.clone(),
            config.limits.clone(),
        )?;
        let (users, user_listener) = match &config.user_access {
            Some(access) => {
                let (door, listener) = users::Door::open(
                    access,
                    &config.identities,
                    verifier.clone(),
                    &config.tls_cert,
                    &config.tls_key,
                )?;
                (Some(door), Some(listener))
            }
            None => (None, None),
        };
        let listener = TcpListener::bind(&config.listen)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            user_listener,
            core: Arc::new(Core {
                database,
                lifecycle_gate: Mutex::new(()),
                copy_databases: Mutex::new(BTreeMap::new()),
                databases: Mutex::new(databases),
                tls: Arc::new(tls),
                verifier,
                identities: RwLock::new(config.identities),
                users,
                running: AtomicUsize::new(0),
                request_capacity: config
                    .request_capacity
                    .unwrap_or_else(|| request_workers() * 4),
                shed_requests: AtomicU64::new(0),
                admitting: AtomicUsize::new(0),
                turned_away: AtomicUsize::new(0),
                cancellations: Mutex::new(BTreeMap::new()),
                next: AtomicU64::new(1),
                active: AtomicUsize::new(0),
                stopping: AtomicBool::new(false),
                max_connections: config.max_connections,
                timeout: Duration::from_millis(config.socket_timeout_ms),
                backup_root,
                key_root,
                inflight_bytes: AtomicUsize::new(0),
                max_inflight_bytes: config.max_inflight_bytes,
                max_request_bytes,
                requests: AtomicU64::new(0),
                request_errors: AtomicU64::new(0),
                authorization_denials: AtomicU64::new(0),
                connection_errors: AtomicU64::new(0),
                rejected_connections: AtomicU64::new(0),
                request_micros: AtomicU64::new(0),
                failures: Mutex::default(),
                samplers: Mutex::new(BTreeMap::new()),
                admission_limit,
                telemetry: Mutex::new(BTreeMap::new()),
                operations: Mutex::new(BTreeMap::new()),
            }),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
    /// Where people log in, when user access is configured.
    pub fn user_addr(&self) -> Option<SocketAddr> {
        self.user_listener.as_ref()?.local_addr().ok()
    }
    pub fn handle(&self) -> ServerHandle {
        ServerHandle {
            core: self.core.clone(),
        }
    }

    /// Stop admission, cancel uncommitted work, close connections, and join workers.
    pub fn run(self, shutdown: Arc<AtomicBool>) -> io::Result<()> {
        let sampling_core = self.core.clone();
        let sampler = thread::Builder::new()
            .name("db-telemetry".into())
            .spawn(move || {
                while !sampling_core.stopping.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let hosts = sampling_core
                        .databases
                        .lock()
                        .map(|hosts| {
                            hosts
                                .list()
                                .into_iter()
                                .filter_map(|info| hosts.get(&info.name).ok())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let samples = hosts
                        .into_iter()
                        .map(|hosted| {
                            let sample = resource_sample(&sampling_core, &hosted);
                            (hosted, sample)
                        })
                        .collect::<Vec<_>>();
                    if let Ok(hosts) = sampling_core.databases.lock()
                        && let Ok(mut cached) = sampling_core.telemetry.lock()
                    {
                        *cached = samples
                            .into_iter()
                            .filter(|(hosted, _)| {
                                hosts.get(&hosted.name).is_ok_and(|current| {
                                    current.database.same_instance(&hosted.database)
                                })
                            })
                            .map(|(hosted, sample)| (hosted.name, sample))
                            .collect();
                    }
                    while started.elapsed() < Duration::from_secs(1)
                        && !sampling_core.stopping.load(Ordering::Relaxed)
                    {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            })?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_io()
            .enable_time()
            .thread_name("db-server")
            .max_blocking_threads(request_workers())
            .build();
        // Leaving this arm drops the runtime, which joins request workers still finishing.
        let result = match runtime {
            Ok(runtime) => runtime.block_on(async {
                let core = self.core.clone();
                let users = self.user_listener.map(|listener| {
                    tokio::spawn(accept(
                        listener,
                        core.clone(),
                        shutdown.clone(),
                        Entrance::Users,
                    ))
                });
                let result = accept(self.listener, core, shutdown, Entrance::Apps).await;
                if let Some(users) = users {
                    let _ = users.await;
                }
                result
            }),
            Err(error) => Err(error),
        };
        self.core.stopping.store(true, Ordering::Relaxed);
        let _ = sampler.join();
        result
    }
}

/// Requests in flight on one connection before the server stops reading more from it.
const CONNECTION_REQUESTS: usize = wire::MAX_IN_FLIGHT;

/// A request that finished within this is taken as a sign the connection's next one will too.
const QUICK_REQUEST: Duration = Duration::from_millis(1);

/// Requests running where they were read, on runtime threads, across all connections.
static IN_PLACE: AtomicUsize = AtomicUsize::new(0);

/// Half the cores, at least one. Read once: on Linux the core count comes from cgroup files.
fn in_place_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT
        .get_or_init(|| thread::available_parallelism().map_or(1, |cores| (cores.get() / 2).max(1)))
}

/// Leave to run one request on the calling runtime thread instead of a worker.
///
/// `block_in_place` hands the thread's queue to a replacement drawn from the blocking pool.
/// Unbounded, enough connections doing that at once would leave too few runtime threads for
/// I/O, the accept loop, and the refusals that must not need a worker. At most half the cores'
/// worth run in place; past that, and outside a multi-thread runtime, requests go to workers.
struct InPlace(());
impl InPlace {
    fn claim() -> Option<Self> {
        let multi_thread = tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
            runtime.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        });
        if !multi_thread {
            return None;
        }
        let limit = in_place_limit();
        IN_PLACE
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |running| {
                (running < limit).then_some(running + 1)
            })
            .ok()
            .map(|_| Self(()))
    }

    /// Runs `work` on this thread. A panic is returned as an error, as a worker's would be.
    fn run<T>(self, work: impl FnOnce() -> T) -> io::Result<T> {
        let result = tokio::task::block_in_place(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        });
        drop(self);
        result.map_err(|_| io::Error::other("request worker panicked"))
    }
}
impl Drop for InPlace {
    fn drop(&mut self) {
        IN_PLACE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Threads that execute requests. Connections themselves hold none while idle.
fn request_workers() -> usize {
    // ponytail: fixed bound from the core count; make it a setting when a deployment needs one.
    thread::available_parallelism().map_or(16, |cores| (cores.get() * 4).clamp(16, 256))
}

/// `work`, unless `stop` finishes first. The abandoned future is dropped.
async fn until<T>(stop: impl Future, work: impl Future<Output = T>) -> Option<T> {
    let (mut stop, mut work) = (pin!(stop), pin!(work));
    std::future::poll_fn(|context| {
        if let Poll::Ready(done) = work.as_mut().poll(context) {
            return Poll::Ready(Some(done));
        }
        stop.as_mut().poll(context).map(|_| None)
    })
    .await
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)
}

/// The two ways in. Each has its own connection limit.
#[derive(Clone, Copy)]
enum Entrance {
    Apps,
    Users,
}

fn occupancy(core: &Core, entrance: Entrance) -> Option<(&AtomicUsize, usize)> {
    match entrance {
        Entrance::Apps => Some((&core.active, core.max_connections)),
        Entrance::Users => core
            .users
            .as_ref()
            .map(|door| (&door.active, door.max_connections)),
    }
}

async fn accept(
    listener: TcpListener,
    core: Arc<Core>,
    shutdown: Arc<AtomicBool>,
    entrance: Entrance,
) -> io::Result<()> {
    let Some((active, limit)) = occupancy(&core, entrance) else {
        return Ok(());
    };
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let (stop, stopped) = watch::channel(false);
    let mut connections = JoinSet::new();
    let mut audited_failures = Instant::now();
    while !shutdown.load(Ordering::Relaxed) {
        while connections.try_join_next().is_some() {}
        if matches!(entrance, Entrance::Apps)
            && audited_failures.elapsed() >= Duration::from_secs(1)
        {
            audited_failures = Instant::now();
            let due = core
                .failures
                .lock()
                .map(|mut failures| failures.due(Instant::now()))
                .unwrap_or_default();
            if !due.is_empty() {
                let core = core.clone();
                connections.spawn(async move {
                    let _ = blocking(move || audit_failures(&core, due)).await;
                });
            }
        }
        // The wait only bounds how late shutdown is noticed; a connection is accepted at once.
        let accepted = tokio::time::timeout(Duration::from_millis(5), listener.accept()).await;
        let (socket, peer) = match accepted {
            Err(_) => continue,
            Ok(Ok(accepted)) => accepted,
            Ok(Err(_)) => {
                // Out of descriptors, or a peer that already left: neither ends the server.
                core.rejected_connections.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
        };
        let apps = matches!(entrance, Entrance::Apps);
        // A network that keeps failing to authenticate costs no TLS work until its window ends.
        if apps
            && core
                .failures
                .lock()
                .is_ok_and(|failures| failures.refuses(peer.ip(), Instant::now()))
        {
            core.rejected_connections.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // Too many admissions in progress is treated like a full server: each costs a
        // durable audit record.
        let storm = apps && core.admitting.load(Ordering::Relaxed) >= request_workers();
        if storm
            || active
                .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                    (n < limit).then_some(n + 1)
                })
                .is_err()
        {
            core.rejected_connections.fetch_add(1, Ordering::Relaxed);
            // A bounded number are told to come back; past that the socket is just closed.
            if apps
                && core
                    .turned_away
                    .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                        (n < TURNED_AWAY).then_some(n + 1)
                    })
                    .is_ok()
            {
                let core = core.clone();
                connections.spawn(async move {
                    let _ = turn_away(&core, socket).await;
                    core.turned_away.fetch_sub(1, Ordering::AcqRel);
                });
            }
            continue;
        }
        let (core, stopped) = (core.clone(), stopped.clone());
        connections.spawn(async move {
            let _guard = ConnectionGuard {
                core: core.clone(),
                entrance,
            };
            let served = match entrance {
                Entrance::Apps => connection(core.clone(), socket, peer.ip(), stopped).await,
                Entrance::Users => {
                    users::connection(core.clone(), socket, peer.ip(), stopped).await
                }
            };
            // Errors are deliberately metadata-only; never log request values.
            if served.is_err() {
                core.connection_errors.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    core.stopping.store(true, Ordering::Relaxed);
    if let Ok(cancellations) = core.cancellations.lock() {
        for cancellation in cancellations.values() {
            cancellation.token.store(true, Ordering::Relaxed);
        }
    }
    let _ = stop.send(true);
    while connections.join_next().await.is_some() {}
    if matches!(entrance, Entrance::Apps) {
        let remaining = core
            .failures
            .lock()
            .map(|mut failures| failures.drain())
            .unwrap_or_default();
        let core = core.clone();
        let _ = blocking(move || audit_failures(&core, remaining)).await;
    }
    Ok(())
}

struct ConnectionGuard {
    core: Arc<Core>,
    entrance: Entrance,
}
impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if let Some((active, _)) = occupancy(&self.core, self.entrance) {
            active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

struct ConnectionState {
    core: Arc<Core>,
    database: Database,
    database_name: String,
    namespace: String,
    revalidator: Arc<dyn Fn() -> bool + Send + Sync>,
    session: Session,
    identity: Identity,
    transactions: BTreeMap<u64, Transaction>,
    copies: BTreeMap<u64, CopyJob>,
    response_reservation: Option<FrameReservation>,
}

impl Drop for ConnectionState {
    fn drop(&mut self) {
        if let Ok(mut cancellations) = self.core.cancellations.lock() {
            for id in self.transactions.keys() {
                cancellations.remove(id);
            }
        }
        if let Ok(mut jobs) = self.core.copy_databases.lock() {
            for id in self.copies.keys() {
                jobs.remove(id);
            }
        }
        for job in self.copies.values_mut() {
            job.cancel();
        }
    }
}

/// What every request on a connection is checked against before it runs.
struct Gate {
    revalidator: Arc<dyn Fn() -> bool + Send + Sync>,
    identity: Identity,
}

/// Connections over the limit that may be answered `Busy` at one time.
const TURNED_AWAY: usize = 32;

/// `Busy`, with a wait estimated from recent request times and the work already admitted.
fn busy(core: &Core) -> Error {
    let requests = core.requests.load(Ordering::Relaxed).max(1);
    let average = core.request_micros.load(Ordering::Relaxed) / requests;
    let waiting = core.running.load(Ordering::Relaxed) as u64;
    Error::Busy {
        retry_after_ms: (average * waiting / request_workers() as u64 / 1000).clamp(10, 5000),
    }
}

/// A reply that refuses a request before any of it ran.
fn refusal(core: &Core, request_id: String, input: FrameReservation) -> Outgoing {
    let mut frame = Vec::new();
    let response = Response {
        version: wire::VERSION,
        request_id,
        result: Err(busy(core)),
    };
    let frame = wire::write_frame(&mut frame, &response)
        .is_ok()
        .then_some(frame);
    Outgoing {
        close: frame.is_none(),
        frame,
        _buffers: (input, None),
    }
}

/// Tells a client the server is full: its first request is answered `Busy` and nothing runs.
/// The certificate was verified by TLS; no identity is needed to say this much.
async fn turn_away(core: &Arc<Core>, socket: tokio::net::TcpStream) -> io::Result<()> {
    let told = async {
        let mut stream = tokio_rustls::TlsAcceptor::from(core.tls.clone())
            .accept(socket)
            .await?;
        let (request, input) = read_request(core, &mut stream, 4096).await?;
        if let Some(frame) = refusal(core, request.request_id, input).frame {
            stream.write_all(&frame).await?;
            stream.flush().await?;
        }
        stream.shutdown().await
    };
    tokio::time::timeout(core.timeout.min(Duration::from_secs(5)), told)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// A place among the requests the server has taken on, given back when the request ends.
struct Admitted(Arc<Core>);
impl Drop for Admitted {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Ordinary requests are refused first. Requests that finish work already begun, or act on
/// the connection itself, keep a reserve: refusing a commit or rollback frees nothing.
fn admit_request(core: &Arc<Core>, priority: bool) -> Option<Admitted> {
    let limit = core.request_capacity * if priority { 2 } else { 1 };
    core.running
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
            (n < limit).then_some(n + 1)
        })
        .ok()
        .map(|_| Admitted(core.clone()))
}

async fn connection(
    core: Arc<Core>,
    socket: tokio::net::TcpStream,
    peer: IpAddr,
    stopped: watch::Receiver<bool>,
) -> io::Result<()> {
    let (stream, state, gate) = admission(&core, socket, peer).await?;
    serve_connection(core, state, Arc::new(gate), stream, stopped).await
}

async fn admission(
    core: &Arc<Core>,
    socket: tokio::net::TcpStream,
    peer: IpAddr,
) -> io::Result<(
    tokio_rustls::server::TlsStream<tokio::net::TcpStream>,
    ConnectionState,
    Gate,
)> {
    socket.set_nodelay(true)?;
    let handshake = tokio_rustls::TlsAcceptor::from(core.tls.clone()).accept(socket);
    let stream = match tokio::time::timeout(core.timeout, handshake).await {
        Ok(Ok(stream)) => stream,
        failed => {
            failed_before_admission(core, peer).await;
            return Err(failed
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
                .err()
                .unwrap_or_else(|| io::ErrorKind::Other.into()));
        }
    };
    let chain = stream.get_ref().1.peer_certificates().map(<[_]>::to_vec);
    let admission = core.clone();
    // Counted only from here: the certificate is verified, and what follows is the costly
    // part. A peer that merely stalls its handshake holds no place in the count.
    core.admitting.fetch_add(1, Ordering::AcqRel);
    let admitted = blocking(move || admit(admission, chain, peer)).await;
    core.admitting.fetch_sub(1, Ordering::AcqRel);
    let (state, gate) = admitted??;
    Ok((stream, state, gate))
}

/// Whether the certificate chain is valid now, checked at most once per second.
fn chain_valid(
    core: &Core,
    chain: &[CertificateDer<'static>],
    cache: &Mutex<Option<(u64, bool)>>,
) -> bool {
    cache.lock().is_ok_and(|mut cache| {
        let now = UnixTime::now();
        if let Some((second, valid)) = *cache
            && second == now.as_secs()
        {
            return valid;
        }
        let valid = core
            .verifier
            .verify_client_cert(&chain[0], &chain[1..], now)
            .is_ok();
        // X.509 validity has second precision; mapping revocation is checked every time.
        *cache = Some((now.as_secs(), valid));
        valid
    })
}

/// Maps the verified certificate to an identity and records the admission durably.
fn admit(
    core: Arc<Core>,
    chain: Option<Vec<CertificateDer<'static>>>,
    peer: IpAddr,
) -> io::Result<(ConnectionState, Gate)> {
    let (chain, fingerprint, identity) = match identify(&core, chain) {
        Ok(identified) => identified,
        Err(error) => {
            count_failure(&core, peer);
            return Err(error);
        }
    };
    let auth_core = core.clone();
    let auth_identity = identity.clone();
    let auth_cache = Mutex::new(None);
    let revalidator: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        auth_core
            .identities
            .read()
            .is_ok_and(|identities| identities.get(&fingerprint) == Some(&auth_identity))
            && chain_valid(&auth_core, &chain, &auth_cache)
    });
    let session = database_session(&core.database, &identity, revalidator.clone());
    // Authentication is certificate/mapping metadata, never a data-dependent outcome.
    // A required audit failure prevents admission of an otherwise valid session.
    core.database
        .record_event(&session, "authentication", true)
        .map_err(io::Error::other)?;
    let gate = Gate {
        revalidator: revalidator.clone(),
        identity: identity.clone(),
    };
    let state = ConnectionState {
        database: core.database.clone(),
        core,
        database_name: "default".into(),
        namespace: "public".into(),
        revalidator,
        session,
        identity,
        transactions: BTreeMap::new(),
        copies: BTreeMap::new(),
        response_reservation: None,
    };
    Ok((state, gate))
}

fn identify(
    core: &Core,
    chain: Option<Vec<CertificateDer<'static>>>,
) -> io::Result<(Vec<CertificateDer<'static>>, String, Identity)> {
    let chain = chain.ok_or_else(|| configuration("client certificate required"))?;
    let leaf = chain
        .first()
        .ok_or_else(|| configuration("empty client certificate chain"))?;
    let fingerprint = fingerprint(leaf.as_ref());
    let identity = core
        .identities
        .read()
        .map_err(|_| configuration("identity lock unavailable"))?
        .get(&fingerprint)
        .cloned()
        .ok_or_else(|| configuration("unmapped client certificate"))?;
    Ok((chain, fingerprint, identity))
}

/// Counts a failure before admission against the peer's network. Nothing durable is written
/// per failure; a tally whose window has ended is audited as one event.
fn count_failure(core: &Core, peer: IpAddr) {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let ended = core
        .failures
        .lock()
        .ok()
        .and_then(|mut failures| failures.record(peer, Instant::now(), unix));
    if let Some(tally) = ended {
        audit_failures(core, vec![tally]);
    }
}

async fn failed_before_admission(core: &Arc<Core>, peer: IpAddr) {
    let core = core.clone();
    let _ = blocking(move || count_failure(&core, peer)).await;
}

/// One `authentication_failures` event per network and window. One that cannot be written
/// changes nothing for those peers, which were refused already; an audit write of unknown
/// outcome stops the database's writes on its own.
fn audit_failures(core: &Core, tallies: Vec<failures::Tally>) {
    let session = core
        .database
        .administrative_session("@transport", "@system");
    for tally in tallies {
        let _ = core.database.record_event_detail(
            &session,
            "authentication_failures",
            false,
            Some(tally.detail()),
        );
    }
}

fn record_failed_authentication(core: &Core, identity: Option<&Identity>) -> db_core::Result<()> {
    let session = match identity {
        Some(identity) => core
            .database
            .administrative_session(&identity.principal, &identity.tenant),
        None => core
            .database
            .administrative_session("@transport", "@system"),
    };
    core.database
        .record_event(&session, "authentication", false)
}

/// One reply on its way to the client, with the buffer budget it holds until written.
struct Outgoing {
    /// `None` closes the connection without a reply: a refusal that could not be audited.
    frame: Option<Vec<u8>>,
    close: bool,
    _buffers: (FrameReservation, Option<FrameReservation>),
}

/// The selected context of a connection, copied for a request that needs nothing else from it.
struct Snapshot {
    database: Database,
    database_name: String,
    session: Session,
    namespace: String,
}

enum Target {
    Detached(Box<Snapshot>),
    Connection(Arc<Mutex<ConnectionState>>),
}

type Queued = (
    Request,
    FrameReservation,
    OwnedSemaphorePermit,
    Instant,
    Admitted,
);

/// Closes the connection if a request ends without a reply, as a panic would.
struct Unanswered {
    close: Arc<Notify>,
    answered: bool,
}
impl Drop for Unanswered {
    fn drop(&mut self) {
        if !self.answered {
            self.close.notify_one();
        }
    }
}

/// Operations that read or change what the connection holds: its database, namespace,
/// transactions and copy jobs. Any other request outside a transaction depends only on the
/// selected database and namespace. An operation with its own arm in `dispatch` belongs here.
fn context_operation(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::PreviewDatabaseChange { .. }
            | Operation::ApplyDatabaseChange { .. }
            | Operation::DatabaseList
            | Operation::DatabaseCreate { .. }
            | Operation::DatabaseSelect { .. }
            | Operation::NamespaceSelect { .. }
            | Operation::ApplyNamespaceChange { .. }
            | Operation::Capabilities
            | Operation::Begin
            | Operation::Cancel
            | Operation::Commit
            | Operation::Rollback
            | Operation::Savepoint
            | Operation::RollbackTo { .. }
            | Operation::Outcome { .. }
            | Operation::DatabaseOutcome { .. }
            | Operation::Status
            | Operation::Metrics
            | Operation::Telemetry
            | Operation::Checkpoint
            | Operation::Backup { .. }
            | Operation::RotateKey { .. }
            | Operation::CopyBegin { .. }
            | Operation::CopyNext { .. }
            | Operation::CopyCancel { .. }
            | Operation::Login { .. }
    )
}

/// Reads requests until the peer leaves, the server stops, or a reply closes the connection.
///
/// Requests in a transaction, and those that touch the connection's own context, run one at a
/// time in arrival order. Other requests run at once and are answered as each finishes, so the
/// client matches replies by request ID.
async fn serve_connection<S>(
    core: Arc<Core>,
    state: ConnectionState,
    gate: Arc<Gate>,
    stream: S,
    mut stopped: watch::Receiver<bool>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (reader, writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let (outbox, inbox) = mpsc::channel(CONNECTION_REQUESTS);
    let close = Arc::new(Notify::new());
    let writer = tokio::spawn(write_replies(writer, inbox, core.timeout, close.clone()));
    let state = Arc::new(Mutex::new(state));
    let (lane, queued) = mpsc::unbounded_channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    let ordered = tokio::spawn(serve_in_order(
        core.clone(),
        gate.clone(),
        state.clone(),
        queued,
        waiting.clone(),
        outbox.clone(),
        close.clone(),
    ));
    let permits = Arc::new(Semaphore::new(CONNECTION_REQUESTS));
    let quick = Arc::new(AtomicBool::new(false));
    let connection = Reading {
        quick: &quick,
        core: &core,
        gate: &gate,
        state: &state,
        lane: &lane,
        waiting: &waiting,
        outbox: &outbox,
        permits: &permits,
        close: &close,
    };
    // Reading is abandoned mid-frame here only when the connection is closing anyway.
    let closed = until(stopped.changed(), close.notified());
    let result = until(closed, connection.read(&mut reader))
        .await
        .unwrap_or(Ok(()));
    // Requests already accepted finish and are answered before the connection goes away.
    drop(lane);
    let _ = ordered.await;
    let _ = permits.acquire_many(CONNECTION_REQUESTS as u32).await;
    drop(outbox);
    let written = writer.await.unwrap_or(Ok(()));
    result.and(written)
}

struct Reading<'a> {
    /// Whether the last request served on this connection finished within `QUICK_REQUEST`.
    quick: &'a Arc<AtomicBool>,
    core: &'a Arc<Core>,
    gate: &'a Arc<Gate>,
    state: &'a Arc<Mutex<ConnectionState>>,
    lane: &'a mpsc::UnboundedSender<Queued>,
    waiting: &'a Arc<AtomicUsize>,
    outbox: &'a mpsc::Sender<Outgoing>,
    permits: &'a Arc<Semaphore>,
    close: &'a Arc<Notify>,
}

impl Reading<'_> {
    async fn read(&self, reader: &mut BufReader<impl AsyncRead + Unpin>) -> io::Result<()> {
        let gone = |error: &io::Error| {
            matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::BrokenPipe
            )
        };
        loop {
            let Ok(permit) = self.permits.clone().acquire_owned().await else {
                return Ok(());
            };
            // Waiting for the first byte can be abandoned without losing input.
            match tokio::time::timeout(self.core.timeout, reader.fill_buf()).await {
                // The idle limit applies only while nothing is in flight.
                Err(_) if self.permits.available_permits() + 1 < CONNECTION_REQUESTS => continue,
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
                Ok(Ok([])) => return Ok(()),
                Ok(Ok(_)) => {}
                Ok(Err(error)) if gone(&error) => return Ok(()),
                Ok(Err(error)) => return Err(error),
            }
            let frame = read_request(self.core, reader, self.core.max_request_bytes);
            let (request, input) = match tokio::time::timeout(self.core.timeout, frame).await {
                Ok(Ok(read)) => read,
                Ok(Err(error)) if gone(&error) => return Ok(()),
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(io::ErrorKind::TimedOut.into()),
            };
            let received = Instant::now();
            let priority = request.transaction.is_some() || context_operation(&request.operation);
            let Some(admitted) = admit_request(self.core, priority) else {
                // Answered from here: saying no must not need a worker.
                self.core.shed_requests.fetch_add(1, Ordering::Relaxed);
                let reply = refusal(self.core, request.request_id, input);
                if self.outbox.send(reply).await.is_err() {
                    return Ok(());
                }
                continue;
            };
            // A snapshot is only sound once every earlier ordered request has finished: one of
            // them may select another database or namespace.
            let snapshot = (request.transaction.is_none()
                && !context_operation(&request.operation)
                && self.waiting.load(Ordering::Acquire) == 0)
                .then(|| self.state.try_lock().ok())
                .flatten()
                // The system catalog is rebuilt per request from connection state.
                .filter(|state| state.database_name != "unified")
                .map(|state| Snapshot {
                    database: state.database.clone(),
                    database_name: state.database_name.clone(),
                    session: state.session.clone(),
                    namespace: state.namespace.clone(),
                });
            let Some(snapshot) = snapshot else {
                self.waiting.fetch_add(1, Ordering::AcqRel);
                if self
                    .lane
                    .send((request, input, permit, received, admitted))
                    .is_err()
                {
                    return Ok(());
                }
                continue;
            };
            let mut unanswered = Unanswered {
                close: self.close.clone(),
                answered: false,
            };
            // A request with nothing beside it, on a connection whose last one was quick, runs
            // right here: handing it to a worker and its reply to the writer costs two thread
            // wake-ups, more than most requests take. Nothing else is read meanwhile, so a
            // request that arrives while it runs waits for it; one already received, or a slow
            // predecessor, sends requests to the workers as before.
            if self.quick.load(Ordering::Relaxed)
                && self.permits.available_permits() + 1 == CONNECTION_REQUESTS
                && reader.buffer().is_empty()
                && let Some(in_place) = InPlace::claim()
            {
                let begun = Instant::now();
                let reply = in_place.run(|| {
                    serve(
                        self.core,
                        self.gate,
                        request,
                        input,
                        received,
                        Target::Detached(Box::new(snapshot)),
                    )
                });
                self.quick
                    .store(begun.elapsed() < QUICK_REQUEST, Ordering::Relaxed);
                // A panic leaves the request unanswered, which closes the connection.
                let Ok(reply) = reply else {
                    return Ok(());
                };
                unanswered.answered = true;
                drop(admitted);
                if self.outbox.send(reply).await.is_err() {
                    return Ok(());
                }
                drop(permit);
                continue;
            }
            let (core, gate, outbox) = (self.core.clone(), self.gate.clone(), self.outbox.clone());
            let quick = self.quick.clone();
            tokio::task::spawn_blocking(move || {
                // Moved whole, so it is dropped here and not when this loop turns.
                let mut unanswered = unanswered;
                let begun = Instant::now();
                let reply = serve(
                    &core,
                    &gate,
                    request,
                    input,
                    received,
                    Target::Detached(Box::new(snapshot)),
                );
                quick.store(begun.elapsed() < QUICK_REQUEST, Ordering::Relaxed);
                unanswered.answered = true;
                drop(admitted);
                let _ = outbox.blocking_send(reply);
                drop(permit);
            });
        }
    }
}

async fn serve_in_order(
    core: Arc<Core>,
    gate: Arc<Gate>,
    state: Arc<Mutex<ConnectionState>>,
    mut queued: mpsc::UnboundedReceiver<Queued>,
    waiting: Arc<AtomicUsize>,
    outbox: mpsc::Sender<Outgoing>,
    close: Arc<Notify>,
) {
    while let Some((request, input, permit, received, admitted)) = queued.recv().await {
        let (core, gate, state) = (core.clone(), gate.clone(), state.clone());
        let work = move || {
            let reply = serve(
                &core,
                &gate,
                request,
                input,
                received,
                Target::Connection(state),
            );
            drop(admitted);
            reply
        };
        // These run one at a time in any case, so nothing is gained by sending each to a
        // worker and waiting for it to come back: this task runs it where it stands.
        let reply = match InPlace::claim() {
            Some(in_place) => in_place.run(work),
            None => blocking(work).await,
        };
        waiting.fetch_sub(1, Ordering::AcqRel);
        let Ok(reply) = reply else {
            close.notify_one();
            break;
        };
        let _ = outbox.send(reply).await;
        drop(permit);
    }
}

async fn write_replies(
    mut writer: impl AsyncWrite + Unpin,
    mut inbox: mpsc::Receiver<Outgoing>,
    limit: Duration,
    close: Arc<Notify>,
) -> io::Result<()> {
    let mut result = Ok(());
    while let Some(reply) = inbox.recv().await {
        if let Some(frame) = &reply.frame {
            let write = async {
                writer.write_all(frame).await?;
                writer.flush().await
            };
            result = tokio::time::timeout(limit, write)
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
        }
        if reply.close || result.is_err() {
            break;
        }
    }
    close.notify_one();
    let _ = writer.shutdown().await;
    result
}

/// Runs one request and encodes its reply. Called on a request worker, never on an I/O thread.
fn serve(
    core: &Arc<Core>,
    gate: &Gate,
    request: Request,
    input: FrameReservation,
    received: Instant,
    target: Target,
) -> Outgoing {
    // The revalidator checks the identity mapping on every call and the certificate chain
    // once per second, the precision of X.509 validity.
    let authorized = (gate.revalidator)();
    let started = Instant::now();
    core.requests.fetch_add(1, Ordering::Relaxed);
    let mut output_reservation = None;
    let result = if !authorized {
        if record_failed_authentication(core, Some(&gate.identity)).is_err() {
            return Outgoing {
                frame: None,
                close: true,
                _buffers: (input, None),
            };
        }
        Err(Error::Denied)
    } else if request.version != wire::VERSION {
        Err(Error::Unsupported("protocol version".into()))
    } else if request.request_id.is_empty() || request.request_id.len() > 256 {
        Err(Error::Validation("request ID length".into()))
    } else if request
        .deadline_ms
        .is_some_and(|limit| received.elapsed() >= Duration::from_millis(limit))
    {
        // Too late to start: refused whole, never run late.
        Err(busy(core))
    } else {
        match target {
            Target::Detached(snapshot) => {
                same_hosted_instance(core, &snapshot.database_name, &snapshot.database)
                    .and_then(|()| {
                        autocommit(
                            core,
                            &snapshot.database,
                            &snapshot.session,
                            &snapshot.namespace,
                            &request,
                        )
                    })
                    .map(|(output, reservation)| {
                        output_reservation = reservation;
                        output
                    })
            }
            Target::Connection(state) => match state.lock() {
                Ok(mut state) => {
                    let result = dispatch(&mut state, &request);
                    output_reservation = state.response_reservation.take();
                    result
                }
                Err(_) => Err(Error::StorageUnavailable),
            },
        }
    };
    record_operation(core, &request.operation, result.is_err(), started.elapsed());
    core.request_micros.fetch_add(
        started.elapsed().as_micros().min(u64::MAX as u128) as u64,
        Ordering::Relaxed,
    );
    if result.is_err() {
        core.request_errors.fetch_add(1, Ordering::Relaxed);
    }
    if matches!(&result, Err(Error::Denied)) {
        core.authorization_denials.fetch_add(1, Ordering::Relaxed);
    }
    let mut response = Response {
        version: wire::VERSION,
        request_id: request.request_id,
        result,
    };
    // An output measured while it ran already holds its buffers; only the rest are measured
    // here, before their frame is built.
    if output_reservation.is_none() {
        let mut count = BoundedCount(0);
        if serde_json::to_writer(&mut count, &response).is_err() {
            response.result = Err(Error::ResourceLimit(
                "response frame bytes; narrow the query".into(),
            ));
        } else {
            match reserve_frame(core, count.0) {
                Ok(reservation) => output_reservation = Some(reservation),
                Err(_) => {
                    response.result = Err(Error::ResourceLimit("in-flight response buffers".into()))
                }
            }
        }
    }
    let mut frame = Vec::new();
    if wire::write_frame(&mut frame, &response).is_err() {
        // Too large once wrapped: the reply says so instead of being dropped.
        frame.clear();
        response.result = Err(Error::ResourceLimit(
            "response frame bytes; narrow the query".into(),
        ));
    }
    let frame =
        (!frame.is_empty() || wire::write_frame(&mut frame, &response).is_ok()).then_some(frame);
    Outgoing {
        close: !authorized || frame.is_none(),
        frame,
        _buffers: (input, output_reservation),
    }
}

/// A hosted database that was replaced since the connection selected it is a conflict.
fn same_hosted_instance(core: &Core, name: &str, database: &Database) -> db_core::Result<()> {
    if name == "default" || name == "unified" {
        return Ok(());
    }
    let hosted = core
        .databases
        .lock()
        .map_err(|_| Error::StorageUnavailable)?
        .get(name)?;
    if hosted.database.same_instance(database) {
        Ok(())
    } else {
        Err(Error::Conflict)
    }
}

/// One request outside a transaction: replayed by its receipt, or run and committed alone.
fn autocommit(
    core: &Arc<Core>,
    database: &Database,
    session: &Session,
    namespace: &str,
    request: &Request,
) -> db_core::Result<(Output, Option<FrameReservation>)> {
    let operation = &request.operation;
    let digest: [u8; 32] = Sha256::digest(
        serde_json::to_vec(&(namespace, operation))
            .map_err(|_| Error::Validation("request encoding".into()))?,
    )
    .into();
    let mut held = None;
    let output = replay_or_execute(database, session, &request.request_id, digest, || {
        let mut transaction = database.begin(session)?;
        transaction.set_namespace(namespace)?;
        transaction.bind_request_digest(digest);
        let (output, reservation) = execute_checked(&mut transaction, operation, core)?;
        if transaction.has_writes() {
            drop(reservation);
            transaction.commit(&request.request_id).map(Output::Receipt)
        } else {
            transaction.rollback()?;
            held = Some(reservation);
            Ok(output)
        }
    })?;
    Ok((output, held))
}

fn database_session(
    database: &Database,
    identity: &Identity,
    check: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Session {
    let session = if identity.admin {
        database.administrative_session(&identity.principal, &identity.tenant)
    } else {
        database.session(&identity.principal, &identity.tenant)
    };
    session.with_revalidator(move || check())
}
fn require_idle_context(state: &ConnectionState, id: Option<u64>) -> db_core::Result<()> {
    require_no_transaction(id)?;
    state.database.begin(&state.session)?.capabilities()?;
    if !state.transactions.is_empty() || state.copies.values().any(|job| !job.progress().complete) {
        return Err(Error::Unsupported(
            "end transactions and release active copy jobs before changing context".into(),
        ));
    }
    Ok(())
}
fn database_preview(
    hosts: &databases::DatabaseHosts,
    name: &str,
    action: &db_core::HierarchyAction,
    identity: &Identity,
    revalidator: Arc<dyn Fn() -> bool + Send + Sync>,
) -> db_core::Result<db_core::HierarchyPreview> {
    let hosted = hosts.get(name)?;
    let session = database_session(&hosted.database, identity, revalidator);
    let tx = hosted.database.begin(&session)?;
    let (mut affected, records) = tx.hierarchy_objects()?;
    affected.insert(0, format!("database:{name}"));
    let sequence = tx.management_sequence()?;
    let token = Sha256::digest(
        serde_json::to_vec(&(name, action, sequence, hosts.revision(name)?))
            .map_err(|_| Error::Validation("preview encoding".into()))?,
    )
    .iter()
    .map(|b| format!("{b:02x}"))
    .collect();
    let mut blocked = Vec::new();
    if name == "default" {
        blocked.push("The default database is host-protected.".into());
    }
    match action {
        db_core::HierarchyAction::Rename { new_name } => {
            if new_name == "default"
                || new_name == "unified"
                || new_name.is_empty()
                || new_name.len() > 63
                || !new_name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
            {
                blocked.push("Invalid or protected destination database name.".into());
            }
            if hosts.get(new_name).is_ok() {
                blocked.push("Destination database already exists.".into());
            }
        }
        db_core::HierarchyAction::Delete { cascade: false } => {
            if records > 0
                || affected.iter().any(|object| {
                    object != &format!("database:{name}") && object != "namespace:public"
                })
            {
                blocked.push(
                    "RESTRICT: database contains objects. Review CASCADE to delete its contents."
                        .into(),
                );
            }
        }
        _ => {}
    }
    Ok(db_core::HierarchyPreview {
        token,
        sequence,
        affected,
        warnings: if matches!(action, db_core::HierarchyAction::Delete { .. }) {
            vec!["Encrypted database files and key are retained for offline recovery; deletion does not reclaim disk space.".into()]
        } else {
            vec![]
        },
        blocked,
        records,
    })
}

fn system_database(state: &ConnectionState) -> db_core::Result<Database> {
    if !state.identity.admin || !(state.revalidator)() {
        return Err(Error::Denied);
    }
    let principals = state
        .core
        .identities
        .read()
        .map_err(|_| Error::StorageUnavailable)?
        .values()
        .map(|i| db_core::SystemPrincipal {
            principal: i.principal.clone(),
            tenant: i.tenant.clone(),
            administrator: i.admin,
        })
        .collect();
    let hosts = state
        .core
        .databases
        .lock()
        .map_err(|_| Error::StorageUnavailable)?;
    let mut sources = Vec::new();
    for info in hosts.list() {
        let hosted = hosts.get(&info.name)?;
        let session =
            database_session(&hosted.database, &state.identity, state.revalidator.clone());
        sources.push((info.name, hosted.database.begin(&session)?.admin_catalog()?));
    }
    drop(hosts);
    let session = database_session(
        &state.core.database,
        &state.identity,
        state.revalidator.clone(),
    );
    state
        .core
        .database
        .system_catalog(&session, sources, principals)
}

fn dispatch(state: &mut ConnectionState, request: &Request) -> db_core::Result<Output> {
    let id = request.transaction;
    let core = state.core.clone();
    if state.database_name == "unified" {
        // The core seal also rejects writes hidden inside SQL, calls, and batches.
        if !matches!(
            request.operation,
            Operation::DatabaseList
                | Operation::DatabaseSelect { .. }
                | Operation::NamespaceList
                | Operation::NamespaceSelect { .. }
                | Operation::Capabilities
                | Operation::Catalog
                | Operation::AdminCatalog
                | Operation::Sql { .. }
                | Operation::Scan { .. }
                | Operation::Get { .. }
                | Operation::Range { .. }
                | Operation::Begin
                | Operation::Rollback
                | Operation::Savepoint
                | Operation::RollbackTo { .. }
                | Operation::Commit
                | Operation::Cancel
                | Operation::Outcome { .. }
                | Operation::Status
                | Operation::AtomicBatch { .. }
        ) {
            return Err(Error::Unsupported("system catalog is read-only".into()));
        }
        if id.is_none() && !matches!(request.operation, Operation::DatabaseSelect { .. }) {
            let database = system_database(state)?;
            state.session = database_session(&database, &state.identity, state.revalidator.clone());
            state.database = database;
        }
    }
    let _lifecycle = if matches!(
        request.operation,
        Operation::Begin
            | Operation::CopyBegin { .. }
            | Operation::DatabaseSelect { .. }
            | Operation::ApplyDatabaseChange { .. }
    ) {
        Some(
            core.lifecycle_gate
                .lock()
                .map_err(|_| Error::StorageUnavailable)?,
        )
    } else {
        None
    };
    if matches!(request.operation, Operation::ApplyNamespaceChange { .. }) {
        require_admin(state, id)?;
        require_idle_context(state, id)?;
    }
    if !matches!(
        request.operation,
        Operation::DatabaseSelect { .. } | Operation::DatabaseOutcome { .. }
    ) {
        same_hosted_instance(&state.core, &state.database_name, &state.database)?;
    }
    match &request.operation {
        Operation::PreviewDatabaseChange { name, action } => {
            require_admin(state, id)?;
            let hosts = state
                .core
                .databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            let mut preview = database_preview(
                &hosts,
                name,
                action,
                &state.identity,
                state.revalidator.clone(),
            )?;
            if state
                .core
                .cancellations
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .values()
                .any(|c| c.database == *name)
                || state
                    .core
                    .copy_databases
                    .lock()
                    .map_err(|_| Error::StorageUnavailable)?
                    .values()
                    .any(|db| db == name)
            {
                preview.blocked.push(
                    "End active transactions and copy jobs before managing this database.".into(),
                );
            }
            Ok(Output::HierarchyPreview(preview))
        }
        Operation::ApplyDatabaseChange {
            name,
            action,
            expected_token,
        } => {
            require_admin(state, id)?;
            require_idle_context(state, id)?;
            let digest: [u8; 32] = Sha256::digest(
                serde_json::to_vec(&request.operation)
                    .map_err(|_| Error::Validation("request encoding".into()))?,
            )
            .into();
            let mut hosts = state
                .core
                .databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            if let Some(receipt) = hosts.creation_outcome(
                &state.identity.principal,
                &state.identity.tenant,
                &request.request_id,
            ) {
                if receipt.digest != digest {
                    return Err(Error::RequestMismatch);
                }
                return Ok(Output::Receipt(receipt));
            }
            let preview = database_preview(
                &hosts,
                name,
                action,
                &state.identity,
                state.revalidator.clone(),
            )?;
            if &preview.token != expected_token {
                return Err(Error::Conflict);
            }
            if !preview.blocked.is_empty() {
                return Err(Error::Validation(preview.blocked.join(" ")));
            }
            if state
                .core
                .cancellations
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .values()
                .any(|c| c.database == *name)
                || state
                    .core
                    .copy_databases
                    .lock()
                    .map_err(|_| Error::StorageUnavailable)?
                    .values()
                    .any(|db| db == name)
            {
                return Err(Error::Unsupported(
                    "end active transactions and copy jobs before database management".into(),
                ));
            }
            let receipt = hosts.change(
                name,
                action,
                preview.sequence,
                &request.request_id,
                &state.identity.principal,
                &state.identity.tenant,
                digest,
            )?;
            if let Ok(mut telemetry) = state.core.telemetry.lock() {
                telemetry.remove(name);
                if let db_core::HierarchyAction::Rename { new_name } = action {
                    telemetry.remove(new_name);
                }
            }
            Ok(Output::Receipt(receipt))
        }
        Operation::DatabaseList => {
            require_no_transaction(id)?;
            state.database.begin(&state.session)?.capabilities()?;
            let hosts = state
                .core
                .databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            let mut visible = Vec::new();
            for info in hosts.list() {
                let hosted = hosts.get(&info.name)?;
                let session =
                    database_session(&hosted.database, &state.identity, state.revalidator.clone());
                if info.is_default || hosted.database.begin(&session)?.has_database_access()? {
                    visible.push(info);
                }
            }
            if state.identity.admin {
                visible.push(db_core::DatabaseInfo {
                    name: "unified".into(),
                    is_default: false,
                    read_only: true,
                });
            }
            Ok(Output::Databases(visible))
        }
        Operation::DatabaseCreate { name } => {
            require_admin(state, id)?;
            require_idle_context(state, id)?;
            state.database.status(&state.session)?;
            let digest: [u8; 32] = Sha256::digest(
                serde_json::to_vec(&request.operation)
                    .map_err(|_| Error::Validation("request encoding".into()))?,
            )
            .into();
            let mut hosts = state
                .core
                .databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            if let Some(receipt) = hosts.creation_outcome(
                &state.identity.principal,
                &state.identity.tenant,
                &request.request_id,
            ) {
                if receipt.digest != digest {
                    return Err(Error::RequestMismatch);
                }
                return Ok(Output::Receipt(receipt));
            }
            hosts
                .create(
                    name,
                    &request.request_id,
                    &state.identity.principal,
                    &state.identity.tenant,
                    digest,
                )
                .map(Output::Receipt)
        }
        Operation::DatabaseSelect { name } => {
            require_no_transaction(id)?;
            if !(state.revalidator)() {
                return Err(Error::Denied);
            }
            if !state.transactions.is_empty()
                || state.copies.values().any(|job| !job.progress().complete)
            {
                return Err(Error::Unsupported(
                    "end transactions and active copy jobs before changing context".into(),
                ));
            }
            if name == "unified" {
                let database = system_database(state)?;
                state.session =
                    database_session(&database, &state.identity, state.revalidator.clone());
                state.database = database;
                state.database_name = name.clone();
                state.namespace = "public".into();
                state.copies.clear();
                return Ok(Output::Ok);
            }
            let hosted = state
                .core
                .databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .get(name)
                .map_err(|error| {
                    if state.identity.admin {
                        error
                    } else {
                        Error::Denied
                    }
                })?;
            let session =
                database_session(&hosted.database, &state.identity, state.revalidator.clone());
            if name != "default" && !hosted.database.begin(&session)?.has_database_access()? {
                return Err(Error::Denied);
            }
            state.copies.clear();
            state.database = hosted.database;
            state.database_name = hosted.name;
            state.namespace = "public".into();
            state.session = session;
            Ok(Output::Ok)
        }
        Operation::NamespaceSelect { name } => {
            require_idle_context(state, id)?;
            let mut tx = state.database.begin(&state.session)?;
            tx.set_namespace(name)?;
            state.namespace = name.clone();
            state.copies.clear();
            Ok(Output::Ok)
        }
        Operation::Capabilities => {
            let mut capabilities = if let Some(id) = id {
                state
                    .transactions
                    .get(&id)
                    .ok_or(Error::NotFound)?
                    .capabilities()?
            } else {
                state.database.begin(&state.session)?.capabilities()?
            };
            capabilities.features.push("databases".into());
            Ok(Output::Capabilities(capabilities))
        }
        Operation::Begin => {
            require_no_transaction(id)?;
            if state.transactions.len() >= 16 {
                return Err(Error::ResourceLimit("connection transactions".into()));
            }
            let mut transaction = state.database.begin(&state.session)?;
            transaction.set_namespace(&state.namespace)?;
            let id = state.core.next.fetch_add(1, Ordering::Relaxed);
            state
                .core
                .cancellations
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .insert(
                    id,
                    Cancellation {
                        principal: state.identity.principal.clone(),
                        tenant: state.identity.tenant.clone(),
                        database: state.database_name.clone(),
                        token: transaction.cancellation(),
                    },
                );
            state.transactions.insert(id, transaction);
            Ok(Output::Transaction(id))
        }
        Operation::Cancel => {
            let id = id.ok_or(Error::NotFound)?;
            let cancellations = state
                .core
                .cancellations
                .lock()
                .map_err(|_| Error::StorageUnavailable)?;
            let cancellation = cancellations
                .get(&id)
                .filter(|c| {
                    c.principal == state.identity.principal
                        && c.tenant == state.identity.tenant
                        && c.database == state.database_name
                })
                .ok_or(Error::NotFound)?;
            cancellation.token.store(true, Ordering::Relaxed);
            Ok(Output::Ok)
        }
        Operation::Commit | Operation::Rollback => {
            let id = id.ok_or(Error::NotFound)?;
            let transaction = state.transactions.remove(&id).ok_or(Error::NotFound)?;
            state
                .core
                .cancellations
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .remove(&id);
            if matches!(request.operation, Operation::Commit) {
                transaction.commit(&request.request_id).map(Output::Receipt)
            } else {
                transaction.rollback().map(|()| Output::Ok)
            }
        }
        Operation::Savepoint => {
            let tx = state
                .transactions
                .get_mut(&id.ok_or(Error::NotFound)?)
                .ok_or(Error::NotFound)?;
            Ok(Output::Savepoint(tx.savepoint()))
        }
        Operation::RollbackTo { savepoint } => {
            state
                .transactions
                .get_mut(&id.ok_or(Error::NotFound)?)
                .ok_or(Error::NotFound)?
                .rollback_to(*savepoint)?;
            Ok(Output::Ok)
        }
        Operation::Outcome { id: request_id } => {
            require_no_transaction(id)?;
            state
                .database
                .lookup_receipt(&state.session, request_id)
                .map(Output::Outcome)
        }
        Operation::DatabaseOutcome { id: request_id } => {
            require_no_transaction(id)?;
            if !state.identity.admin || !(state.revalidator)() {
                return Err(Error::Denied);
            }
            Ok(Output::Outcome(
                state
                    .core
                    .databases
                    .lock()
                    .map_err(|_| Error::StorageUnavailable)?
                    .creation_outcome(
                        &state.identity.principal,
                        &state.identity.tenant,
                        request_id,
                    ),
            ))
        }
        Operation::Status => {
            require_no_transaction(id)?;
            state.database.status(&state.session).map(Output::Status)
        }
        Operation::Metrics => {
            require_admin(state, id)?;
            Ok(Output::Rows {
                columns: vec!["metric".into(), "value".into()],
                rows: metrics(&state.core)
                    .into_iter()
                    .map(|(key, value)| {
                        vec![
                            Value::Text(key),
                            Value::Int(value.min(i64::MAX as u64) as i64),
                        ]
                    })
                    .collect(),
                affected: 0,
            })
        }
        Operation::Telemetry => {
            require_admin(state, id)?;
            // Validate the core session on every read, even when the sample is cached.
            state.database.status(&state.session)?;
            state
                .core
                .telemetry
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .get(&state.database_name)
                .cloned()
                .unwrap_or_else(|| Err(Error::Unsupported("telemetry sample warming".into())))
                .map(Output::Telemetry)
        }
        // A login is the first request on user access and nothing else, anywhere.
        Operation::Login { .. } => Err(Error::Denied),
        Operation::Checkpoint => {
            require_no_transaction(id)?;
            state.database.checkpoint(&state.session)?;
            Ok(Output::Ok)
        }
        Operation::Backup { destination } => {
            require_admin(state, id)?;
            let path = child_path(
                state.core.backup_root.as_deref().ok_or(Error::Denied)?,
                &if state.database_name == "default" {
                    destination.clone()
                } else {
                    format!("{}-{destination}", state.database_name)
                },
            )?;
            state.database.backup(&state.session, &path)?;
            Ok(Output::Ok)
        }
        Operation::RotateKey { key_file } => {
            require_admin(state, id)?;
            if state.database_name != "default" {
                return Err(Error::Unsupported(
                    "hosted database key rotation requires host-controlled key replacement".into(),
                ));
            }
            let path = child_path(&state.core.key_root, key_file)?;
            let key = read_database_key(&path).map_err(|_| Error::StorageUnavailable)?;
            state.database.rotate_key(&state.session, key)?;
            Ok(Output::Ok)
        }
        Operation::CopyBegin {
            source,
            destination,
            chunk_rows,
        } => {
            require_no_transaction(id)?;
            if state.copies.len() >= 16 {
                return Err(Error::ResourceLimit("connection copy jobs".into()));
            }
            let job =
                state
                    .database
                    .start_copy(&state.session, source, destination, *chunk_rows)?;
            let id = state.core.next.fetch_add(1, Ordering::Relaxed);
            state.copies.insert(id, job);
            state
                .core
                .copy_databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .insert(id, state.database_name.clone());
            Ok(Output::CopyStarted(id))
        }
        Operation::CopyNext { job } => {
            require_no_transaction(id)?;
            let progress = state
                .copies
                .get_mut(job)
                .ok_or(Error::NotFound)?
                .next_chunk(&request.request_id)?;
            if progress.complete {
                state
                    .core
                    .copy_databases
                    .lock()
                    .map_err(|_| Error::StorageUnavailable)?
                    .remove(job);
            }
            Ok(Output::CopyProgress(progress))
        }
        Operation::CopyCancel { job } => {
            require_no_transaction(id)?;
            state
                .core
                .copy_databases
                .lock()
                .map_err(|_| Error::StorageUnavailable)?
                .remove(job);
            let mut job = state.copies.remove(job).ok_or(Error::NotFound)?;
            job.cancel();
            Ok(Output::CopyProgress(job.progress()))
        }
        operation => {
            if let Some(id) = id {
                let transaction = state.transactions.get_mut(&id).ok_or(Error::NotFound)?;
                let (output, reservation) = execute_checked(transaction, operation, &state.core)?;
                state.response_reservation = Some(reservation);
                Ok(output)
            } else {
                let (output, reservation) = autocommit(
                    &state.core,
                    &state.database,
                    &state.session,
                    &state.namespace,
                    request,
                )?;
                state.response_reservation = reservation;
                Ok(output)
            }
        }
    }
}

fn replay_or_execute(
    database: &Database,
    session: &Session,
    request_id: &str,
    digest: [u8; 32],
    execute: impl FnOnce() -> db_core::Result<Output>,
) -> db_core::Result<Output> {
    let replay = || {
        database
            .lookup_receipt(session, request_id)?
            .map(|receipt| {
                if receipt.digest == digest {
                    Ok(receipt)
                } else {
                    Err(Error::RequestMismatch)
                }
            })
            .transpose()
    };
    if let Some(receipt) = replay()? {
        return Ok(Output::Receipt(receipt));
    }
    let result = execute();
    // A peer may commit after our first lookup but before execution observes its rows.
    if !matches!(&result, Ok(Output::Receipt(_)))
        && let Some(receipt) = replay()?
    {
        return Ok(Output::Receipt(receipt));
    }
    result
}

#[cfg(test)]
mod replay_tests;

fn execute_checked(
    tx: &mut Transaction,
    operation: &Operation,
    core: &Arc<Core>,
) -> db_core::Result<(Output, FrameReservation)> {
    tx.statement(|tx| {
        let output = execute(tx, operation)?;
        let mut count = BoundedCount(0);
        serde_json::to_writer(&mut count, &output)
            .map_err(|_| Error::ResourceLimit("response frame bytes".into()))?;
        if count.0 > wire::MAX_FRAME - 1024 {
            return Err(Error::ResourceLimit("response frame bytes".into()));
        }
        let reservation = reserve_frame(core, count.0 + 1024)
            .map_err(|_| Error::ResourceLimit("in-flight response buffers".into()))?;
        Ok((output, reservation))
    })
}

fn execute(tx: &mut Transaction, operation: &Operation) -> db_core::Result<Output> {
    match operation {
        Operation::PreviewStorageCleanup { connection } => tx
            .preview_storage_cleanup(connection)
            .map(Output::StorageCleanupPreview),
        Operation::ApplyStorageCleanup {
            preview,
            backups_released,
        } => {
            tx.apply_storage_cleanup(preview, *backups_released)?;
            Ok(Output::Ok)
        }
        Operation::StorageConnections => tx.storage_connections().map(Output::StorageConnections),
        Operation::SaveStorageConnection(connection) => {
            tx.save_storage_connection(connection.clone())?;
            Ok(Output::Ok)
        }
        Operation::ValidateStorageConnection(connection) => {
            tx.validate_storage_connection(connection)?;
            Ok(Output::Ok)
        }
        Operation::RemoveStorageConnection { name } => {
            tx.remove_storage_connection(name)?;
            Ok(Output::Ok)
        }
        Operation::BindStorageConnection {
            table,
            field,
            connection,
        } => {
            tx.bind_storage_connection(table, field, connection.clone())?;
            Ok(Output::Ok)
        }
        Operation::FileAccess { table, key, field } => {
            tx.file_access(table, key, field).map(Output::FileAccess)
        }
        Operation::Catalog => tx.catalog().map(Output::Catalog),
        Operation::PreviewNamespaceChange { name, action } => tx
            .preview_namespace_change(name, action)
            .map(Output::HierarchyPreview),
        Operation::ApplyNamespaceChange {
            name,
            action,
            expected_token,
        } => tx
            .apply_namespace_change(name, action, expected_token)
            .map(Output::MigrationPreview),
        Operation::NamespaceList => tx.namespace_names().map(Output::Namespaces),
        Operation::NamespaceCreate { name } => {
            tx.create_namespace(name)?;
            Ok(Output::Ok)
        }
        Operation::GraphCatalog => tx.graph_catalog().map(Output::GraphCatalog),
        Operation::Capabilities => tx.capabilities().map(Output::Capabilities),
        Operation::AdminCatalog => {
            let mut catalog = tx.admin_catalog()?;
            catalog.routine_kinds = catalog
                .routines
                .iter()
                .map(|r| {
                    (
                        r.name.clone(),
                        catalog
                            .routine_sources
                            .get(&r.name)
                            .filter(|_| !catalog.routine_source_stale.contains(&r.name))
                            .and_then(|source| db_sql::routine_kind(source))
                            .unwrap_or("Native")
                            .into(),
                    )
                })
                .collect();
            Ok(Output::AdminCatalog(catalog))
        }
        Operation::RoleChange(change) => {
            tx.change_role(change.clone())?;
            Ok(Output::Ok)
        }
        Operation::EffectiveAccess {
            principal,
            tenant,
            resource,
        } => tx
            .effective_access(principal, tenant, resource)
            .map(Output::EffectiveAccess),
        Operation::CheckPolicy { check } => {
            tx.check_policy(check.clone()).map(Output::PolicyDecision)
        }
        Operation::PreviewMigration(migration) => tx
            .preview_migration(migration)
            .map(Output::MigrationPreview),
        Operation::ApplyMigration(migration) => {
            tx.apply_migration(migration).map(Output::MigrationPreview)
        }
        Operation::CompileExpression { source, columns } => {
            if !tx.capabilities()?.admin {
                return Err(Error::Denied);
            }
            let expression = db_sql::compile_expression(source, columns, 0)?;
            Ok(Output::Definition(
                serde_json::to_value(expression)
                    .map_err(|_| Error::Validation("expression encoding".into()))?,
            ))
        }
        Operation::GraphExplore {
            table,
            start,
            hops,
            inbound,
        } => tx
            .graph_explore(table, start, *hops, *inbound)
            .map(Output::GraphView),
        Operation::Patch {
            table,
            key,
            changes,
        } => {
            tx.patch_labeled(table, key, LabeledRow::input(changes.clone()))?;
            Ok(Output::Ok)
        }
        Operation::CreateJsonIndex { table, index } => {
            tx.create_json_index(table, index.clone())?;
            Ok(Output::Ok)
        }
        Operation::DropIndex { table, name } => {
            tx.drop_index(table, name)?;
            Ok(Output::Ok)
        }
        Operation::RebuildIndexes { table } => {
            tx.rebuild_index(table)?;
            Ok(Output::Ok)
        }
        Operation::ReplaceSearchIndex { table, index } => tx.statement(|tx| {
            if !tx.capabilities()?.admin {
                return Err(Error::Denied);
            }
            if !tx
                .table(table)?
                .search
                .iter()
                .any(|existing| existing.name == index.name)
            {
                return Err(Error::NotFound);
            }
            tx.drop_index(table, &index.name)?;
            tx.create_search_index(table, index.clone())?;
            Ok(Output::Ok)
        }),
        Operation::UpdateSearchSettings {
            table,
            index,
            settings,
        } => {
            tx.update_search_settings(table, index, settings.clone())?;
            Ok(Output::Ok)
        }
        Operation::RegisterJsonSchema {
            name,
            version,
            schema,
        } => {
            tx.register_json_schema(name, *version, schema.clone())?;
            Ok(Output::Ok)
        }
        Operation::MigrateJsonSchema {
            table,
            field,
            name,
            version,
        } => {
            tx.migrate_json_schema(table, field, name, *version)?;
            Ok(Output::Ok)
        }
        Operation::DropRoutine { name, cascade } => {
            tx.drop_routine(name, *cascade)?;
            Ok(Output::Ok)
        }
        Operation::DropTrigger { name } => {
            tx.drop_trigger(name)?;
            Ok(Output::Ok)
        }
        Operation::AtomicBatch { operations } => {
            if operations.is_empty() || operations.len() > 1000 {
                return Err(Error::ResourceLimit(
                    "atomic batch operations 1..1000".into(),
                ));
            }
            tx.statement(|tx| {
                for operation in operations {
                    if !matches!(
                        operation,
                        Operation::Insert { .. }
                            | Operation::Put { .. }
                            | Operation::Patch { .. }
                            | Operation::Delete { .. }
                            | Operation::Cas { .. }
                            | Operation::PatchJson { .. }
                            | Operation::Expire { .. }
                            | Operation::Sql { .. }
                            | Operation::Call { .. }
                            | Operation::DropTrigger { .. }
                            | Operation::RegisterTrigger(_)
                    ) {
                        return Err(Error::Unsupported(
                            "atomic batches accept data mutations, SQL, and routine calls".into(),
                        ));
                    }
                    execute(tx, operation)?;
                }
                Ok(Output::Ok)
            })
        }
        Operation::Range {
            table,
            start,
            end,
            limit,
        } => {
            if *limit == 0 || *limit > 1000 {
                return Err(Error::ResourceLimit("range limit 1..1000".into()));
            }
            Ok(Output::Records(
                tx.range(table, start.as_ref(), end.as_ref(), *limit)?
                    .rows
                    .into_iter()
                    .map(|row| row.values())
                    .collect(),
            ))
        }
        Operation::Sql { query, params } => {
            let result = db_sql::execute(tx, query, params)?;
            Ok(Output::Rows {
                columns: result.columns,
                rows: result.rows,
                affected: result.affected,
            })
        }
        Operation::Expire { table, key, ttl_ms } => {
            tx.expire(table, key, *ttl_ms)?;
            Ok(Output::Ok)
        }
        Operation::Ttl { table, key } => Ok(Output::Value(tx.ttl_ms(table, key)?.value().clone())),
        Operation::Get { table, key } => {
            let record = tx.get_versioned(table, key)?;
            Ok(match record {
                Some(record) => Output::Record {
                    row: Some(record.row.values()),
                    version: Some(record.version),
                },
                None => Output::Record {
                    row: None,
                    version: None,
                },
            })
        }
        Operation::Scan { table } => Ok(Output::Records(
            tx.scan(table)?
                .rows
                .into_iter()
                .map(|row| row.values())
                .collect(),
        )),
        Operation::Insert { table, row } => {
            tx.insert(table, row.clone())?;
            Ok(Output::Ok)
        }
        Operation::Put { table, row } => {
            tx.put(table, row.clone())?;
            Ok(Output::Ok)
        }
        Operation::PatchJson {
            table,
            key,
            field,
            path,
            replacement,
        } => {
            tx.patch_json(
                table,
                key,
                field,
                path,
                replacement.clone().map(Datum::input),
            )?;
            Ok(Output::Ok)
        }
        Operation::Delete { table, key } => Ok(Output::Value(Value::Bool(tx.delete(table, key)?))),
        Operation::Cas {
            table,
            key,
            expected,
            row,
        } => Ok(Output::Value(Value::Bool(tx.compare_and_set(
            table,
            key,
            expected.as_ref(),
            row.clone(),
        )?))),
        Operation::CreateTable(table) => {
            tx.create_table(table.clone())?;
            Ok(Output::Ok)
        }
        Operation::CreateIndex { table, index } => {
            tx.create_index(table, index.clone())?;
            Ok(Output::Ok)
        }
        Operation::CreateSearchIndex { table, index } => {
            tx.create_search_index(table, index.clone())?;
            Ok(Output::Ok)
        }
        Operation::Grant {
            principal,
            tenant,
            table,
            policy,
        } => {
            tx.grant(principal, tenant, table, policy.clone())?;
            Ok(Output::Ok)
        }
        Operation::Search {
            table,
            index,
            query,
            limit,
        } => Ok(Output::Search(
            tx.search(table, index, query, *limit)?
                .hits
                .into_iter()
                .map(|hit| WireSearchHit {
                    key: hit.key,
                    row: hit.row.values(),
                    score: hit.score,
                })
                .collect(),
        )),
        Operation::SearchRequest(request) => {
            let response = tx.search_request(request)?;
            Ok(Output::SearchResponse(db_core::wire::WireSearchResponse {
                hits: response
                    .hits
                    .into_iter()
                    .map(|found| db_core::wire::WireSearchResponseHit {
                        key: found.hit.key,
                        row: found.hit.row.values(),
                        score: found.hit.score,
                        highlights: found.highlights,
                        snippets: found.snippets,
                    })
                    .collect(),
                total: response.total,
                facets: response.facets,
                stats: response.stats,
            }))
        }
        Operation::SearchSuggest {
            table,
            index,
            field,
            prefix,
            limit,
        } => Ok(Output::Suggestions(tx.search_suggest(
            table,
            index,
            field.as_deref(),
            prefix,
            *limit,
        )?)),
        Operation::Traverse {
            table,
            start,
            hops,
            inbound,
        } => Ok(Output::Records(
            tx.traverse(table, start, *hops, *inbound)?
                .rows
                .into_iter()
                .map(|row| row.values())
                .collect(),
        )),
        Operation::RegisterRoutine(routine) => {
            tx.register_routine(routine.clone())?;
            Ok(Output::Ok)
        }
        Operation::RegisterTrigger(trigger) => {
            tx.register_trigger(trigger.clone())?;
            Ok(Output::Ok)
        }
        Operation::Call { routine, args } => Ok(Output::Value(
            tx.call(
                routine,
                &args.iter().cloned().map(Datum::input).collect::<Vec<_>>(),
            )?
            .value()
            .clone(),
        )),
        _ => Err(Error::Unsupported(
            "operation cannot execute inside a transaction".into(),
        )),
    }
}

fn require_no_transaction(id: Option<u64>) -> db_core::Result<()> {
    if id.is_some() {
        Err(Error::Validation(
            "operation requires no transaction handle".into(),
        ))
    } else {
        Ok(())
    }
}

fn resource_sample(
    core: &Core,
    hosted: &databases::HostedDatabase,
) -> db_core::Result<ResourceSample> {
    let mut samplers = core
        .samplers
        .lock()
        .map_err(|_| Error::StorageUnavailable)?;
    let sampler = samplers
        .entry(hosted.directory.to_string_lossy().into_owned())
        .or_insert_with(|| telemetry::Sampler::new(hosted.directory.clone(), core.admission_limit));
    let mut sample = sampler.sample();
    let session = hosted
        .database
        .administrative_session("@telemetry", "@system");
    let sequence = hosted.database.commit_sequence(&session)?;
    sample.collections = sampler.collections(sequence, Instant::now(), || {
        hosted.database.collection_usage(&session)
    })?;
    drop(samplers);
    sample.active_connections = core.active.load(Ordering::Relaxed) as u64;
    sample.max_connections = core.max_connections as u64;
    sample.active_transactions = core
        .cancellations
        .lock()
        .map_err(|_| Error::StorageUnavailable)?
        .values()
        .filter(|c| c.database == hosted.name)
        .count() as u64;
    sample.operations = core
        .operations
        .lock()
        .map_err(|_| Error::StorageUnavailable)?
        .clone();
    Ok(sample)
}

// Static operation families prevent identifiers, SQL text, and bind values entering metrics.
fn operation_family(operation: &Operation) -> &'static str {
    match operation {
        Operation::PreviewStorageCleanup { .. } | Operation::ApplyStorageCleanup { .. } => {
            "object_storage"
        }
        Operation::StorageConnections
        | Operation::SaveStorageConnection(_)
        | Operation::ValidateStorageConnection(_)
        | Operation::RemoveStorageConnection { .. }
        | Operation::BindStorageConnection { .. }
        | Operation::FileAccess { .. } => "object_storage",
        Operation::Catalog
        | Operation::Capabilities
        | Operation::AdminCatalog
        | Operation::DatabaseList
        | Operation::NamespaceList => "catalog",
        Operation::PreviewDatabaseChange { .. }
        | Operation::ApplyDatabaseChange { .. }
        | Operation::PreviewNamespaceChange { .. }
        | Operation::ApplyNamespaceChange { .. }
        | Operation::DatabaseCreate { .. }
        | Operation::DatabaseSelect { .. }
        | Operation::NamespaceCreate { .. }
        | Operation::NamespaceSelect { .. } => "schema",
        Operation::Expire { .. } | Operation::Ttl { .. } => "key_value",
        Operation::Sql { .. } => "sql",
        Operation::Get { .. }
        | Operation::Scan { .. }
        | Operation::Range { .. }
        | Operation::Insert { .. }
        | Operation::Put { .. }
        | Operation::Patch { .. }
        | Operation::Delete { .. }
        | Operation::Cas { .. } => "key_value",
        Operation::PatchJson { .. }
        | Operation::RegisterJsonSchema { .. }
        | Operation::MigrateJsonSchema { .. } => "json",
        Operation::GraphExplore { .. } | Operation::Traverse { .. } | Operation::GraphCatalog => {
            "graph"
        }
        Operation::Search { .. }
        | Operation::SearchRequest(_)
        | Operation::SearchSuggest { .. } => "search",
        Operation::CreateTable(_)
        | Operation::CreateIndex { .. }
        | Operation::CreateJsonIndex { .. }
        | Operation::CreateSearchIndex { .. }
        | Operation::ReplaceSearchIndex { .. }
        | Operation::UpdateSearchSettings { .. }
        | Operation::DropIndex { .. }
        | Operation::RebuildIndexes { .. }
        | Operation::PreviewMigration(_)
        | Operation::ApplyMigration(_) => "schema",
        Operation::Login { .. }
        | Operation::RoleChange(_)
        | Operation::EffectiveAccess { .. }
        | Operation::CheckPolicy { .. }
        | Operation::Grant { .. } => "access",
        Operation::CompileExpression { .. }
        | Operation::RegisterRoutine(_)
        | Operation::RegisterTrigger(_)
        | Operation::DropRoutine { .. }
        | Operation::DropTrigger { .. }
        | Operation::Call { .. } => "logic",
        Operation::Begin
        | Operation::Savepoint
        | Operation::RollbackTo { .. }
        | Operation::Commit
        | Operation::Rollback
        | Operation::Cancel
        | Operation::Outcome { .. }
        | Operation::DatabaseOutcome { .. } => "transactions",
        Operation::AtomicBatch { .. } => "batch",
        Operation::CopyBegin { .. } | Operation::CopyNext { .. } | Operation::CopyCancel { .. } => {
            "copy"
        }
        Operation::Telemetry | Operation::Metrics | Operation::Status => "monitoring",
        Operation::Checkpoint | Operation::Backup { .. } | Operation::RotateKey { .. } => {
            "maintenance"
        }
    }
}

fn record_operation(core: &Core, operation: &Operation, failed: bool, elapsed: Duration) {
    if let Ok(mut operations) = core.operations.lock() {
        let usage = operations
            .entry(operation_family(operation).into())
            .or_default();
        usage.requests = usage.requests.saturating_add(1);
        usage.errors = usage.errors.saturating_add(u64::from(failed));
        usage.elapsed_micros = usage
            .elapsed_micros
            .saturating_add(elapsed.as_micros().min(u128::from(u64::MAX)) as u64);
    }
}

fn metrics(core: &Core) -> BTreeMap<String, u64> {
    BTreeMap::from([
        (
            "active_connections".into(),
            core.active.load(Ordering::Relaxed) as u64,
        ),
        (
            "shed_requests".into(),
            core.shed_requests.load(Ordering::Relaxed),
        ),
        (
            "refused_logins".into(),
            core.users
                .as_ref()
                .map_or(0, |door| door.refused_logins.load(Ordering::Relaxed)),
        ),
        (
            "active_transactions".into(),
            core.cancellations
                .lock()
                .map_or(0, |entries| entries.len() as u64),
        ),
        (
            "inflight_frame_bytes".into(),
            core.inflight_bytes.load(Ordering::Relaxed) as u64,
        ),
        ("requests".into(), core.requests.load(Ordering::Relaxed)),
        (
            "request_errors".into(),
            core.request_errors.load(Ordering::Relaxed),
        ),
        (
            "authorization_denials".into(),
            core.authorization_denials.load(Ordering::Relaxed),
        ),
        (
            "connection_errors".into(),
            core.connection_errors.load(Ordering::Relaxed),
        ),
        (
            "rejected_connections".into(),
            core.rejected_connections.load(Ordering::Relaxed),
        ),
        (
            "request_micros_total".into(),
            core.request_micros.load(Ordering::Relaxed),
        ),
    ])
}

fn require_admin(state: &ConnectionState, id: Option<u64>) -> db_core::Result<()> {
    require_no_transaction(id)?;
    state.database.begin(&state.session)?.capabilities()?;
    if state.identity.admin {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}

fn child_path(root: &Path, name: &str) -> db_core::Result<PathBuf> {
    if name.is_empty()
        || name.len() > 128
        || name == "."
        || name == ".."
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err(Error::Validation(
            "expected a simple destination name".into(),
        ));
    }
    Ok(root.join(name))
}

pub fn read_database_key(path: &Path) -> io::Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() != 32 {
        return Err(configuration("key file must be a regular 32-byte file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(configuration(
                "key file must have private permissions (0600)",
            ));
        }
    }
    fs::read(path)?
        .try_into()
        .map_err(|_| configuration("invalid database key length"))
}

pub fn fingerprint(certificate_der: &[u8]) -> String {
    Sha256::digest(certificate_der)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn validate_identities(identities: &BTreeMap<String, Identity>) -> io::Result<()> {
    if identities.is_empty() {
        return Err(configuration(
            "at least one certificate identity is required",
        ));
    }
    for (fingerprint, identity) in identities {
        if fingerprint.len() != 64
            || !fingerprint
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || identity.principal.is_empty()
            || identity.principal.len() > 256
            || identity.tenant.is_empty()
            || identity.tenant.len() > 256
        {
            return Err(configuration("invalid identity mapping"));
        }
    }
    Ok(())
}

fn certificates(path: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(path)
        .map_err(io::Error::other)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(io::Error::other)
}
fn configuration(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct BoundedCount(usize);
impl Write for BoundedCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .filter(|n| *n <= wire::MAX_FRAME)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame byte limit"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FrameReservation {
    core: Arc<Core>,
    bytes: usize,
}
impl Drop for FrameReservation {
    fn drop(&mut self) {
        self.core
            .inflight_bytes
            .fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

fn reserve_frame(core: &Arc<Core>, bytes: usize) -> io::Result<FrameReservation> {
    core.inflight_bytes
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |current| {
            current
                .checked_add(bytes)
                .filter(|total| *total <= core.max_inflight_bytes)
        })
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "in-flight frame byte limit"))?;
    Ok(FrameReservation {
        core: core.clone(),
        bytes,
    })
}

async fn read_request(
    core: &Arc<Core>,
    reader: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> io::Result<(Request, FrameReservation)> {
    let mut header = [0; 4];
    reader.read_exact(&mut header).await?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request frame limit",
        ));
    }
    let reservation = reserve_frame(core, length)?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(length)
        .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "request frame allocation"))?;
    payload.resize(length, 0);
    reader.read_exact(&mut payload).await?;
    let request = db_core::wire::decode_payload(&payload)?;
    Ok((request, reservation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_run_in_place_only_on_a_multi_thread_runtime_and_never_past_the_limit() {
        assert!(InPlace::claim().is_none(), "outside any runtime");
        let single = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        assert!(single.block_on(async { InPlace::claim().is_none() }));
        let limit = in_place_limit();
        let multi = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        multi.block_on(async {
            // Other tests' servers may hold claims of their own; the bound is process-wide.
            let held: Vec<_> = std::iter::from_fn(InPlace::claim).take(limit + 8).collect();
            assert!(held.len() <= limit);
            assert!(IN_PLACE.load(Ordering::Acquire) <= limit);
            assert!(InPlace::claim().is_none());
            drop(held);
            // Work runs, and a panic comes back as an error with the claim released.
            let claim = std::iter::repeat_with(InPlace::claim)
                .take(10_000)
                .flatten()
                .next()
                .expect("a claim once others finish");
            assert_eq!(claim.run(|| 7).unwrap(), 7);
            let claim = std::iter::repeat_with(InPlace::claim)
                .take(10_000)
                .flatten()
                .next()
                .expect("a claim once others finish");
            assert!(claim.run(|| -> u8 { panic!("request panicked") }).is_err());
            assert!(IN_PLACE.load(Ordering::Acquire) <= limit);
        });
    }
    use db_core::{
        AccessPolicy, Column, DataType, PolicyCheck, Role, RoleChange, Row, SchemaMigration,
        SearchIndex, StoragePolicy, Table,
    };
    use std::collections::BTreeSet;

    fn management_fixture() -> (tempfile::TempDir, Database, Session) {
        let directory = tempfile::tempdir().unwrap();
        let database = Database::open(directory.path(), [23; 32]).unwrap();
        let session = database.admin_session("team");
        let mut tx = database.begin(&session).unwrap();
        tx.create_table(Table::new(
            "records",
            ["id", "title", "secret"]
                .into_iter()
                .map(|name| Column {
                    name: name.into(),
                    data_type: if name == "id" {
                        DataType::Int
                    } else {
                        DataType::Text
                    },
                    nullable: false,
                })
                .collect(),
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
        tx.insert(
            "records",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("title".into(), Value::Text("before".into())),
                ("secret".into(), Value::Text("protected".into())),
            ]),
        )
        .unwrap();
        tx.grant(
            "editor",
            "team",
            "records",
            AccessPolicy {
                read: true,
                write: true,
                constraint_probe: true,
                denied_fields: BTreeSet::from(["secret".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        tx.create_search_index("records", SearchIndex::new("text", [("title".into(), 1.0)]))
            .unwrap();
        tx.commit("fixture").unwrap();
        (directory, database, session)
    }

    #[test]
    fn management_dispatch_denies_nonadministrators_before_inspection_or_compilation() {
        let (_directory, database, _) = management_fixture();
        let session = database.session("editor", "team");
        let migration = SchemaMigration {
            catalog_epoch: 0,
            security_epoch: 0,
            changes: vec![],
            cascade: false,
        };
        for operation in [
            Operation::AdminCatalog,
            Operation::CompileExpression {
                source: "value + 1".into(),
                columns: vec!["value".into()],
            },
            Operation::RoleChange(RoleChange::Save(Role::default())),
            Operation::EffectiveAccess {
                principal: "other".into(),
                tenant: "other".into(),
                resource: "records".into(),
            },
            Operation::CheckPolicy {
                check: PolicyCheck {
                    principal: "other".into(),
                    tenant: "other".into(),
                    resource: "records".into(),
                    write: false,
                    old: None,
                    new: None,
                },
            },
            Operation::PreviewMigration(migration.clone()),
            Operation::ApplyMigration(migration),
        ] {
            let mut tx = database.begin(&session).unwrap();
            assert!(
                matches!(execute(&mut tx, &operation), Err(Error::Denied)),
                "{operation:?}"
            );
        }
        let mut tx = database.begin(&session).unwrap();
        assert!(
            matches!(execute(&mut tx, &Operation::Capabilities), Ok(Output::Capabilities(value)) if !value.admin)
        );
    }

    #[test]
    fn partial_patch_preserves_restricted_fields_and_batch_failure_rolls_back() {
        let (_directory, database, admin) = management_fixture();
        let session = database.session("editor", "team");
        let patch = |value: &str| Operation::Patch {
            table: "records".into(),
            key: vec![Value::Int(1)],
            changes: Row::from([("title".into(), Value::Text(value.into()))]),
        };
        let mut tx = database.begin(&session).unwrap();
        execute(&mut tx, &patch("updated")).unwrap();
        tx.commit("partial").unwrap();
        let mut tx = database.begin(&session).unwrap();
        let invalid = Operation::Patch {
            table: "records".into(),
            key: vec![Value::Int(1)],
            changes: Row::from([("secret".into(), Value::Text("forbidden".into()))]),
        };
        assert!(matches!(
            execute(
                &mut tx,
                &Operation::AtomicBatch {
                    operations: vec![patch("rolled back"), invalid]
                }
            ),
            Err(Error::Denied)
        ));
        tx.rollback().unwrap();
        let mut tx = database.begin(&admin).unwrap();
        let row = tx
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .values();
        assert_eq!(row["title"], Value::Text("updated".into()));
        assert_eq!(row["secret"], Value::Text("protected".into()));
    }

    #[test]
    fn replacing_search_index_is_atomic_when_validation_fails() {
        let (_directory, database, admin) = management_fixture();
        let mut tx = database.begin(&admin).unwrap();
        let previous = tx.table("records").unwrap().search;
        assert!(
            execute(
                &mut tx,
                &Operation::ReplaceSearchIndex {
                    table: "records".into(),
                    index: SearchIndex::new("text", [("missing".into(), 2.0)])
                }
            )
            .is_err()
        );
        assert_eq!(tx.table("records").unwrap().search, previous);
        tx.rollback().unwrap();
        let mut tx = database.begin(&admin).unwrap();
        execute(
            &mut tx,
            &Operation::ReplaceSearchIndex {
                table: "records".into(),
                index: SearchIndex::new("text", [("title".into(), 2.0)]),
            },
        )
        .unwrap();
        assert_eq!(tx.table("records").unwrap().search[0].fields["title"], 2.0);
    }

    #[test]
    fn operation_family_contains_no_request_contents() {
        assert_eq!(
            operation_family(&Operation::Sql {
                query: "sensitive query".into(),
                params: vec![Value::Text("sensitive value".into())]
            }),
            "sql"
        );
        assert_eq!(
            operation_family(&Operation::GraphExplore {
                table: "sensitive table".into(),
                start: vec![],
                hops: 1,
                inbound: false
            }),
            "graph"
        );
        assert_eq!(operation_family(&Operation::Telemetry), "monitoring");
        assert_eq!(
            operation_family(&Operation::PatchJson {
                table: "sensitive table".into(),
                key: vec![],
                field: "private".into(),
                path: "private".into(),
                replacement: None
            }),
            "json"
        );
    }
    #[test]
    fn destinations_cannot_escape_configured_root() {
        for name in ["", "..", "/tmp/backup", "../escape", "a/b", "a\\b"] {
            assert!(child_path(Path::new("/safe"), name).is_err());
        }
        assert_eq!(
            child_path(Path::new("/safe"), "snapshot-1").unwrap(),
            Path::new("/safe/snapshot-1")
        );
    }
}
