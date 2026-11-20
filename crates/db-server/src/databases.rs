//! Independent core stores hosted by one listener. No database names enter store paths unchecked.
use db_core::{CommitReceipt, Database, DatabaseInfo, Error, HierarchyAction, Limits, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const VERSION: u16 = 1;
const MARKER_VERSION: u16 = 2;
const MAX_DATABASES: usize = 32;
const MAX_TOMBSTONES: usize = 128;
const MAX_HISTORY: usize = 128;
const MAX_STAGING: usize = 128;
const MAX_MARKER: usize = 256 * 1024;
const MAX_STORE_ENTRIES: usize = 100_000;
const HOST_MARKER: &str = "HOSTS.json";
const DATABASE_MARKER: &str = "DATABASE.json";
const HOST_LOCK: &str = "LOCK";

#[derive(Clone)]
pub(crate) struct HostedDatabase {
    pub database: Database,
    pub directory: PathBuf,
    pub name: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostMarker {
    version: u16,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u16,
    name: String,
    principal: String,
    tenant: String,
    request_id: String,
    receipt: CommitReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creation_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<LifecycleReceipt>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LifecycleReceipt {
    principal: String,
    tenant: String,
    request_id: String,
    name: String,
    action: HierarchyAction,
    receipt: CommitReceipt,
}
type Scope = (String, String, String);
pub(crate) struct DatabaseHosts {
    root: PathBuf,
    limits: Limits,
    databases: BTreeMap<String, HostedDatabase>,
    creations: BTreeMap<Scope, (String, CommitReceipt)>,
    markers: BTreeMap<PathBuf, Marker>,
    history: BTreeMap<Scope, LifecycleReceipt>,
    stopped: bool,
    staging_count: usize,
    #[cfg(test)]
    fault: Option<CreationFault>,
    // Drop the host lock after all map-owned core store handles.
    _lock: File,
}
#[cfg(test)]
#[derive(Clone, Copy)]
enum CreationFault {
    BeforeCreate,
    AfterCreate,
    BeforeMetadata,
    AfterMetadata,
}

impl DatabaseHosts {
    pub(crate) fn open(
        default: Database,
        default_dir: PathBuf,
        limits: Limits,
    ) -> io::Result<Self> {
        regular_directory(&default_dir)?;
        let default_dir = default_dir.canonicalize()?;
        let mut basename: OsString = default_dir
            .file_name()
            .ok_or_else(|| invalid("default database needs a directory basename"))?
            .to_os_string();
        basename.push(".databases");
        let root = default_dir.with_file_name(basename);
        match fs::symlink_metadata(&root) {
            Ok(_) => regular_directory(&root)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                private_directory(&root)?;
                sync(
                    root.parent()
                        .ok_or_else(|| invalid("hosting root parent"))?,
                )?;
            }
            Err(error) => return Err(error),
        }
        private_directory_permissions(&root)?;
        let lock_path = root.join(HOST_LOCK);
        let lock = match fs::symlink_metadata(&lock_path) {
            Ok(_) => {
                regular_private_file(&lock_path)?;
                OpenOptions::new().read(true).write(true).open(&lock_path)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => private_file(&lock_path)?,
            Err(error) => return Err(error),
        };
        if lock.metadata()?.len() != 0 {
            return Err(invalid("invalid database hosting lock"));
        }
        lock.sync_all()?;
        lock.try_lock_exclusive()
            .map_err(|_| io::Error::other("database hosting root is already locked"))?;
        let host_marker = root.join(HOST_MARKER);
        match fs::symlink_metadata(&host_marker) {
            Ok(_) => {
                regular_private_file(&host_marker)?;
                let marker: HostMarker = read_marker(&host_marker)?;
                if marker.version != VERSION {
                    return Err(invalid("unsupported database hosting registry version"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for entry in fs::read_dir(&root)? {
                    if entry?.file_name() != HOST_LOCK {
                        return Err(invalid("nonempty hosting root has no version marker"));
                    }
                }
                write_marker(&host_marker, &HostMarker { version: VERSION })?;
                sync(&root)?;
            }
            Err(error) => return Err(error),
        }
        let mut hosts = Self {
            root: root.clone(),
            _lock: lock,
            limits,
            databases: BTreeMap::from([(
                "default".into(),
                HostedDatabase {
                    database: default,
                    directory: default_dir,
                    name: "default".into(),
                },
            )]),
            creations: BTreeMap::new(),
            markers: BTreeMap::new(),
            history: BTreeMap::new(),
            stopped: false,
            staging_count: 0,
            #[cfg(test)]
            fault: None,
        };
        let mut count = 0usize;
        let mut tombstones = 0usize;
        for entry in fs::read_dir(&root)? {
            count += 1;
            if count > MAX_DATABASES + MAX_TOMBSTONES + MAX_STAGING + 2 {
                return Err(invalid("database hosting entry limit"));
            }
            let entry = entry?;
            let path = entry.path();
            let filename = entry.file_name();
            let name = filename
                .to_str()
                .ok_or_else(|| invalid("invalid hosting entry name"))?;
            if name == HOST_MARKER || name == HOST_LOCK {
                regular_private_file(&path)?;
                continue;
            }
            regular_directory(&path)?;
            if staging_name(name) {
                hosts.staging_count += 1;
                if hosts.staging_count > MAX_STAGING {
                    return Err(invalid("database staging entry limit"));
                }
                continue;
            }
            let physical = name
                .strip_prefix("db-")
                .filter(|name| valid_name(name))
                .ok_or_else(|| invalid("unknown database hosting entry"))?;
            let marker = load_wrapper(&path, physical)?;
            let scope = (
                marker.principal.clone(),
                marker.tenant.clone(),
                marker.request_id.clone(),
            );
            if hosts.creations.contains_key(&scope) || hosts.history.contains_key(&scope) {
                return Err(invalid("duplicate database creation request scope"));
            }
            hosts.creations.insert(
                scope,
                (
                    marker
                        .creation_name
                        .as_ref()
                        .unwrap_or(&marker.name)
                        .clone(),
                    marker.receipt.clone(),
                ),
            );
            for item in &marker.history {
                let scope = (
                    item.principal.clone(),
                    item.tenant.clone(),
                    item.request_id.clone(),
                );
                if hosts.creations.contains_key(&scope)
                    || hosts.history.insert(scope, item.clone()).is_some()
                {
                    return Err(invalid("duplicate database lifecycle request scope"));
                }
            }
            if marker.deleted {
                tombstones += 1;
                if tombstones > MAX_TOMBSTONES {
                    return Err(invalid("database tombstone limit"));
                }
            } else {
                if hosts.databases.len() >= MAX_DATABASES
                    || hosts.databases.contains_key(&marker.name)
                {
                    return Err(invalid("hosted database limit or duplicate logical name"));
                }
                let database = load_database(&path, &hosts.limits)?;
                hosts.databases.insert(
                    marker.name.clone(),
                    HostedDatabase {
                        database,
                        directory: path.join("store"),
                        name: marker.name.clone(),
                    },
                );
            }
            hosts.markers.insert(path, marker);
        }
        Ok(hosts)
    }
    pub(crate) fn get(&self, name: &str) -> Result<HostedDatabase> {
        let mut hosted = self.databases.get(name).cloned().ok_or(Error::NotFound)?;
        if let Some(default) = self.databases.get("default") {
            hosted.database = hosted.database.inherit_object_storage(&default.database);
        }
        Ok(hosted)
    }
    pub(crate) fn list(&self) -> Vec<DatabaseInfo> {
        std::iter::once(DatabaseInfo {
            name: "default".into(),
            is_default: true,
            read_only: false,
        })
        .chain(
            self.databases
                .keys()
                .filter(|name| name.as_str() != "default")
                .map(|name| DatabaseInfo {
                    name: name.clone(),
                    is_default: false,
                    read_only: false,
                }),
        )
        .collect()
    }
    pub(crate) fn creation_outcome(
        &self,
        principal: &str,
        tenant: &str,
        id: &str,
    ) -> Option<CommitReceipt> {
        self.creations
            .get(&(principal.into(), tenant.into(), id.into()))
            .map(|(_, receipt)| receipt.clone())
            .or_else(|| {
                self.history
                    .get(&(principal.into(), tenant.into(), id.into()))
                    .map(|item| item.receipt.clone())
            })
    }
    pub(crate) fn revision(&self, name: &str) -> Result<String> {
        if self.stopped {
            return Err(Error::CommitUnknown);
        }
        let hosted = self.get(name)?;
        let bytes = if name == "default" {
            serde_json::to_vec(&(
                "default",
                hosted
                    .directory
                    .to_str()
                    .ok_or_else(|| Error::Validation("database path encoding".into()))?,
            ))
        } else {
            let wrapper = hosted.directory.parent().ok_or(Error::Corruption)?;
            let marker = self.markers.get(wrapper).ok_or(Error::Corruption)?;
            serde_json::to_vec(&(
                wrapper
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or(Error::Corruption)?,
                marker,
            ))
        }
        .map_err(|_| Error::Corruption)?;
        Ok(hex(&Sha256::digest(bytes)))
    }
    // Keep the host dispatch contract explicit: target, revision, identity, and request digest.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn change(
        &mut self,
        name: &str,
        action: &HierarchyAction,
        expected_sequence: u64,
        id: &str,
        principal: &str,
        tenant: &str,
        digest: [u8; 32],
    ) -> Result<CommitReceipt> {
        if name == "default" {
            return Err(Error::Unsupported(
                "the default database cannot be renamed or deleted".into(),
            ));
        }
        if !valid_identity(id) || !valid_identity(principal) || !valid_identity(tenant) {
            return Err(Error::Validation(
                "database lifecycle identity or request ID length".into(),
            ));
        }
        let scope = (principal.into(), tenant.into(), id.into());
        if let Some(item) = self.history.get(&scope) {
            return if item.name == name && item.action == *action && item.receipt.digest == digest {
                Ok(item.receipt.clone())
            } else {
                Err(Error::RequestMismatch)
            };
        }
        if self.creations.contains_key(&scope) {
            return Err(Error::RequestMismatch);
        }
        if self.stopped {
            return Err(Error::CommitUnknown);
        }
        let hosted = self.get(name)?;
        let wrapper = hosted
            .directory
            .parent()
            .ok_or(Error::Corruption)?
            .to_path_buf();
        let previous = self.markers.get(&wrapper).ok_or(Error::Corruption)?.clone();
        if previous.history.len() >= MAX_HISTORY {
            return Err(Error::ResourceLimit(
                "database lifecycle receipt history".into(),
            ));
        }
        match action {
            HierarchyAction::Rename { new_name } => {
                if !valid_name(new_name) {
                    return Err(Error::Validation(
                        "invalid or reserved database name".into(),
                    ));
                }
                if self.databases.contains_key(new_name) {
                    return Err(Error::Constraint);
                }
            }
            HierarchyAction::Delete { .. } => {
                if self
                    .markers
                    .values()
                    .filter(|marker| marker.deleted)
                    .count()
                    >= MAX_TOMBSTONES
                {
                    return Err(Error::ResourceLimit("database tombstones".into()));
                }
            }
        }
        let session = hosted.database.administrative_session(principal, tenant);
        let mut published = None;
        let receipt = hosted.database.publish_lifecycle(
            &session,
            expected_sequence,
            id,
            digest,
            matches!(action, HierarchyAction::Delete { .. }),
            |receipt| {
                let mut marker = previous.clone();
                marker.version = MARKER_VERSION;
                marker.creation_name = Some(
                    previous
                        .creation_name
                        .as_ref()
                        .unwrap_or(&previous.name)
                        .clone(),
                );
                match action {
                    HierarchyAction::Rename { new_name } => marker.name = new_name.clone(),
                    HierarchyAction::Delete { .. } => marker.deleted = true,
                }
                marker.history.push(LifecycleReceipt {
                    principal: principal.into(),
                    tenant: tenant.into(),
                    request_id: id.into(),
                    name: name.into(),
                    action: action.clone(),
                    receipt: receipt.clone(),
                });
                self.publish_marker(&wrapper, &previous, &marker)?;
                published = Some(marker);
                Ok(())
            },
        );
        let receipt = match receipt {
            Ok(receipt) => receipt,
            Err(error) => {
                if error != Error::Conflict && error != Error::Denied {
                    self.stopped = true;
                }
                return Err(error);
            }
        };
        let marker = published.ok_or_else(|| {
            self.stopped = true;
            Error::CommitUnknown
        })?;
        let entry = marker.history.last().ok_or(Error::Corruption)?.clone();
        self.history.insert(scope, entry);
        self.markers.insert(wrapper, marker);
        self.databases.remove(name);
        if let HierarchyAction::Rename { new_name } = action {
            self.databases.insert(
                new_name.clone(),
                HostedDatabase {
                    name: new_name.clone(),
                    ..hosted
                },
            );
        }
        Ok(receipt)
    }
    fn publish_marker(&mut self, wrapper: &Path, previous: &Marker, marker: &Marker) -> Result<()> {
        let path = wrapper.join(DATABASE_MARKER);
        let original = read_marker_bytes(&path).map_err(|_| Error::StorageUnavailable)?;
        let decoded: Marker = serde_json::from_slice(&original).map_err(|_| Error::Corruption)?;
        if decoded != *previous {
            return Err(Error::Corruption);
        }
        if previous.version == 1 {
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).map_err(|_| Error::StorageUnavailable)?;
            let backup = wrapper.join(format!(".marker-backup-v1-{}", hex(&nonce)));
            let mut file = private_file(&backup).map_err(|_| Error::StorageUnavailable)?;
            file.write_all(&original)
                .and_then(|()| file.sync_all())
                .and_then(|()| sync(wrapper))
                .map_err(|_| Error::StorageUnavailable)?;
            if read_marker_bytes(&backup).map_err(|_| Error::StorageUnavailable)? != original {
                return Err(Error::Corruption);
            }
        }
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).map_err(|_| Error::StorageUnavailable)?;
        let temporary = wrapper.join(format!(".metadata-{}", hex(&nonce)));
        write_marker(&temporary, marker).map_err(|_| Error::StorageUnavailable)?;
        #[cfg(test)]
        if matches!(self.fault, Some(CreationFault::BeforeMetadata)) {
            self.fault = None;
            return Err(Error::StorageUnavailable);
        }
        fs::rename(&temporary, &path).map_err(|_| Error::CommitUnknown)?;
        #[cfg(test)]
        if matches!(self.fault, Some(CreationFault::AfterMetadata)) {
            self.fault = None;
            return Err(Error::CommitUnknown);
        }
        sync(wrapper).map_err(|_| Error::CommitUnknown)
    }
    pub(crate) fn create(
        &mut self,
        name: &str,
        request_id: &str,
        principal: &str,
        tenant: &str,
        digest: [u8; 32],
    ) -> Result<CommitReceipt> {
        if !valid_name(name) {
            return Err(Error::Validation("database names must contain 1..63 lowercase ASCII letters, digits, underscore or hyphen; default is reserved".into()));
        }
        if !valid_identity(principal) || !valid_identity(tenant) || !valid_identity(request_id) {
            return Err(Error::Validation(
                "database creation identity or request ID length".into(),
            ));
        }
        let scope = (principal.into(), tenant.into(), request_id.into());
        if let Some((previous, receipt)) = self.creations.get(&scope) {
            return if previous == name && receipt.digest == digest {
                Ok(receipt.clone())
            } else {
                Err(Error::RequestMismatch)
            };
        }
        if self.history.contains_key(&scope) {
            return Err(Error::RequestMismatch);
        }
        if self.stopped {
            return Err(Error::CommitUnknown);
        }
        if self.databases.contains_key(name) {
            return Err(Error::Constraint);
        }
        if self.databases.len() >= MAX_DATABASES || self.staging_count >= MAX_STAGING {
            return Err(Error::ResourceLimit(
                "hosted databases or pending database stages".into(),
            ));
        }
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).map_err(|_| Error::StorageUnavailable)?;
        let destination = self.root.join(format!("db-{}", hex(&nonce)));
        match fs::symlink_metadata(&destination) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => {
                self.stopped = true;
                return Err(Error::Corruption);
            }
        }
        let stage = self.root.join(format!(".creating-{}", hex(&nonce)));
        private_directory(&stage).map_err(|_| Error::StorageUnavailable)?;
        self.staging_count += 1;
        let receipt = match self.prepare(&stage, name, request_id, principal, tenant, digest) {
            Ok(receipt) => receipt,
            Err(error) => {
                if error == Error::CommitUnknown {
                    self.stopped = true;
                }
                return Err(error);
            }
        };
        #[cfg(test)]
        if matches!(self.fault, Some(CreationFault::BeforeCreate)) {
            self.fault = None;
            return Err(Error::StorageUnavailable);
        }
        // No Database/Store handles survive prepare: all subsequent I/O uses the final path.
        if fs::rename(&stage, &destination).is_err() {
            self.stopped = true;
            return Err(Error::CommitUnknown);
        }
        #[cfg(test)]
        if matches!(self.fault, Some(CreationFault::AfterCreate)) {
            self.fault = None;
            self.stopped = true;
            return Err(Error::CommitUnknown);
        }
        if sync(&self.root).is_err() {
            self.stopped = true;
            return Err(Error::CommitUnknown);
        }
        let database = match load_database(&destination, &self.limits) {
            Ok(database) => database,
            Err(_) => {
                self.stopped = true;
                return Err(Error::CommitUnknown);
            }
        };
        let marker = read_marker(&destination.join(DATABASE_MARKER)).map_err(|_| {
            self.stopped = true;
            Error::CommitUnknown
        })?;
        self.staging_count -= 1;
        self.databases.insert(
            name.into(),
            HostedDatabase {
                database,
                directory: destination.join("store"),
                name: name.into(),
            },
        );
        self.creations.insert(scope, (name.into(), receipt.clone()));
        self.markers.insert(destination, marker);
        Ok(receipt)
    }
    fn prepare(
        &self,
        stage: &Path,
        name: &str,
        request_id: &str,
        principal: &str,
        tenant: &str,
        digest: [u8; 32],
    ) -> Result<CommitReceipt> {
        let mut key = [0; 32];
        getrandom::getrandom(&mut key).map_err(|_| Error::StorageUnavailable)?;
        let mut keyfile =
            private_file(&stage.join("database.key")).map_err(|_| Error::StorageUnavailable)?;
        keyfile
            .write_all(&key)
            .and_then(|()| keyfile.sync_all())
            .map_err(|_| Error::StorageUnavailable)?;
        drop(keyfile);
        let receipt = {
            let database =
                Database::open(stage.join("store"), key)?.with_limits(self.limits.clone());
            let session = database.administrative_session(principal, tenant);
            let mut transaction = database.begin(&session)?;
            transaction.bind_request_digest(digest);
            transaction.initialize_catalog()?;
            let receipt = transaction.commit(request_id)?;
            if !receipt.durable {
                return Err(Error::StorageUnavailable);
            }
            database.checkpoint(&session)?;
            receipt
        };
        let marker = Marker {
            version: MARKER_VERSION,
            name: name.into(),
            principal: principal.into(),
            tenant: tenant.into(),
            request_id: request_id.into(),
            receipt: receipt.clone(),
            creation_name: Some(name.into()),
            deleted: false,
            history: vec![],
        };
        write_marker(&stage.join(DATABASE_MARKER), &marker)
            .and_then(|()| sync(stage))
            .map_err(|_| Error::StorageUnavailable)?;
        Ok(receipt)
    }
}
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name != "default"
        && name != "unified"
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
}
fn valid_identity(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn staging_name(name: &str) -> bool {
    name.strip_prefix(".creating-").is_some_and(|suffix| {
        suffix.len() == 32
            && suffix
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}
fn backup_name(name: &str) -> bool {
    name.strip_prefix("store.pre-studio-v")
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(version, id)| {
            !version.is_empty()
                && version.len() <= 3
                && version.bytes().all(|c| c.is_ascii_digit())
                && id.len() == 32
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}
fn metadata_file(name: &str) -> bool {
    name.strip_prefix(".metadata-")
        .or_else(|| name.strip_prefix(".marker-backup-v1-"))
        .is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn regular_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_dir() {
        Ok(())
    } else {
        Err(invalid(
            "database hosting directory must not be a symlink or non-directory",
        ))
    }
}
fn private_directory_permissions(path: &Path) -> io::Result<()> {
    regular_directory(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(invalid(
                "database hosting directory must have private permissions",
            ));
        }
    }
    Ok(())
}
fn regular_private_file(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file() {
        return Err(invalid("database hosting metadata must be a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid(
                "database hosting metadata must have private permissions",
            ));
        }
    }
    Ok(())
}
fn private_directory(path: &Path) -> io::Result<()> {
    let mut options = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(path)
}
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
fn sync(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}
fn read_marker<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&read_marker_bytes(path)?)
        .map_err(|_| invalid("invalid database registry marker"))
}
fn read_marker_bytes(path: &Path) -> io::Result<Vec<u8>> {
    regular_private_file(path)?;
    if fs::metadata(path)?.len() > MAX_MARKER as u64 {
        return Err(invalid("database registry marker limit"));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MARKER as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MARKER {
        return Err(invalid("database registry marker limit"));
    }
    Ok(bytes)
}
fn write_marker<T: Serialize>(path: &Path, marker: &T) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(marker).map_err(|_| invalid("database registry marker encoding"))?;
    if bytes.len() > MAX_MARKER {
        return Err(invalid("database registry marker limit"));
    }
    let mut file = private_file(path)?;
    file.write_all(&bytes)?;
    file.sync_all()
}
fn load_wrapper(path: &Path, name: &str) -> io::Result<Marker> {
    private_directory_permissions(path)?;
    let marker: Marker = read_marker(&path.join(DATABASE_MARKER))?;
    if ![1, MARKER_VERSION].contains(&marker.version)
        || marker.version == 1
            && (marker.name != name
                || marker.creation_name.is_some()
                || marker.deleted
                || !marker.history.is_empty())
        || marker.version == MARKER_VERSION && marker.creation_name.is_none()
        || !valid_name(&marker.name)
        || !valid_identity(&marker.principal)
        || !valid_identity(&marker.tenant)
        || !valid_identity(&marker.request_id)
        || marker.receipt.request_id != marker.request_id
        || !marker.receipt.durable
        || marker.history.len() > MAX_HISTORY
    {
        return Err(invalid("inconsistent database registry marker"));
    }
    let mut logical = marker
        .creation_name
        .as_ref()
        .unwrap_or(&marker.name)
        .clone();
    if !valid_name(&logical) {
        return Err(invalid("invalid database creation name"));
    }
    let mut deleted = false;
    for item in &marker.history {
        if deleted
            || item.name != logical
            || !valid_identity(&item.principal)
            || !valid_identity(&item.tenant)
            || !valid_identity(&item.request_id)
            || item.request_id != item.receipt.request_id
            || !item.receipt.durable
        {
            return Err(invalid("invalid database lifecycle history"));
        }
        match &item.action {
            HierarchyAction::Rename { new_name } => {
                if !valid_name(new_name) {
                    return Err(invalid("invalid renamed database identifier"));
                }
                logical = new_name.clone();
            }
            HierarchyAction::Delete { .. } => deleted = true,
        }
    }
    if logical != marker.name || deleted != marker.deleted {
        return Err(invalid("inconsistent database lifecycle state"));
    }
    let mut count = 0;
    for entry in fs::read_dir(path)? {
        count += 1;
        if count > MAX_STAGING + 3 {
            return Err(invalid("database wrapper entry limit"));
        }
        let entry = entry?;
        let filename = entry.file_name();
        let filename = filename
            .to_str()
            .ok_or_else(|| invalid("invalid database wrapper entry"))?;
        let child = entry.path();
        match filename {
            DATABASE_MARKER | "database.key" => regular_private_file(&child)?,
            name if metadata_file(name) => {
                regular_private_file(&child)?;
                if fs::metadata(child)?.len() > MAX_MARKER as u64 {
                    return Err(invalid("database metadata file limit"));
                }
            }
            "store" => regular_directory(&child)?,
            name if backup_name(name) => regular_directory(&child)?,
            _ => return Err(invalid("unknown database wrapper entry")),
        }
    }
    validate_store(&path.join("store"))?;
    Ok(marker)
}
fn validate_store(path: &Path) -> io::Result<()> {
    regular_directory(path)?;
    let current = path.join("CURRENT");
    if !fs::symlink_metadata(current)?.file_type().is_file() {
        return Err(invalid("registered database has no regular CURRENT"));
    }
    let mut pending = vec![(path.to_path_buf(), 0)];
    let mut entries = 0;
    while let Some((directory, depth)) = pending.pop() {
        if depth > 8 {
            return Err(invalid("database directory depth limit"));
        }
        regular_directory(&directory)?;
        for entry in fs::read_dir(directory)? {
            entries += 1;
            if entries > MAX_STORE_ENTRIES {
                return Err(invalid("database directory entry limit"));
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push((entry.path(), depth + 1));
            } else if !kind.is_file() {
                return Err(invalid(
                    "registered database contains a symlink or unsupported file",
                ));
            }
        }
    }
    Ok(())
}
fn load_database(wrapper: &Path, limits: &Limits) -> io::Result<Database> {
    validate_store(&wrapper.join("store"))?;
    let key_path = wrapper.join("database.key");
    regular_private_file(&key_path)?;
    let mut key = [0; 32];
    let mut file = File::open(key_path)?;
    if file.metadata()?.len() != 32 {
        return Err(invalid("invalid hosted database key length"));
    }
    file.read_exact(&mut key)?;
    Database::open(wrapper.join("store"), key)
        .map(|database| database.with_limits(limits.clone()))
        .map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use db_core::{Column, DataType, Row, StoragePolicy, Table, Value};
    fn fixture() -> (tempfile::TempDir, Database, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("original");
        let database = Database::open(&path, [18; 32]).unwrap();
        (directory, database, path)
    }
    fn insert(database: &Database, value: &str) {
        let session = database.administrative_session("admin", "tenant");
        let mut tx = database.begin(&session).unwrap();
        tx.create_table(Table::new(
            "records",
            vec![
                Column {
                    name: "id".into(),
                    data_type: DataType::Int,
                    nullable: false,
                },
                Column {
                    name: "value".into(),
                    data_type: DataType::Text,
                    nullable: false,
                },
            ],
            vec!["id".into()],
            StoragePolicy::Durable,
        ))
        .unwrap();
        tx.insert(
            "records",
            Row::from([
                ("id".into(), Value::Int(1)),
                ("value".into(), Value::Text(value.into())),
            ]),
        )
        .unwrap();
        tx.commit("same-request-id").unwrap();
    }
    fn value(database: &Database) -> Value {
        let session = database.administrative_session("admin", "tenant");
        database
            .begin(&session)
            .unwrap()
            .get("records", &vec![Value::Int(1)])
            .unwrap()
            .unwrap()
            .values()["value"]
            .clone()
    }
    fn sequence(hosts: &DatabaseHosts, name: &str) -> u64 {
        let hosted = hosts.get(name).unwrap();
        hosted
            .database
            .status(&hosted.database.administrative_session("admin", "tenant"))
            .unwrap()
            .sequence
    }
    #[test]
    fn logical_rename_preserves_live_memory_ttl_grants_and_stable_store_identity() {
        let (_directory, default, path) = fixture();
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        let created = hosts
            .create("alpha", "create", "admin", "tenant", [1; 32])
            .unwrap();
        let old = hosts.get("alpha").unwrap();
        insert(&old.database, "durable");
        let session = old.database.administrative_session("admin", "tenant");
        let mut tx = old.database.begin(&session).unwrap();
        tx.create_table(Table::new(
            "cache",
            vec![Column {
                name: "id".into(),
                data_type: DataType::Int,
                nullable: false,
            }],
            vec!["id".into()],
            StoragePolicy::MemoryOnly,
        ))
        .unwrap();
        tx.grant(
            "reader",
            "tenant",
            "records",
            db_core::AccessPolicy {
                read: true,
                ..Default::default()
            },
        )
        .unwrap();
        tx.commit("cache-schema").unwrap();
        let mut tx = old.database.begin(&session).unwrap();
        tx.insert("cache", Row::from([("id".into(), Value::Int(7))]))
            .unwrap();
        tx.expire("cache", &vec![Value::Int(7)], Some(60_000))
            .unwrap();
        tx.commit("cache-row").unwrap();
        let previous = hosts.revision("alpha").unwrap();
        let action = HierarchyAction::Rename {
            new_name: "renamed".into(),
        };
        let receipt = hosts
            .change(
                "alpha",
                &action,
                sequence(&hosts, "alpha"),
                "rename",
                "admin",
                "tenant",
                [2; 32],
            )
            .unwrap();
        let renamed = hosts.get("renamed").unwrap();
        assert_eq!(renamed.directory, old.directory);
        assert!(matches!(hosts.get("alpha"), Err(Error::NotFound)));
        assert_ne!(hosts.revision("renamed").unwrap(), previous);
        let mut tx = renamed.database.begin(&session).unwrap();
        assert!(tx.get("cache", &vec![Value::Int(7)]).unwrap().is_some());
        assert!(
            matches!(tx.ttl_ms("cache",&vec![Value::Int(7)]).unwrap().value(),Value::Int(value) if *value>0)
        );
        drop(tx);
        let mut reader = renamed
            .database
            .begin(&renamed.database.session("reader", "tenant"))
            .unwrap();
        assert!(
            reader
                .get("records", &vec![Value::Int(1)])
                .unwrap()
                .is_some()
        );
        drop(reader);
        assert_eq!(
            hosts
                .change("alpha", &action, 0, "rename", "admin", "tenant", [2; 32])
                .unwrap(),
            receipt
        );
        assert_eq!(
            hosts
                .create("alpha", "create", "admin", "tenant", [1; 32])
                .unwrap(),
            created
        );
        hosts
            .create("alpha", "new-alpha", "admin", "tenant", [3; 32])
            .unwrap();
        assert_ne!(hosts.get("alpha").unwrap().directory, renamed.directory);
        assert!(matches!(
            hosts.get("alpha").unwrap().database.begin(&session),
            Err(Error::Denied)
        ));
        let revision = hosts.revision("renamed").unwrap();
        drop(old);
        drop(renamed);
        drop(hosts);
        let hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        assert_eq!(hosts.revision("renamed").unwrap(), revision);
        assert_eq!(
            hosts.creation_outcome("admin", "tenant", "rename"),
            Some(receipt)
        );
        assert_eq!(
            value(&hosts.get("renamed").unwrap().database),
            Value::Text("durable".into())
        );
        assert!(
            hosts
                .get("renamed")
                .unwrap()
                .database
                .begin(
                    &hosts
                        .get("renamed")
                        .unwrap()
                        .database
                        .administrative_session("admin", "tenant")
                )
                .unwrap()
                .get("cache", &vec![Value::Int(7)])
                .unwrap()
                .is_none()
        );
    }
    #[test]
    fn deletion_retires_the_core_retains_encrypted_files_and_reconciles_after_name_reuse() {
        let (_directory, default, path) = fixture();
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        let created = hosts
            .create("alpha", "create", "admin", "tenant", [1; 32])
            .unwrap();
        let old = hosts.get("alpha").unwrap();
        insert(&old.database, "retained encrypted record");
        let manifest = fs::read(old.directory.join("CURRENT")).unwrap();
        let action = HierarchyAction::Delete { cascade: true };
        let deleted = hosts
            .change(
                "alpha",
                &action,
                sequence(&hosts, "alpha"),
                "delete",
                "admin",
                "tenant",
                [2; 32],
            )
            .unwrap();
        assert!(deleted.durable);
        assert!(matches!(hosts.get("alpha"), Err(Error::NotFound)));
        assert_eq!(fs::read(old.directory.join("CURRENT")).unwrap(), manifest);
        assert!(
            old.directory
                .parent()
                .unwrap()
                .join("database.key")
                .is_file()
        );
        assert!(matches!(
            old.database
                .begin(&old.database.administrative_session("admin", "tenant")),
            Err(Error::StorageUnavailable)
        ));
        hosts
            .create("alpha", "replacement", "admin", "tenant", [3; 32])
            .unwrap();
        let replacement = hosts.get("alpha").unwrap();
        assert_ne!(replacement.directory, old.directory);
        assert_eq!(
            hosts
                .change("alpha", &action, 0, "delete", "admin", "tenant", [2; 32])
                .unwrap(),
            deleted
        );
        assert!(hosts.get("alpha").is_ok());
        assert_eq!(
            hosts
                .create("alpha", "create", "admin", "tenant", [1; 32])
                .unwrap(),
            created
        );
        drop(old);
        drop(replacement);
        drop(hosts);
        let hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        assert_eq!(
            hosts.creation_outcome("admin", "tenant", "delete"),
            Some(deleted)
        );
        assert_eq!(
            hosts.creation_outcome("admin", "tenant", "create"),
            Some(created)
        );
        assert!(
            hosts
                .creation_outcome("other", "tenant", "delete")
                .is_none()
        );
        assert_eq!(hosts.list().len(), 2);
        assert!(
            hosts
                .get("alpha")
                .unwrap()
                .database
                .begin(
                    &hosts
                        .get("alpha")
                        .unwrap()
                        .database
                        .administrative_session("admin", "tenant")
                )
                .unwrap()
                .table("records")
                .is_err()
        );
    }
    #[test]
    fn lifecycle_fences_concurrent_changes_and_rejects_collisions_and_cross_operation_replay() {
        let (_directory, default, path) = fixture();
        let mut hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        hosts
            .create("alpha", "create", "admin", "tenant", [1; 32])
            .unwrap();
        hosts
            .create("beta", "create-beta", "admin", "tenant", [2; 32])
            .unwrap();
        let initial = sequence(&hosts, "alpha");
        let action = HierarchyAction::Rename {
            new_name: "renamed".into(),
        };
        insert(&hosts.get("alpha").unwrap().database, "write after preview");
        assert_eq!(
            hosts
                .change(
                    "alpha", &action, initial, "rename", "admin", "tenant", [3; 32]
                )
                .unwrap_err(),
            Error::Conflict
        );
        assert!(hosts.revision("alpha").is_ok());
        assert_eq!(
            hosts
                .change(
                    "alpha",
                    &HierarchyAction::Rename {
                        new_name: "beta".into()
                    },
                    sequence(&hosts, "alpha"),
                    "collision",
                    "admin",
                    "tenant",
                    [4; 32]
                )
                .unwrap_err(),
            Error::Constraint
        );
        assert!(matches!(
            hosts.change("default", &action, 0, "default", "admin", "tenant", [5; 32]),
            Err(Error::Unsupported(_))
        ));
        let current = sequence(&hosts, "alpha");
        hosts
            .change(
                "alpha", &action, current, "rename", "admin", "tenant", [3; 32],
            )
            .unwrap();
        assert_eq!(
            hosts
                .change(
                    "alpha", &action, current, "rename", "admin", "tenant", [4; 32]
                )
                .unwrap_err(),
            Error::RequestMismatch
        );
        assert_eq!(
            hosts
                .create("gamma", "rename", "admin", "tenant", [3; 32])
                .unwrap_err(),
            Error::RequestMismatch
        );
        assert_eq!(
            hosts
                .change(
                    "renamed",
                    &HierarchyAction::Delete { cascade: true },
                    current,
                    "create",
                    "admin",
                    "tenant",
                    [1; 32]
                )
                .unwrap_err(),
            Error::RequestMismatch
        );
        let previous = hosts.revision("renamed").unwrap();
        hosts
            .change(
                "renamed",
                &HierarchyAction::Rename {
                    new_name: "alpha".into(),
                },
                sequence(&hosts, "renamed"),
                "rename-back",
                "admin",
                "tenant",
                [6; 32],
            )
            .unwrap();
        assert_ne!(hosts.revision("alpha").unwrap(), previous);
    }
    #[test]
    fn lifecycle_publication_failures_stop_writes_and_recover_a_single_alias_or_tombstone() {
        for (fault, action, published) in [
            (
                CreationFault::BeforeMetadata,
                HierarchyAction::Rename {
                    new_name: "renamed".into(),
                },
                false,
            ),
            (
                CreationFault::AfterMetadata,
                HierarchyAction::Rename {
                    new_name: "renamed".into(),
                },
                true,
            ),
            (
                CreationFault::AfterMetadata,
                HierarchyAction::Delete { cascade: true },
                true,
            ),
        ] {
            let (_directory, default, path) = fixture();
            let mut hosts =
                DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
            hosts
                .create("alpha", "create", "admin", "tenant", [1; 32])
                .unwrap();
            hosts.fault = Some(fault);
            let error = hosts
                .change(
                    "alpha",
                    &action,
                    sequence(&hosts, "alpha"),
                    "change",
                    "admin",
                    "tenant",
                    [2; 32],
                )
                .unwrap_err();
            assert!(matches!(
                error,
                Error::StorageUnavailable | Error::CommitUnknown
            ));
            assert!(hosts.stopped);
            assert!(matches!(
                hosts.create("unrelated", "new", "admin", "tenant", [3; 32]),
                Err(Error::CommitUnknown)
            ));
            let db = hosts.get("alpha").unwrap();
            assert!(matches!(
                db.database
                    .begin(&db.database.administrative_session("admin", "tenant")),
                Err(Error::StorageUnavailable)
            ));
            drop(db);
            drop(hosts);
            let mut hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
            assert_eq!(
                hosts
                    .creation_outcome("admin", "tenant", "change")
                    .is_some(),
                published
            );
            if published {
                let receipt = hosts.creation_outcome("admin", "tenant", "change").unwrap();
                assert_eq!(
                    hosts
                        .change("alpha", &action, 0, "change", "admin", "tenant", [2; 32])
                        .unwrap(),
                    receipt
                );
                assert!(matches!(hosts.get("alpha"), Err(Error::NotFound)));
                assert_eq!(
                    hosts.get("renamed").is_ok(),
                    matches!(action, HierarchyAction::Rename { .. })
                );
            } else {
                assert!(hosts.get("alpha").is_ok());
                assert!(matches!(hosts.get("renamed"), Err(Error::NotFound)));
            }
        }
    }
    #[test]
    fn legacy_marker_upgrade_has_a_verified_exact_backup_and_preserves_immutable_creation_identity()
    {
        let (_directory, default, path) = fixture();
        let hosts = DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        let root = hosts.root.clone();
        drop(hosts);
        let wrapper = root.join("db-legacy");
        private_directory(&wrapper).unwrap();
        let key = [87; 32];
        let mut file = private_file(&wrapper.join("database.key")).unwrap();
        file.write_all(&key).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let receipt = {
            let db = Database::open(wrapper.join("store"), key).unwrap();
            let session = db.administrative_session("admin", "tenant");
            let mut tx = db.begin(&session).unwrap();
            tx.bind_request_digest([1; 32]);
            tx.initialize_catalog().unwrap();
            let receipt = tx.commit("legacy-create").unwrap();
            db.checkpoint(&session).unwrap();
            receipt
        };
        let legacy = Marker {
            version: 1,
            name: "legacy".into(),
            principal: "admin".into(),
            tenant: "tenant".into(),
            request_id: "legacy-create".into(),
            receipt: receipt.clone(),
            creation_name: None,
            deleted: false,
            history: vec![],
        };
        let mut raw = serde_json::to_vec_pretty(&legacy).unwrap();
        raw.extend_from_slice(b"\n\n");
        let mut file = private_file(&wrapper.join(DATABASE_MARKER)).unwrap();
        file.write_all(&raw).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        hosts
            .change(
                "legacy",
                &HierarchyAction::Rename {
                    new_name: "modern".into(),
                },
                sequence(&hosts, "legacy"),
                "upgrade",
                "admin",
                "tenant",
                [2; 32],
            )
            .unwrap();
        let backups = fs::read_dir(&wrapper)
            .unwrap()
            .filter_map(|entry| {
                let entry = entry.unwrap();
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with(".marker-backup-v1-"))
                    .then_some(entry.path())
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), raw);
        let marker: Marker = read_marker(&wrapper.join(DATABASE_MARKER)).unwrap();
        assert_eq!(marker.version, 2);
        assert_eq!(marker.creation_name.as_deref(), Some("legacy"));
        assert_eq!(marker.name, "modern");
        drop(hosts);
        let mut hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        assert_eq!(
            hosts
                .create("legacy", "legacy-create", "admin", "tenant", [1; 32])
                .unwrap(),
            receipt
        );
        assert!(hosts.get("modern").is_ok());
        assert!(matches!(hosts.get("legacy"), Err(Error::NotFound)));
    }
    #[test]
    fn independent_stores_survive_restart_and_leave_the_default_database_unchanged() {
        let (_directory, default, path) = fixture();
        insert(&default, "default-only");
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        let alpha = hosts
            .create("alpha", "create-alpha", "admin", "tenant", [1; 32])
            .unwrap();
        assert!(alpha.durable);
        hosts
            .create("beta", "create-beta", "admin", "tenant", [2; 32])
            .unwrap();
        insert(&hosts.get("alpha").unwrap().database, "alpha-only");
        insert(&hosts.get("beta").unwrap().database, "beta-only");
        assert_eq!(value(&default), Value::Text("default-only".into()));
        assert_eq!(
            value(&hosts.get("alpha").unwrap().database),
            Value::Text("alpha-only".into())
        );
        let a = hosts.get("alpha").unwrap();
        let b = hosts.get("beta").unwrap();
        let session = a.database.administrative_session("admin", "tenant");
        assert!(matches!(b.database.begin(&session), Err(Error::Denied)));
        drop(a);
        drop(b);
        assert_eq!(
            hosts
                .list()
                .iter()
                .map(|database| database.name.as_str())
                .collect::<Vec<_>>(),
            vec!["default", "alpha", "beta"]
        );
        assert!(DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).is_err());
        drop(hosts);
        let hosts = DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        assert_eq!(
            hosts.creation_outcome("admin", "tenant", "create-alpha"),
            Some(alpha)
        );
        assert_eq!(
            value(&hosts.get("beta").unwrap().database),
            Value::Text("beta-only".into())
        );
        assert_eq!(
            hosts.get("default").unwrap().directory,
            path.canonicalize().unwrap()
        );
        assert!(hosts.get("default").unwrap().name == "default");
    }
    #[test]
    fn creation_replay_is_scoped_and_names_and_request_digests_cannot_collide() {
        let (_directory, default, path) = fixture();
        let mut hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        let receipt = hosts
            .create("alpha", "request", "principal", "tenant", [1; 32])
            .unwrap();
        assert_eq!(
            hosts
                .create("alpha", "request", "principal", "tenant", [1; 32])
                .unwrap(),
            receipt
        );
        assert_eq!(
            hosts
                .create("alpha", "request", "principal", "tenant", [2; 32])
                .unwrap_err(),
            Error::RequestMismatch
        );
        assert_eq!(
            hosts
                .create("beta", "request", "principal", "tenant", [1; 32])
                .unwrap_err(),
            Error::RequestMismatch
        );
        assert_eq!(
            hosts
                .create("alpha", "other", "principal", "tenant", [1; 32])
                .unwrap_err(),
            Error::Constraint
        );
        assert_eq!(
            hosts
                .create("alpha", "request", "other", "tenant", [1; 32])
                .unwrap_err(),
            Error::Constraint
        );
        assert!(
            hosts
                .creation_outcome("other", "tenant", "request")
                .is_none()
        );
        assert!(
            hosts
                .creation_outcome("principal", "other", "request")
                .is_none()
        );
        for name in [
            "default",
            "",
            "UPPER",
            "../escape",
            "with.dot",
            "with space",
            &"a".repeat(64),
        ] {
            assert!(
                matches!(
                    hosts.create(name, "new", "principal", "tenant", [1; 32]),
                    Err(Error::Validation(_))
                ),
                "{name}"
            );
        }
    }
    #[test]
    fn only_named_wrappers_are_hosted_and_incomplete_final_stores_fail_closed() {
        let (_directory, default, path) = fixture();
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        hosts
            .create("alpha", "request", "admin", "tenant", [1; 32])
            .unwrap();
        let root = hosts.root.clone();
        let wrapper = hosts
            .get("alpha")
            .unwrap()
            .directory
            .parent()
            .unwrap()
            .to_path_buf();
        private_directory(&root.join(format!(".creating-{}", "a".repeat(32)))).unwrap();
        let backup = wrapper.join(format!("store.pre-studio-v2-{}", "b".repeat(32)));
        private_directory(&backup).unwrap();
        drop(hosts);
        let hosts = DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        assert_eq!(hosts.list().len(), 2);
        drop(hosts);
        fs::remove_file(wrapper.join("store/CURRENT")).unwrap();
        assert!(DatabaseHosts::open(default, path, Limits::default()).is_err());
        assert!(!wrapper.join("store/CURRENT").exists());
    }
    #[test]
    fn prepublication_failure_stays_unlisted_and_unknown_publication_requires_restart() {
        let (_directory, default, path) = fixture();
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        hosts.fault = Some(CreationFault::BeforeCreate);
        assert_eq!(
            hosts
                .create("unpublished", "first", "admin", "tenant", [1; 32])
                .unwrap_err(),
            Error::StorageUnavailable
        );
        assert!(matches!(hosts.get("unpublished"), Err(Error::NotFound)));
        assert!(hosts.creation_outcome("admin", "tenant", "first").is_none());
        hosts.fault = Some(CreationFault::AfterCreate);
        assert_eq!(
            hosts
                .create("published", "second", "admin", "tenant", [2; 32])
                .unwrap_err(),
            Error::CommitUnknown
        );
        assert_eq!(
            hosts
                .create("third", "third", "admin", "tenant", [3; 32])
                .unwrap_err(),
            Error::CommitUnknown
        );
        drop(hosts);
        let mut hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        let receipt = hosts.creation_outcome("admin", "tenant", "second").unwrap();
        assert!(receipt.durable);
        assert!(hosts.get("published").is_ok());
        assert!(matches!(hosts.get("unpublished"), Err(Error::NotFound)));
        assert_eq!(
            hosts
                .create("published", "second", "admin", "tenant", [2; 32])
                .unwrap(),
            receipt
        );
    }
    #[cfg(unix)]
    #[test]
    fn root_wrapper_store_key_and_current_symlinks_are_rejected() {
        use std::os::unix::fs::symlink;
        for target in ["root", "wrapper", "store", "key", "current"] {
            let (_directory, default, path) = fixture();
            let mut hosts =
                DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
            hosts
                .create("alpha", "request", "admin", "tenant", [1; 32])
                .unwrap();
            let root = hosts.root.clone();
            let wrapper = hosts
                .get("alpha")
                .unwrap()
                .directory
                .parent()
                .unwrap()
                .to_path_buf();
            drop(hosts);
            let original = match target {
                "root" => root.clone(),
                "wrapper" => wrapper.clone(),
                "store" => wrapper.join("store"),
                "key" => wrapper.join("database.key"),
                _ => wrapper.join("store/CURRENT"),
            };
            let moved = original.with_extension("moved");
            fs::rename(&original, &moved).unwrap();
            symlink(&moved, &original).unwrap();
            assert!(
                DatabaseHosts::open(default, path, Limits::default()).is_err(),
                "{target}"
            );
        }
    }
    #[test]
    fn unknown_registry_versions_and_unmarked_wrappers_are_not_silently_initialized() {
        let (_directory, default, path) = fixture();
        let hosts = DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        let root = hosts.root.clone();
        drop(hosts);
        private_directory(&root.join("db-stray")).unwrap();
        assert!(DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).is_err());
        assert!(!root.join("db-stray/store").exists());
        fs::remove_dir(root.join("db-stray")).unwrap();
        fs::write(root.join(HOST_MARKER), b"{\"version\":999}").unwrap();
        assert!(DatabaseHosts::open(default, path, Limits::default()).is_err());
    }

    #[test]
    fn database_limit_includes_the_default_and_survives_restart() {
        let (_directory, default, path) = fixture();
        let mut hosts =
            DatabaseHosts::open(default.clone(), path.clone(), Limits::default()).unwrap();
        for number in 1..MAX_DATABASES {
            hosts
                .create(
                    &format!("database_{number}"),
                    &format!("request-{number}"),
                    "admin",
                    "tenant",
                    [number as u8; 32],
                )
                .unwrap();
        }
        assert_eq!(hosts.list().len(), MAX_DATABASES);
        assert!(matches!(
            hosts.create("overflow", "overflow", "admin", "tenant", [255; 32]),
            Err(Error::ResourceLimit(_))
        ));
        drop(hosts);
        let hosts = DatabaseHosts::open(default, path, Limits::default()).unwrap();
        assert_eq!(hosts.list().len(), MAX_DATABASES);
    }
}
