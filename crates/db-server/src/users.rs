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
/// Addresses tracked one by one, and wider networks tracked for addresses that do not fit.
const SOURCES: usize = 4096;
/// Login attempts per `WINDOW` from one wider network (IPv4 /16, IPv6 /32) whose addresses
/// no longer fit in the address table. Shared by everyone there, so larger than `ATTEMPTS`.
const SHARED_ATTEMPTS: u32 = ATTEMPTS * 16;
/// Nobody is known yet when the login is read, so it may hold only a small buffer.
const LOGIN_BYTES: usize = 4096;

/// When a window started, and the attempts counted in it.
type Count = (Instant, u32);

/// Login attempts by where they come from, in bounded memory. A full table never evicts a
/// live entry, since that would hand its owner fresh attempts. An address that does not fit
/// is counted with its wider network instead, so filling the table from a few networks
/// cannot lock out everyone else. Only when the network table is full too do the rest share
/// one count: that takes `SOURCES` distinct IPv4 /16 or IPv6 /32 networks at once.
struct SourceLimiter {
    addresses: BTreeMap<IpAddr, Count>,
    networks: BTreeMap<IpAddr, Count>,
    rest: Count,
}

impl SourceLimiter {
    fn new(now: Instant) -> Self {
        Self {
            addresses: BTreeMap::new(),
            networks: BTreeMap::new(),
            rest: (now, 0),
        }
    }

    fn allow(&mut self, peer: IpAddr, now: Instant) -> bool {
        // An IPv4 address carried inside IPv6 is that IPv4 address. An IPv6 /64 is one
        // address: its holder has all of it.
        let (address, network) = match peer.to_canonical() {
            IpAddr::V4(v4) => {
                let bits = u32::from(v4);
                (IpAddr::V4(v4), IpAddr::V4((bits & 0xffff_0000).into()))
            }
            IpAddr::V6(v6) => {
                let bits = u128::from(v6);
                (
                    IpAddr::V6((bits & (u128::MAX << 64)).into()),
                    IpAddr::V6((bits & (u128::MAX << 96)).into()),
                )
            }
        };
        if let Some(seen) = slot(&mut self.addresses, address, now) {
            return spend(seen, now, ATTEMPTS);
        }
        if let Some(seen) = slot(&mut self.networks, network, now) {
            return spend(seen, now, SHARED_ATTEMPTS);
        }
        spend(&mut self.rest, now, SHARED_ATTEMPTS)
    }
}

/// The count for `key`, making room only by dropping entries whose window has passed.
fn slot(table: &mut BTreeMap<IpAddr, Count>, key: IpAddr, now: Instant) -> Option<&mut Count> {
    if table.len() >= SOURCES && !table.contains_key(&key) {
        table.retain(|_, (at, _)| now.duration_since(*at) < WINDOW);
        if table.len() >= SOURCES {
            return None;
        }
    }
    Some(table.entry(key).or_insert((now, 0)))
}

fn spend(seen: &mut Count, now: Instant, limit: u32) -> bool {
    if now.duration_since(seen.0) >= WINDOW {
        *seen = (now, 0);
    }
    seen.1 = seen.1.saturating_add(1);
    seen.1 <= limit
}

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
    sources: Mutex<SourceLimiter>,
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
                sources: Mutex::new(SourceLimiter::new(Instant::now())),
                refused_logins: AtomicU64::new(0),
            },
            listener,
        ))
    }

    /// Counts the attempt against where it came from. This refusal says nothing about a name.
    fn source_allowed(&self, peer: IpAddr) -> bool {
        self.sources
            .lock()
            .is_ok_and(|mut sources| sources.allow(peer, Instant::now()))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn v6(bits: u128) -> IpAddr {
        IpAddr::V6(Ipv6Addr::from(bits))
    }

    #[test]
    fn one_address_is_limited_until_its_window_passes() {
        let now = Instant::now();
        let mut limiter = SourceLimiter::new(now);
        let peer = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
        for _ in 0..ATTEMPTS {
            assert!(limiter.allow(peer, now));
        }
        assert!(!limiter.allow(peer, now));
        // The same address carried inside IPv6 is the same source.
        assert!(!limiter.allow(
            IpAddr::V6(Ipv4Addr::new(192, 0, 2, 7).to_ipv6_mapped()),
            now
        ));
        assert!(limiter.allow(peer, now + WINDOW));
    }

    #[test]
    fn filling_the_table_from_one_network_does_not_lock_out_others() {
        let now = Instant::now();
        let mut limiter = SourceLimiter::new(now);
        // One holder of 2001:db8:1::/48 fills every address slot with a distinct /64.
        let attacker = 0x2001_0db8_0001_u128 << 80;
        for n in 0..SOURCES as u128 {
            assert!(limiter.allow(v6(attacker | (n << 64)), now));
        }
        // Its next /64s share one count for its /32, which runs out.
        let mut fresh = (SOURCES as u128..).map(|n| v6(attacker | (n << 64)));
        for _ in 0..SHARED_ATTEMPTS {
            assert!(limiter.allow(fresh.next().unwrap(), now));
        }
        assert!(!limiter.allow(fresh.next().unwrap(), now));
        // A tracked address keeps its count: being crowded out gave it no fresh attempts.
        let tracked = v6(attacker | (5 << 64));
        for _ in 1..ATTEMPTS {
            assert!(limiter.allow(tracked, now));
        }
        assert!(!limiter.allow(tracked, now));
        // Someone in another network still logs in, at an IPv6 and an IPv4 address.
        let other = v6(0x2001_0db9_u128 << 96 | 1);
        let office = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 4));
        for _ in 0..ATTEMPTS {
            assert!(limiter.allow(other, now));
            assert!(limiter.allow(office, now));
        }
        // After the window everything tracked can be replaced, so slots free up again.
        assert!(limiter.allow(fresh.next().unwrap(), now + WINDOW));
    }

    #[test]
    fn only_a_full_network_table_falls_back_to_one_shared_count() {
        let now = Instant::now();
        let mut limiter = SourceLimiter::new(now);
        for n in 0..SOURCES as u32 {
            assert!(limiter.allow(IpAddr::V4(Ipv4Addr::from(n)), now));
        }
        // Each of these is in a distinct /16, filling the network table.
        for n in 0..SOURCES as u32 {
            assert!(limiter.allow(IpAddr::V4(Ipv4Addr::from((n + 1) << 16)), now));
        }
        let mut rest = (0..).map(|n: u32| IpAddr::V4(Ipv4Addr::from(0xf000_0000 | n)));
        for _ in 0..SHARED_ATTEMPTS {
            assert!(limiter.allow(rest.next().unwrap(), now));
        }
        assert!(!limiter.allow(rest.next().unwrap(), now));
    }
}
