//! User access: a second listener where a person proves who they are with a password, and
//! optionally a device certificate, before any other request is accepted.
//!
//! The password travels only inside TLS, after the client has verified the server certificate.
//! Users are host configuration: no request can create or change one.
use super::*;
use std::net::IpAddr;

fn connections_default() -> usize {
    16
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub tenant: String,
    /// From `password::hash`. The password itself is never stored.
    pub password_hash: String,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserProof {
    /// Anyone who can reach the listener may attempt a login.
    Password,
    /// The device must also present a certificate signed by the client CA.
    CertificateAndPassword,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserAccess {
    pub listen: String,
    pub require: UserProof,
    /// Counted apart from application connections, so logins cannot crowd them out.
    #[serde(default = "connections_default")]
    pub max_connections: usize,
    /// By user name, which becomes the session's principal.
    pub users: BTreeMap<String, User>,
}

// ponytail: fixed limits; make them settings when an operator needs other values.
/// Consecutive failed logins for one user before the name is refused for `WINDOW`.
const FAILURES: u32 = 5;
/// Login attempts from one address per `WINDOW`.
const ATTEMPTS: u32 = 10;
const WINDOW: Duration = Duration::from_secs(60);
/// Password verifications at once; each is slow and memory-hard by design.
const VERIFICATIONS: usize = 4;
const SOURCES: usize = 4096;
/// Nobody is known yet when the login is read, so it may hold only a small buffer.
const LOGIN_BYTES: usize = 4096;

/// When a window started, and the attempts counted in it.
type Count = (Instant, u32);

pub(crate) struct Door {
    tls: Arc<TlsConfig>,
    certificate: bool,
    pub(crate) users: RwLock<BTreeMap<String, User>>,
    pub(crate) active: AtomicUsize,
    pub(crate) max_connections: usize,
    verifying: AtomicUsize,
    /// Verified for an unknown name, so a missing user costs the same time as a wrong password.
    dummy: String,
    failures: Mutex<BTreeMap<String, (Instant, u32)>>,
    /// Attempts by address, and one shared count for addresses that do not fit.
    sources: Mutex<(BTreeMap<IpAddr, Count>, Count)>,
    pub(crate) refused_logins: AtomicU64,
}

pub(crate) fn validate(
    users: &BTreeMap<String, User>,
    identities: &BTreeMap<String, Identity>,
) -> io::Result<()> {
    for (name, user) in users {
        if !(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || user.tenant.is_empty()
            || user.tenant.len() > 256
            || !password::well_formed(&user.password_hash)
        {
            return Err(configuration("invalid user"));
        }
        // A person and a service never share an identity: grants and receipts stay apart.
        if identities
            .values()
            .any(|identity| identity.principal == *name && identity.tenant == user.tenant)
        {
            return Err(configuration(
                "a user and a certificate identity share a name",
            ));
        }
    }
    Ok(())
}

impl Door {
    pub(crate) fn open(
        access: &UserAccess,
        identities: &BTreeMap<String, Identity>,
        verifier: Arc<dyn ClientCertVerifier>,
        certificate: &Path,
        key: &Path,
    ) -> io::Result<(Self, TcpListener)> {
        if !(1..=4096).contains(&access.max_connections) {
            return Err(configuration("invalid user access connection limit"));
        }
        validate(&access.users, identities)?;
        let builder =
            TlsConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| configuration("TLS protocol versions"))?;
        let required = access.require == UserProof::CertificateAndPassword;
        let builder = if required {
            builder.with_client_cert_verifier(verifier)
        } else {
            builder.with_no_client_auth()
        };
        let key = PrivateKeyDer::from_pem_file(key)
            .map_err(|_| configuration("invalid or missing server TLS key"))?;
        let tls = builder
            .with_single_cert(certificates(certificate)?, key)
            .map_err(|_| configuration("invalid server TLS certificate or key"))?;
        let mut unguessable = [0; 32];
        getrandom::getrandom(&mut unguessable)
            .map_err(|_| configuration("OS entropy unavailable"))?;
        let unguessable: String = unguessable.iter().map(|b| format!("{b:02x}")).collect();
        let listener = TcpListener::bind(&access.listen)?;
        listener.set_nonblocking(true)?;
        Ok((
            Self {
                tls: Arc::new(tls),
                certificate: required,
                users: RwLock::new(access.users.clone()),
                active: AtomicUsize::new(0),
                max_connections: access.max_connections,
                verifying: AtomicUsize::new(0),
                dummy: password::hash(&unguessable).map_err(io::Error::other)?,
                failures: Mutex::new(BTreeMap::new()),
                sources: Mutex::new((BTreeMap::new(), (Instant::now(), 0))),
                refused_logins: AtomicU64::new(0),
            },
            listener,
        ))
    }

    /// Counts the attempt against where it came from. This refusal says nothing about a name.
    fn source_allowed(&self, peer: IpAddr) -> bool {
        // An IPv4 address carried inside IPv6 is that IPv4 address. A real IPv6 network is
        // one source: its holder has all of its addresses.
        let peer = match peer.to_canonical() {
            IpAddr::V6(address) => IpAddr::V6((u128::from(address) & !u128::from(u64::MAX)).into()),
            address => address,
        };
        let now = Instant::now();
        let Ok(mut guard) = self.sources.lock() else {
            return false;
        };
        let (sources, overflow) = &mut *guard;
        if sources.len() >= SOURCES && !sources.contains_key(&peer) {
            sources.retain(|_, (at, _)| now.duration_since(*at) < WINDOW);
        }
        // Still full of live entries: none is evicted, since that would hand its owner fresh
        // attempts. Sources that do not fit share one allowance instead.
        let seen = if sources.len() >= SOURCES && !sources.contains_key(&peer) {
            overflow
        } else {
            sources.entry(peer).or_insert((now, 0))
        };
        if now.duration_since(seen.0) >= WINDOW {
            *seen = (now, 0);
        }
        seen.1 += 1;
        seen.1 <= ATTEMPTS
    }

    /// Counts an attempt on an existing user before its password is checked, so attempts made
    /// at the same moment cannot all slip under the limit. False when the name is locked.
    /// Only existing users are tracked, so the record is bounded by the user list.
    fn reserve(&self, username: &str) -> bool {
        let now = Instant::now();
        self.failures.lock().is_ok_and(|mut failures| {
            let failure = failures.entry(username.into()).or_insert((now, 0));
            if now.duration_since(failure.0) >= WINDOW {
                *failure = (now, 0);
            }
            if failure.1 >= FAILURES {
                return false;
            }
            *failure = (now, failure.1 + 1);
            true
        })
    }

    fn succeeded(&self, username: &str) {
        if let Ok(mut failures) = self.failures.lock() {
            failures.remove(username);
        }
    }
}

pub(crate) async fn connection(
    core: Arc<Core>,
    socket: tokio::net::TcpStream,
    peer: IpAddr,
    stopped: watch::Receiver<bool>,
) -> io::Result<()> {
    let Some(door) = core.users.as_ref() else {
        return Ok(());
    };
    socket.set_nodelay(true)?;
    let limit = core.timeout;
    let late = |_| io::Error::from(io::ErrorKind::TimedOut);
    // A failed handshake here is not audited: without a required certificate anyone can cause
    // one, and each audit record is a disk sync.
    let handshake = tokio_rustls::TlsAcceptor::from(door.tls.clone()).accept(socket);
    let mut stream = tokio::time::timeout(limit, handshake)
        .await
        .map_err(late)??;
    let chain = stream.get_ref().1.peer_certificates().map(<[_]>::to_vec);
    // Nothing but a login is read before the user is known.
    let (request, input) =
        tokio::time::timeout(limit, read_request(&core, &mut stream, LOGIN_BYTES))
            .await
            .map_err(late)??;
    let request_id = request.request_id.clone();
    let checking = core.clone();
    let admitted = blocking(move || login(&checking, chain, peer, &request)).await?;
    let (result, admitted) = match admitted {
        Ok(admitted) => (Ok(Output::Ok), Some(admitted)),
        Err(error) => (Err(error), None),
    };
    let mut frame = Vec::new();
    wire::write_frame(
        &mut frame,
        &Response {
            version: wire::VERSION,
            request_id,
            result,
        },
    )?;
    let reply = async {
        stream.write_all(&frame).await?;
        stream.flush().await
    };
    tokio::time::timeout(limit, reply).await.map_err(late)??;
    drop(input);
    let Some((state, gate)) = admitted else {
        let _ = stream.shutdown().await;
        return Ok(());
    };
    serve_connection(core, state, Arc::new(gate), stream, stopped).await
}

/// Every refusal is the same `Denied`: it does not say whether the name exists, the password
/// was wrong, the name is locked, or the source sent too many attempts. The first three also
/// cost the same: one password check and one audit record.
fn login(
    core: &Arc<Core>,
    chain: Option<Vec<CertificateDer<'static>>>,
    peer: IpAddr,
    request: &Request,
) -> db_core::Result<(ConnectionState, Gate)> {
    let door = core.users.as_ref().ok_or(Error::Denied)?;
    if request.version != wire::VERSION {
        return Err(Error::Unsupported("protocol version".into()));
    }
    let refused = || {
        door.refused_logins.fetch_add(1, Ordering::Relaxed);
        Error::Denied
    };
    let Operation::Login { username, password } = &request.operation else {
        return Err(refused());
    };
    if request.transaction.is_some()
        || request.request_id.is_empty()
        || request.request_id.len() > 256
    {
        return Err(refused());
    }
    let chain = match chain {
        _ if !door.certificate => None,
        Some(chain) if !chain.is_empty() => {
            // A certificate that already names a service proves a machine, not a person's device.
            let service = core
                .identities
                .read()
                .map_err(|_| Error::StorageUnavailable)?
                .contains_key(&fingerprint(chain[0].as_ref()));
            if service {
                return Err(refused());
            }
            Some(chain)
        }
        _ => return Err(refused()),
    };
    if !door.source_allowed(peer) {
        return Err(refused());
    }
    if door
        .verifying
        .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
            (n < VERIFICATIONS).then_some(n + 1)
        })
        .is_err()
    {
        return Err(refused());
    }
    let record = door
        .users
        .read()
        .ok()
        .and_then(|users| users.get(username).cloned());
    // A locked name is checked against the dummy and recorded like any wrong password, so it
    // costs and looks the same as a name that does not exist.
    let open = record.is_some() && door.reserve(username);
    let stored = record
        .as_ref()
        .filter(|_| open)
        .map_or(&door.dummy, |user| &user.password_hash);
    let valid = password::verify(stored, password.expose())
        && open
        && record.as_ref().is_some_and(|user| !user.disabled);
    door.verifying.fetch_sub(1, Ordering::AcqRel);
    // An unknown name is the caller's text, so it is not written into the audit record.
    let (principal, tenant) = record.as_ref().map_or(("@user-access", "@system"), |user| {
        (username.as_str(), user.tenant.as_str())
    });
    // A login that cannot be recorded is not admitted.
    core.database.record_event(
        &core.database.administrative_session(principal, tenant),
        "login",
        valid,
    )?;
    let Some(record) = record.filter(|_| valid) else {
        return Err(Error::Denied);
    };
    door.succeeded(username);
    let identity = Identity {
        principal: username.clone(),
        tenant: record.tenant.clone(),
        admin: record.admin,
    };
    let (checking, name, cache) = (core.clone(), username.clone(), Mutex::new(None));
    // Checked on every request: disabling a user or changing the record ends the session.
    let revalidator: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        checking.users.as_ref().is_some_and(|door| {
            door.users
                .read()
                .is_ok_and(|users| users.get(&name) == Some(&record))
        }) && chain
            .as_ref()
            .is_none_or(|chain| chain_valid(&checking, chain, &cache))
    });
    let session = database_session(&core.database, &identity, revalidator.clone());
    let gate = Gate {
        revalidator: revalidator.clone(),
        identity: identity.clone(),
    };
    let state = ConnectionState {
        database: core.database.clone(),
        core: core.clone(),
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
