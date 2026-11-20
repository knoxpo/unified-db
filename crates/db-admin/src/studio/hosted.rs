//! Hosted Studio control plane. Replies never contain password hashes or uploaded PEM.
use super::{Result, profiles};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use fs2::FileExt;
use rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::TempDir;

const MAX_BYTES: usize = 1024 * 1024;
const MAX_USERS: usize = 128;
const MAX_SESSIONS: usize = 32;
const IDLE: u64 = 30 * 60;
const ABSOLUTE: u64 = 8 * 60 * 60;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct User {
    id: String,
    username: String,
    hash: String,
    admin: bool,
    disabled: bool,
    must_change: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Accounts {
    version: u16,
    users: Vec<User>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    ca_cert: String,
    client_cert: String,
    client_key: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    profile: profiles::Profile,
    credentials: Credentials,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Connections {
    revision: u64,
    connections: Vec<Saved>,
}
struct Session {
    user: String,
    csrf: String,
    created: u64,
    used: u64,
    runtime: TempDir,
    revision: Option<u64>,
}
struct Host {
    root: PathBuf,
    runtime: PathBuf,
    key: [u8; 32],
    accounts: Accounts,
    sessions: HashMap<String, Session>,
    failures: HashMap<String, (u64, u32)>,
    dummy: String,
    failed: bool,
    _lock: File,
}

fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::getrandom(&mut bytes).map_err(|_| "OS entropy unavailable")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn private_dir(path: &Path) -> Result<()> {
    if path.exists() && !fs::symlink_metadata(path)?.is_dir() {
        return Err("Studio directories must not be symlinks".into());
    }
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
fn read(path: &Path) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("Studio files must be regular files".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err("Studio file exceeds 1 MiB".into());
    }
    Ok(bytes)
}
fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_sync(path, bytes, |parent| File::open(parent)?.sync_all())
}
fn atomic_sync(
    path: &Path,
    bytes: &[u8],
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    if bytes.len() > MAX_BYTES {
        return Err("Studio metadata exceeds 1 MiB".into());
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && !meta.is_file()
    {
        return Err("Studio metadata must be a regular file".into());
    }
    let parent = path.parent().ok_or("Studio metadata needs a parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    sync(parent)
        .map_err(|_| "Studio persistence outcome unknown; restart and inspect before retrying")?;
    Ok(())
}
fn password_hash(password: &str) -> Result<String> {
    if !(12..=256).contains(&password.len()) {
        return Err("Passwords must contain 12..256 bytes".into());
    }
    let mut salt = [0; 16];
    getrandom::getrandom(&mut salt).map_err(|_| "OS entropy unavailable")?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| "Password salt failed")?;
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| "Password hashing failed")?
        .to_string())
}
fn verify(hash: &str, password: &str) -> bool {
    password.len() <= 256
        && PasswordHash::new(hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
}
fn username(text: &str) -> Result<String> {
    if !(1..=64).contains(&text.len())
        || !text
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(
            "Username needs 1..64 ASCII letters, digits, dots, underscores or hyphens".into(),
        );
    }
    Ok(text.to_ascii_lowercase())
}
fn user_json(user: &User) -> Json {
    json!({"id":user.id,"username":user.username,"admin":user.admin,"disabled":user.disabled,"must_change":user.must_change})
}
fn field<'a>(value: &'a Json, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("Missing {key}").into())
}
fn control_call(envelope: &Json) -> Result<Json> {
    let Some(raw) = envelope.get("raw").and_then(Json::as_str) else {
        return Ok(envelope.clone());
    };
    let mut call = db_core::parse_json(raw)?;
    let fields = call
        .as_object_mut()
        .ok_or("Studio request must be a JSON object")?;
    fields.remove("raw");
    for name in ["action", "token", "csrf", "id"] {
        fields.insert(
            name.into(),
            envelope.get(name).cloned().unwrap_or(Json::Null),
        );
    }
    Ok(call)
}
fn validate_credentials(credentials: &Credentials) -> Result<()> {
    for pem in [
        &credentials.ca_cert,
        &credentials.client_cert,
        &credentials.client_key,
    ] {
        if pem.is_empty() || pem.len() > 65536 {
            return Err("Each PEM upload must contain 1..65536 bytes".into());
        }
    }
    pem_envelope(&credentials.ca_cert, &["CERTIFICATE"])?;
    pem_envelope(&credentials.client_cert, &["CERTIFICATE"])?;
    if pem_envelope(
        &credentials.client_key,
        &["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"],
    )? != 1
    {
        return Err("Upload exactly one client private key".into());
    }
    let roots = CertificateDer::pem_slice_iter(credentials.ca_cert.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "Invalid CA PEM")?;
    let certs = CertificateDer::pem_slice_iter(credentials.client_cert.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "Invalid client certificate PEM")?;
    if roots.is_empty() || certs.is_empty() {
        return Err("CA and client certificates are required".into());
    }
    let mut store = RootCertStore::empty();
    for cert in roots {
        store.add(cert).map_err(|_| "Invalid CA certificate")?;
    }
    let key = PrivateKeyDer::from_pem_slice(credentials.client_key.as_bytes())
        .map_err(|_| "Invalid client private key PEM")?;
    let provider = rustls::crypto::ring::default_provider();
    let signing = provider
        .key_provider
        .load_private_key(key.clone_key())
        .map_err(|_| "Unsupported client private key")?;
    rustls::sign::CertifiedKey::new(certs.clone(), signing)
        .keys_match()
        .map_err(|_| "Client certificate/key mismatch")?;
    rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(store)
        .with_client_auth_cert(certs, key)
        .map_err(|_| "Invalid client TLS credentials")?;
    Ok(())
}

fn pem_envelope(text: &str, labels: &[&str]) -> Result<usize> {
    let mut inside = None;
    let mut count = 0;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(label) = inside {
            if line == format!("-----END {label}-----") {
                inside = None;
                count += 1;
            } else if !line
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
            {
                return Err("Unsupported PEM contents".into());
            }
        } else if let Some(label) = labels
            .iter()
            .find(|label| line == format!("-----BEGIN {label}-----"))
        {
            inside = Some(*label);
        } else {
            return Err("Upload only supported PEM blocks, without other text".into());
        }
    }
    if inside.is_some() || count == 0 {
        return Err("Incomplete PEM upload".into());
    }
    Ok(count)
}
impl Host {
    fn open(
        root: PathBuf,
        runtime: PathBuf,
        key: [u8; 32],
        bootstrap: Option<(&str, &str)>,
    ) -> Result<Self> {
        private_dir(&root)?;
        private_dir(&runtime)?;
        let lock_path = root.join(".host.lock");
        if let Ok(meta) = fs::symlink_metadata(&lock_path)
            && !meta.is_file()
        {
            return Err("Studio lock must be regular".into());
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(lock_path)?;
        lock.try_lock_exclusive()
            .map_err(|_| "Another hosted Studio owns this state volume")?;
        let accounts_path = root.join("accounts.json");
        let accounts = if accounts_path.exists() {
            serde_json::from_value(db_core::parse_json(std::str::from_utf8(&read(
                &accounts_path,
            )?)?)?)?
        } else {
            let (name, password) =
                bootstrap.ok_or("First start requires bootstrap administrator credentials")?;
            let accounts = Accounts {
                version: 1,
                users: vec![User {
                    id: random()?,
                    username: username(name)?,
                    hash: password_hash(password)?,
                    admin: true,
                    disabled: false,
                    must_change: false,
                }],
            };
            atomic(&accounts_path, &serde_json::to_vec(&accounts)?)?;
            accounts
        };
        if accounts.version != 1
            || accounts.users.is_empty()
            || accounts.users.len() > MAX_USERS
            || !accounts.users.iter().any(|u| u.admin && !u.disabled)
        {
            return Err("Unsupported or invalid Studio accounts".into());
        }
        let mut identities = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for user in &accounts.users {
            if user.id.len() != 64
                || !user.id.bytes().all(|b| b.is_ascii_hexdigit())
                || username(&user.username)? != user.username
                || !identities.insert(&user.id)
                || !names.insert(&user.username)
                || PasswordHash::new(&user.hash).is_err()
            {
                return Err("Invalid Studio account metadata".into());
            }
        }
        // No authentication sessions survive a process restart. Remove only our private scratch tree.
        let scratch = runtime.join("hosted-sessions");
        if scratch.exists() {
            if !fs::symlink_metadata(&scratch)?.is_dir() {
                return Err("Invalid Studio scratch directory".into());
            }
            fs::remove_dir_all(&scratch)?;
        }
        private_dir(&scratch)?;
        Ok(Self {
            root,
            runtime: scratch,
            key,
            accounts,
            sessions: HashMap::new(),
            failures: HashMap::new(),
            dummy: password_hash(&random()?)?,
            failed: false,
            _lock: lock,
        })
    }
    fn persist(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        if self.failed {
            return Err(
                "Studio writes stopped after ambiguous persistence; restart and inspect".into(),
            );
        }
        if bytes.len() > MAX_BYTES {
            return Err("Studio metadata exceeds 1 MiB; reduce the saved connection data".into());
        }
        if let Err(error) = atomic(path, bytes) {
            self.failed = true;
            self.sessions.clear();
            return Err(
                format!("Studio persistence outcome unknown; writes stopped: {error}").into(),
            );
        }
        Ok(())
    }
    fn expire(&mut self, now: u64) {
        self.sessions.retain(|_, s| {
            now.saturating_sub(s.used) < IDLE && now.saturating_sub(s.created) < ABSOLUTE
        });
        self.failures
            .retain(|_, (at, _)| now.saturating_sub(*at) < 600);
    }
    fn login(&mut self, call: &Json, now: u64) -> Result<Json> {
        let name = username(field(call, "username")?)?;
        let password = field(call, "password")?;
        let global = self.failures.get("").map_or(0, |(_, n)| *n);
        let failures = self.failures.get(&name).map_or(0, |(_, n)| *n);
        if global >= 100 || failures >= 10 {
            return Err("Login temporarily throttled; retry later".into());
        }
        let user = self.accounts.users.iter().find(|u| u.username == name);
        let valid = verify(user.map_or(&self.dummy, |u| &u.hash), password)
            && user.is_some_and(|u| !u.disabled);
        if !valid {
            for key in [String::new(), name] {
                if self.failures.len() < 1024 || self.failures.contains_key(&key) {
                    let failure = self.failures.entry(key).or_insert((now, 0));
                    failure.1 += 1;
                }
            }
            return Err("Invalid username or password".into());
        }
        if self.sessions.len() >= MAX_SESSIONS {
            return Err("Studio has reached its login session limit".into());
        }
        let user = user.unwrap().clone();
        self.failures.remove(&name);
        let token = random()?;
        let csrf = random()?;
        let runtime = tempfile::Builder::new()
            .prefix("login-")
            .tempdir_in(&self.runtime)?;
        self.sessions.insert(
            digest(&token),
            Session {
                user: user.id.clone(),
                csrf: csrf.clone(),
                created: now,
                used: now,
                runtime,
                revision: None,
            },
        );
        Ok(json!({"user":user_json(&user),"token":token,"csrf":csrf}))
    }
    fn authorized(&mut self, call: &Json, now: u64, csrf_required: bool) -> Result<(String, User)> {
        let scope = digest(field(call, "token")?);
        let session = self
            .sessions
            .get_mut(&scope)
            .ok_or("Authentication required")?;
        let user = self
            .accounts
            .users
            .iter()
            .find(|u| u.id == session.user && !u.disabled)
            .ok_or("Authentication required")?
            .clone();
        if csrf_required && call.get("csrf").and_then(Json::as_str) != Some(session.csrf.as_str()) {
            return Err("Invalid CSRF token".into());
        }
        if csrf_required {
            session.used = now;
        }
        Ok((scope, user))
    }
    fn revoke(&mut self, id: &str) {
        self.sessions.retain(|_, session| session.user != id);
    }
    fn load_connections(&self, id: &str) -> Result<Connections> {
        let path = self.root.join(format!("{id}.connections"));
        let bytes = match read(&path) {
            Ok(bytes) => bytes,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(Connections::default());
            }
            Err(error) => return Err(error),
        };
        if bytes.len() < 12 {
            return Err("Invalid encrypted connection store".into());
        }
        let decrypted = ChaCha20Poly1305::new((&self.key).into())
            .decrypt(
                Nonce::from_slice(&bytes[..12]),
                Payload {
                    msg: &bytes[12..],
                    aad: id.as_bytes(),
                },
            )
            .map_err(
                |_| "Studio connection store cannot be authenticated; check the encryption key",
            )?;
        let store: Connections =
            serde_json::from_value(db_core::parse_json(std::str::from_utf8(&decrypted)?)?)?;
        if store.connections.len() > 32 {
            return Err("Too many saved connections".into());
        }
        Ok(store)
    }
    fn save_connections(&mut self, id: &str, store: &Connections) -> Result<()> {
        let mut nonce = [0; 12];
        getrandom::getrandom(&mut nonce).map_err(|_| "OS entropy unavailable")?;
        let ciphertext = ChaCha20Poly1305::new((&self.key).into())
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: &serde_json::to_vec(store)?,
                    aad: id.as_bytes(),
                },
            )
            .map_err(|_| "Credential encryption failed")?;
        let mut bytes = nonce.to_vec();
        bytes.extend(ciphertext);
        self.persist(&self.root.join(format!("{id}.connections")), &bytes)?;
        for session in self.sessions.values_mut().filter(|s| s.user == id) {
            session.revision = None;
        }
        Ok(())
    }
    fn materialize(&mut self, scope: &str, user: &User) -> Result<PathBuf> {
        let store = self.load_connections(&user.id)?;
        let session = self
            .sessions
            .get_mut(scope)
            .ok_or("Authentication required")?;
        let base = session
            .runtime
            .path()
            .join(format!("revision-{}", store.revision));
        let client = base.join("client.json");
        if session.revision == Some(store.revision) {
            return Ok(client);
        }
        private_dir(&base)?;
        let mut profiles = Vec::new();
        for saved in &store.connections {
            let mut profile = saved.profile.clone();
            let credentials = base.join(&profile.id);
            private_dir(&credentials)?;
            for (name, pem) in [
                ("ca.pem", &saved.credentials.ca_cert),
                ("client.pem", &saved.credentials.client_cert),
                ("client.key", &saved.credentials.client_key),
            ] {
                atomic(&credentials.join(name), pem.as_bytes())?;
            }
            profile.config.ca_cert = credentials.join("ca.pem");
            profile.config.client_cert = credentials.join("client.pem");
            profile.config.client_key = credentials.join("client.key");
            profiles.push(profile);
        }
        if let Some(profile) = profiles.first() {
            atomic(&client, &serde_json::to_vec(&profile.config)?)?;
        }
        atomic(
            &base.join("studio-connections.json"),
            &serde_json::to_vec(
                &json!({"version":1,"revision":store.revision,"connections":profiles}),
            )?,
        )?;
        session.revision = Some(store.revision);
        Ok(client)
    }
    fn profiles(&mut self, scope: &str, user: &User, body: &Json) -> Result<Json> {
        let mut store = self.load_connections(&user.id)?;
        let action = field(body, "action")?;
        if action == "list" {
            return Ok(
                json!({"ok":true,"revision":store.revision,"connections":store.connections.iter().map(|s|&s.profile).collect::<Vec<_>>()}),
            );
        }
        if (action == "save" || action == "remove")
            && body.get("revision").and_then(Json::as_u64) != Some(store.revision)
        {
            return Err("Connection profiles changed; reload before saving".into());
        }
        if action == "remove" {
            let id = field(body, "id")?;
            let before = store.connections.len();
            store.connections.retain(|s| s.profile.id != id);
            if before == store.connections.len() {
                return Err("Connection profile not found".into());
            }
        } else if action == "save" || action == "test" {
            let mut profile: profiles::Profile =
                serde_json::from_value(body.get("profile").ok_or("Profile required")?.clone())?;
            profile.id = profile.id.to_ascii_lowercase();
            if profile.id == "default" {
                return Err("Hosted connections require a generated UUID".into());
            }
            // The hosted web API never accepts paths to host files.
            profile.config.ca_cert = "uploaded".into();
            profile.config.client_cert = "uploaded".into();
            profile.config.client_key = "uploaded".into();
            profiles::validate(&profile)?;
            if profile.config.timeout_ms > 30000 {
                return Err("Hosted connection timeout must not exceed 30000 ms".into());
            }
            let credentials = if let Some(upload) = body.get("credentials").filter(|v| !v.is_null())
            {
                serde_json::from_value::<Credentials>(upload.clone())?
            } else {
                store
                    .connections
                    .iter()
                    .find(|s| s.profile.id == profile.id)
                    .ok_or("Upload CA certificate, client certificate and client key")?
                    .credentials
                    .clone()
            };
            validate_credentials(&credentials)?;
            if action == "test" {
                let temp = tempfile::Builder::new()
                    .prefix("test-")
                    .tempdir_in(&self.runtime)?;
                for (name, pem) in [
                    ("ca.pem", &credentials.ca_cert),
                    ("client.pem", &credentials.client_cert),
                    ("client.key", &credentials.client_key),
                ] {
                    atomic(&temp.path().join(name), pem.as_bytes())?;
                }
                profile.config.ca_cert = temp.path().join("ca.pem");
                profile.config.client_cert = temp.path().join("client.pem");
                profile.config.client_key = temp.path().join("client.key");
                return profiles::hosted_test(
                    temp.path().join("client.json").as_path(),
                    profile,
                    body.get("discover_database")
                        .and_then(Json::as_str)
                        .map(String::from),
                );
            }
            store.connections.retain(|s| s.profile.id != profile.id);
            store.connections.push(Saved {
                profile,
                credentials,
            });
            if store.connections.len() > 32 {
                return Err("Studio supports at most 32 connections per user".into());
            }
        } else {
            return Err("Unsupported connection action".into());
        }
        store.revision = store
            .revision
            .checked_add(1)
            .ok_or("Connection revision exhausted")?;
        self.save_connections(&user.id, &store)?;
        let _ = scope;
        Ok(
            json!({"ok":true,"revision":store.revision,"connections":store.connections.iter().map(|s|&s.profile).collect::<Vec<_>>()}),
        )
    }
    fn handle(&mut self, call: &Json, now: u64) -> Result<Json> {
        self.expire(now);
        let action = field(call, "action")?;
        if action == "live" {
            return Ok(json!({"scopes": self.sessions.keys().collect::<Vec<_>>()}));
        }
        if self.failed {
            return Err("Studio stopped after ambiguous persistence; restart and inspect".into());
        }
        if action == "login" {
            return self.login(call, now);
        }
        let (scope, user) = self.authorized(call, now, action != "session")?;
        if action == "session" {
            return Ok(
                json!({"scope":scope,"user":user_json(&user),"csrf":self.sessions[&scope].csrf}),
            );
        }
        if action == "logout" {
            self.sessions.remove(&scope);
            return Ok(json!({"revoked_user":user.id}));
        }
        if action == "password" {
            if !verify(&user.hash, field(call, "current_password")?) {
                return Err("Current password is incorrect".into());
            }
            let hash = password_hash(field(call, "password")?)?;
            let mut accounts = Accounts {
                version: 1,
                users: self.accounts.users.clone(),
            };
            let changed = accounts.users.iter_mut().find(|u| u.id == user.id).unwrap();
            changed.hash = hash;
            changed.must_change = false;
            self.persist(
                &self.root.join("accounts.json"),
                &serde_json::to_vec(&accounts)?,
            )?;
            self.accounts = accounts;
            self.revoke(&user.id);
            return Ok(json!({"revoked_user":user.id}));
        }
        if user.must_change {
            return Err("Change your temporary password before continuing".into());
        }
        if action == "authorize" {
            return Ok(
                json!({"scope":scope,"user":user_json(&user),"client":self.materialize(&scope,&user)?}),
            );
        }
        if action == "materialize" {
            return Ok(json!({"client":self.materialize(&scope,&user)?}));
        }
        if action == "profiles" {
            let body = call.get("body").ok_or("Connection request required")?;
            let body = if let Some(raw) = body.as_str() {
                db_core::parse_json(raw)?
            } else {
                body.clone()
            };
            return self.profiles(&scope, &user, &body);
        }
        if !user.admin {
            return Err("Studio administrator required".into());
        }
        if action == "users" {
            return Ok(
                json!({"users":self.accounts.users.iter().map(user_json).collect::<Vec<_>>()}),
            );
        }
        let mut accounts = Accounts {
            version: 1,
            users: self.accounts.users.clone(),
        };
        let revoked = match action {
            "create_user" => {
                if accounts.users.len() >= MAX_USERS {
                    return Err("Studio account limit reached".into());
                }
                let name = username(field(call, "username")?)?;
                if accounts.users.iter().any(|u| u.username == name) {
                    return Err("Username already exists".into());
                }
                let created = User {
                    id: random()?,
                    username: name,
                    hash: password_hash(field(call, "password")?)?,
                    admin: match call.get("admin") {
                        None => false,
                        Some(value) => value.as_bool().ok_or("admin must be boolean")?,
                    },
                    disabled: false,
                    must_change: true,
                };
                accounts.users.push(created);
                None
            }
            "reset_user" | "disable_user" => {
                let id = field(call, "user_id")?;
                let target = accounts
                    .users
                    .iter_mut()
                    .find(|u| u.id == id)
                    .ok_or("User not found")?;
                if action == "reset_user" {
                    target.hash = password_hash(field(call, "password")?)?;
                    target.must_change = true;
                } else {
                    target.disabled = call
                        .get("disabled")
                        .and_then(Json::as_bool)
                        .ok_or("disabled must be boolean")?;
                }
                if !accounts.users.iter().any(|u| u.admin && !u.disabled) {
                    return Err("Cannot disable the last administrator".into());
                }
                Some(id.to_owned())
            }
            _ => return Err("Unsupported hosted Studio action".into()),
        };
        self.persist(
            &self.root.join("accounts.json"),
            &serde_json::to_vec(&accounts)?,
        )?;
        self.accounts = accounts;
        if let Some(id) = &revoked {
            self.revoke(id);
        }
        Ok(json!({"revoked_user":revoked}))
    }
}

pub fn launch(args: &[String]) -> Result<()> {
    if !args.is_empty() {
        return Err("Hosted Studio is configured through STUDIO_* environment variables".into());
    }
    let directory = std::env::var_os("UNIFIED_DB_STUDIO_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studio"));
    let mut command = Command::new("bun");
    command
        .arg("run")
        .arg("hosted.ts")
        .arg("--bridge")
        .arg(std::env::current_exe()?)
        .current_dir(directory);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().into())
    }
    #[cfg(not(unix))]
    {
        if command.status()?.success() {
            Ok(())
        } else {
            Err("Hosted Studio stopped".into())
        }
    }
}
pub fn serve() -> Result<()> {
    let root = PathBuf::from(
        std::env::var("STUDIO_STATE_DIR").unwrap_or_else(|_| "/var/lib/unified-db-studio".into()),
    );
    let runtime = PathBuf::from(
        std::env::var("STUDIO_RUNTIME_DIR").unwrap_or_else(|_| "/run/unified-db-studio".into()),
    );
    let key = db_server::read_database_key(Path::new(&std::env::var("STUDIO_KEY_FILE")?))?;
    let bootstrap = if root.join("accounts.json").exists() {
        None
    } else {
        let password = read(Path::new(&std::env::var("STUDIO_BOOTSTRAP_PASSWORD_FILE")?))?;
        Some((
            std::env::var("STUDIO_BOOTSTRAP_USERNAME")?,
            String::from_utf8(password)?
                .trim_end_matches(['\r', '\n'])
                .to_owned(),
        ))
    };
    let mut host = Host::open(
        root,
        runtime,
        key,
        bootstrap.as_ref().map(|(n, p)| (n.as_str(), p.as_str())),
    )?;
    println!("{{\"ready\":true}}");
    std::io::stdout().flush()?;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    loop {
        let mut bytes = Vec::new();
        let count = input
            .by_ref()
            .take((MAX_BYTES + 1) as u64)
            .read_until(b'\n', &mut bytes)?;
        if count == 0 {
            return Ok(());
        }
        if count > MAX_BYTES || bytes.last() != Some(&b'\n') {
            return Err("Invalid hosted control frame".into());
        }
        let value = db_core::parse_json(std::str::from_utf8(&bytes)?)?;
        let id = value
            .get("id")
            .and_then(Json::as_str)
            .ok_or("Control correlation ID required")?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let response = match control_call(&value).and_then(|call| host.handle(&call, now)) {
            Ok(result) => json!({"id":id,"ok":true,"result":result}),
            Err(error) => json!({"id":id,"ok":false,"error":error.to_string()}),
        };
        let bytes = super::encode_response(&response, MAX_BYTES)?;
        output.write_all(&bytes)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn host() -> (TempDir, Host) {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::open(
            dir.path().join("state"),
            dir.path().join("run"),
            [42; 32],
            Some(("admin", "correct password")),
        )
        .unwrap();
        (dir, host)
    }
    fn login(host: &mut Host, name: &str, password: &str, now: u64) -> Json {
        host.handle(
            &json!({"action":"login","username":name,"password":password}),
            now,
        )
        .unwrap()
    }
    fn call(session: &Json, action: &str) -> Json {
        json!({"action":action,"token":session["token"],"csrf":session["csrf"]})
    }
    #[test]
    fn accounts_are_durable_bootstrap_never_resets_and_sessions_expire() {
        let (dir, mut host) = host();
        let session = login(&mut host, "admin", "correct password", 10);
        assert!(host.handle(&call(&session, "session"), 10 + IDLE).is_err());
        let session = login(&mut host, "admin", "correct password", 20);
        host.sessions
            .get_mut(&digest(session["token"].as_str().unwrap()))
            .unwrap()
            .used = 20 + ABSOLUTE - 1;
        assert!(
            host.handle(&call(&session, "session"), 20 + ABSOLUTE)
                .is_err()
        );
        drop(host);
        let mut reopened = Host::open(
            dir.path().join("state"),
            dir.path().join("run"),
            [42; 32],
            Some(("other", "different password")),
        )
        .unwrap();
        assert!(reopened.handle(&call(&session, "session"), 30).is_err());
        assert!(
            reopened
                .handle(
                    &json!({"action":"login","username":"other","password":"different password"}),
                    30
                )
                .is_err()
        );
        login(&mut reopened, "admin", "correct password", 30);
    }
    #[test]
    fn csrf_last_admin_and_temporary_password_boundaries() {
        let (_dir, mut host) = host();
        let admin = login(&mut host, "admin", "correct password", 10);
        let mut request = call(&admin, "create_user");
        request["username"] = json!("alice");
        request["password"] = json!("temporary password");
        request["csrf"] = json!("wrong");
        assert!(host.handle(&request, 11).is_err());
        request["csrf"] = admin["csrf"].clone();
        host.handle(&request, 11).unwrap();
        let alice = login(&mut host, "alice", "temporary password", 12);
        assert!(host.handle(&call(&alice, "materialize"), 12).is_err());
        let mut change = call(&alice, "password");
        change["current_password"] = json!("temporary password");
        change["password"] = json!("permanent password");
        host.handle(&change, 13).unwrap();
        assert!(host.handle(&call(&alice, "session"), 14).is_err());
        let alice = login(&mut host, "alice", "permanent password", 14);
        assert!(host.handle(&call(&alice, "users"), 14).is_err());
        let mut disable = call(&admin, "disable_user");
        disable["user_id"] = admin["user"]["id"].clone();
        disable["disabled"] = json!(true);
        assert!(host.handle(&disable, 15).is_err());
        disable["user_id"] = alice["user"]["id"].clone();
        host.handle(&disable, 15).unwrap();
        assert!(host.handle(&call(&alice, "session"), 16).is_err());
    }
    #[test]
    fn encrypted_credentials_are_owner_bound_and_fail_closed() {
        let (_dir, mut host) = host();
        let admin = login(&mut host, "admin", "correct password", 1);
        let id = admin["user"]["id"].as_str().unwrap();
        host.save_connections(id, &Connections::default()).unwrap();
        let path = host.root.join(format!("{id}.connections"));
        let bytes = fs::read(&path).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("revision"));
        let other = "b".repeat(64);
        fs::copy(&path, host.root.join(format!("{other}.connections"))).unwrap();
        assert!(host.load_connections(&other).is_err());
        let mut bytes = bytes;
        bytes[12] ^= 1;
        fs::write(path, bytes).unwrap();
        assert!(host.load_connections(id).is_err());
        assert!(
            validate_credentials(&Credentials {
                ca_cert: "invalid".into(),
                client_cert: "invalid".into(),
                client_key: "invalid".into()
            })
            .is_err()
        );
    }
    #[test]
    fn failed_sync_is_unknown_and_login_throttling_is_bounded() {
        let (dir, mut host) = host();
        let file = dir.path().join("fault.json");
        assert!(
            atomic_sync(&file, b"{}", |_| Err(std::io::Error::other("fault")))
                .unwrap_err()
                .to_string()
                .contains("unknown")
        );
        assert_eq!(fs::read(file).unwrap(), b"{}");
        for _ in 0..10 {
            assert!(
                host.handle(
                    &json!({"action":"login","username":"admin","password":"incorrect"}),
                    1
                )
                .is_err()
            );
        }
        assert!(
            host.handle(
                &json!({"action":"login","username":"admin","password":"correct password"}),
                2
            )
            .unwrap_err()
            .to_string()
            .contains("throttled")
        );
        login(&mut host, "admin", "correct password", 602);
    }

    #[test]
    fn private_profiles_uploads_and_materialized_paths_never_cross_accounts() {
        let (dir, mut host) = host();
        let admin = login(&mut host, "admin", "correct password", 1);
        let mut create = call(&admin, "create_user");
        create["username"] = json!("alice");
        create["password"] = json!("temporary password");
        host.handle(&create, 2).unwrap();
        let alice = login(&mut host, "alice", "temporary password", 3);
        let mut change = call(&alice, "password");
        change["current_password"] = json!("temporary password");
        change["password"] = json!("permanent password");
        host.handle(&change, 4).unwrap();
        let alice = login(&mut host, "alice", "permanent password", 5);
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let other = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let credentials = Credentials {
            ca_cert: certified.cert.pem(),
            client_cert: certified.cert.pem(),
            client_key: certified.signing_key.serialize_pem(),
        };
        validate_credentials(&credentials).unwrap();
        assert!(
            validate_credentials(&Credentials {
                ca_cert: format!("{}unsupported trailing text", credentials.ca_cert),
                ..credentials.clone()
            })
            .is_err()
        );
        assert!(
            validate_credentials(&Credentials {
                client_key: format!("{}{}", credentials.client_key, credentials.client_key),
                ..credentials.clone()
            })
            .is_err()
        );
        assert!(
            validate_credentials(&Credentials {
                client_key: other.signing_key.serialize_pem(),
                ..credentials.clone()
            })
            .is_err()
        );
        let id = "11111111-1111-4111-8111-111111111111";
        let profile = json!({"id":id,"name":"private","config":{"address":"localhost:6432","server_name":"localhost","timeout_ms":10000,"ca_cert":"/etc/passwd","client_cert":"/etc/passwd","client_key":"/etc/passwd"},"default_database":"default","default_namespace":"public"});
        let mut save = call(&admin, "profiles");
        save["body"] =
            json!({"action":"save","revision":0,"profile":profile,"credentials":credentials});
        let result = host.handle(&save, 6).unwrap();
        let text = serde_json::to_string(&result).unwrap();
        assert!(!text.contains("BEGIN"));
        assert!(!text.contains("/etc/passwd"));
        let mut list = call(&alice, "profiles");
        list["body"] = json!({"action":"list"});
        assert_eq!(host.handle(&list, 7).unwrap()["connections"], json!([]));
        let mut steal = call(&alice, "profiles");
        steal["body"] = json!({"action":"test","profile":profile});
        assert!(host.handle(&steal, 7).is_err());
        let runtime = host.handle(&call(&admin, "authorize"), 8).unwrap();
        let client = PathBuf::from(runtime["client"].as_str().unwrap());
        let config: db_client::ClientConfig =
            serde_json::from_slice(&fs::read(&client).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(&config.client_key).unwrap(),
            credentials.client_key
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&config.client_key)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        for file in fs::read_dir(dir.path().join("state")).unwrap() {
            let file = file.unwrap();
            if file.file_type().unwrap().is_file() {
                assert!(
                    !String::from_utf8_lossy(&fs::read(file.path()).unwrap())
                        .contains("BEGIN PRIVATE KEY")
                );
            }
        }
        host.handle(&call(&admin, "logout"), 9).unwrap();
        assert!(!client.exists());
        drop(host);
        let mut host = Host::open(
            dir.path().join("state"),
            dir.path().join("run"),
            [42; 32],
            None,
        )
        .unwrap();
        let admin = login(&mut host, "admin", "correct password", 10);
        let mut list = call(&admin, "profiles");
        list["body"] = json!({"action":"list"});
        assert_eq!(host.handle(&list, 11).unwrap()["connections"][0]["id"], id);
    }

    #[test]
    fn background_session_reads_do_not_extend_idle_and_failed_writes_stop_mutations() {
        let (_dir, mut host) = host();
        assert!(
            host.persist(&host.root.join("oversized"), &vec![0; MAX_BYTES + 1])
                .is_err()
        );
        assert!(!host.failed);
        let session = login(&mut host, "admin", "correct password", 1);
        host.handle(&call(&session, "session"), IDLE - 1).unwrap();
        assert!(host.handle(&call(&session, "session"), IDLE + 1).is_err());
        let impossible = host.root.join("directory");
        fs::create_dir(&impossible).unwrap();
        assert!(host.persist(&impossible, b"{}").is_err());
        assert!(host.persist(&host.root.join("new.json"), b"{}").is_err());
        assert!(!host.root.join("new.json").exists());
    }
    #[test]
    fn raw_http_json_rejects_duplicates_and_cannot_override_authenticated_identity() {
        assert!(
            control_call(
                &json!({"action":"login","raw":"{\"username\":\"first\",\"username\":\"second\"}"})
            )
            .is_err()
        );
        let result = control_call(&json!({"id":"correlation","action":"create_user","token":"trusted-cookie","csrf":"trusted-csrf","raw":"{\"action\":\"login\",\"token\":\"attacker\",\"csrf\":\"attacker\",\"username\":\"alice\",\"raw\":\"ignored\"}"})).unwrap();
        assert_eq!(result["action"], "create_user");
        assert_eq!(result["token"], "trusted-cookie");
        assert_eq!(result["csrf"], "trusted-csrf");
        assert!(result.get("raw").is_none());
    }
}
