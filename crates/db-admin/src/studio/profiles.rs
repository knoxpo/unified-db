//! Rust-owned connection metadata. Credential files are referenced, never returned as contents.
use db_client::{Client, ClientConfig};
use db_core::wire::{Operation, Output};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_BYTES: usize = 1024 * 1024;
const MAX_PROFILES: usize = 32;

fn database_default() -> String {
    "default".into()
}
fn namespace_default() -> String {
    "public".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    pub id: String,
    pub name: String,
    pub config: ClientConfig,
    #[serde(default = "database_default")]
    pub default_database: String,
    #[serde(default = "namespace_default")]
    pub default_namespace: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u16,
    revision: u64,
    connections: Vec<Profile>,
}

#[derive(Deserialize)]
struct Request {
    request_id: String,
    #[serde(flatten)]
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    List,
    Save {
        profile: Profile,
        revision: u64,
    },
    Remove {
        id: String,
        revision: u64,
    },
    Test {
        profile: Option<Profile>,
        id: Option<String>,
        discover_database: Option<String>,
    },
}

fn bounded_text(value: &str, maximum: usize, label: &str) -> Result<()> {
    if value.trim().is_empty() || value.len() > maximum || value.chars().any(char::is_control) {
        return Err(format!("Invalid {label}").into());
    }
    Ok(())
}

fn profile_id(id: &str) -> Result<String> {
    if id == "default" {
        return Ok(id.into());
    }
    if id.len() != 36
        || !id.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("Connection ID must be a UUID or default".into());
    }
    Ok(id.to_ascii_lowercase())
}

fn credential_path(path: &Path) -> Result<()> {
    let text = path.to_str().ok_or("Credential file paths must be UTF-8")?;
    bounded_text(text, 4096, "credential file path")?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            Err("Credential paths must name regular files, not symlinks or directories".into())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn validate(profile: &Profile) -> Result<()> {
    profile_id(&profile.id)?;
    bounded_text(&profile.name, 128, "connection name")?;
    bounded_text(&profile.config.address, 512, "server address")?;
    bounded_text(&profile.config.server_name, 253, "TLS server name")?;
    if profile.config.address.chars().any(char::is_whitespace)
        || profile.config.server_name.chars().any(char::is_whitespace)
    {
        return Err("Server address and TLS server name cannot contain whitespace".into());
    }
    if !(1..=600_000).contains(&profile.config.timeout_ms) {
        return Err("timeout_ms must be between 1 and 600000".into());
    }
    bounded_text(&profile.default_database, 128, "default database")?;
    bounded_text(&profile.default_namespace, 128, "default namespace")?;
    for path in [
        &profile.config.ca_cert,
        &profile.config.client_cert,
        &profile.config.client_key,
    ] {
        bounded_text(
            path.to_str().ok_or("Credential file paths must be UTF-8")?,
            4096,
            "credential file path",
        )?;
    }
    Ok(())
}

fn normalize(mut profile: Profile) -> Result<Profile> {
    validate(&profile)?;
    profile.id = profile_id(&profile.id)?;
    profile.config.ca_cert = std::path::absolute(&profile.config.ca_cert)?;
    profile.config.client_cert = std::path::absolute(&profile.config.client_cert)?;
    profile.config.client_key = std::path::absolute(&profile.config.client_key)?;
    validate(&profile)?;
    check_credential_files(&profile)?;
    Ok(profile)
}

fn check_credential_files(profile: &Profile) -> Result<()> {
    for path in [
        &profile.config.ca_cert,
        &profile.config.client_cert,
        &profile.config.client_key,
    ] {
        credential_path(path)?;
    }
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err("Connection configuration must be a regular file, not a symlink".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err("Connection configuration exceeds 1 MiB".into());
    }
    Ok(bytes)
}

fn location(default_client: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(default_client)?
        .parent()
        .ok_or("Client configuration needs a parent directory")?
        .join("studio-connections.json"))
}

fn validate_store(store: &Store) -> Result<()> {
    if store.version != 1 {
        return Err("Unsupported Studio connection-store version".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    for profile in &store.connections {
        validate(profile)?;
        if !ids.insert(profile_id(&profile.id)?) {
            return Err("Duplicate connection IDs".into());
        }
    }
    if store.connections.len() + usize::from(!ids.contains("default")) > MAX_PROFILES {
        return Err("Studio supports at most 32 connections, including default".into());
    }
    Ok(())
}

fn load(path: &Path) -> Result<Store> {
    let bytes = match read(path) {
        Ok(bytes) => bytes,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(Store {
                version: 1,
                ..Default::default()
            });
        }
        Err(error) => return Err(error),
    };
    let store = serde_json::from_value(db_core::parse_json(std::str::from_utf8(&bytes)?)?)?;
    validate_store(&store)?;
    Ok(store)
}

fn connections(default_client: &Path, store: &Store) -> Result<Vec<Profile>> {
    let mut profiles = store.connections.clone();
    if !profiles.iter().any(|profile| profile.id == "default") {
        let config = serde_json::from_value(db_core::parse_json(std::str::from_utf8(&read(
            default_client,
        )?)?)?)?;
        let profile = Profile {
            id: "default".into(),
            name: "Default connection".into(),
            config,
            default_database: database_default(),
            default_namespace: namespace_default(),
        };
        validate(&profile)?;
        profiles.insert(0, profile);
    }
    Ok(profiles)
}

fn lock(path: &Path) -> Result<File> {
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.file_type().is_file()
    {
        return Err("Connection-store lock must be a regular file, not a symlink".into());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn write_store(
    path: &Path,
    store: &Store,
    sync: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    validate_store(store)?;
    let mut bytes = serde_json::to_vec_pretty(store)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_BYTES {
        return Err("Connection configuration exceeds 1 MiB".into());
    }
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.file_type().is_file()
    {
        return Err("Connection configuration must be a regular file, not a symlink".into());
    }
    let parent = path
        .parent()
        .ok_or("Connection store needs a parent directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temporary.write_all(&bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    sync(parent).map_err(|error| {
        io::Error::new(
            error.kind(),
            "Connection profile save outcome unknown; reload and inspect before retrying",
        )
    })?;
    Ok(())
}

fn mutate(
    default_client: &Path,
    revision: u64,
    update: impl FnOnce(&mut Vec<Profile>) -> Result<()>,
) -> Result<Json> {
    let path = location(default_client)?;
    let _lock = lock(&path.with_file_name(".studio-connections.lock"))?;
    let mut store = load(&path)?;
    if store.revision != revision {
        return Err("Connection profiles changed; reload before saving".into());
    }
    update(&mut store.connections)?;
    store.revision = store
        .revision
        .checked_add(1)
        .ok_or("Connection revision exhausted")?;
    validate_store(&store)?;
    let profiles = connections(default_client, &store)?;
    write_store(&path, &store, |parent| File::open(parent)?.sync_all())?;
    Ok(json!({"ok":true,"revision":store.revision,"connections":profiles}))
}

fn selected(default_client: &Path, id: &str) -> Result<Profile> {
    let id = profile_id(id)?;
    let store = load(&location(default_client)?)?;
    connections(default_client, &store)?
        .into_iter()
        .find(|profile| profile.id.eq_ignore_ascii_case(&id))
        .ok_or_else(|| "Connection profile not found".into())
}

pub(super) fn resolve(default_client: &Path, id: &str) -> Result<ClientConfig> {
    let profile = selected(default_client, id)?;
    check_credential_files(&profile)?;
    Ok(profile.config)
}
pub(super) fn defaults(default_client: &Path, id: &str) -> Result<(String, String)> {
    let profile = selected(default_client, id)?;
    Ok((profile.default_database, profile.default_namespace))
}

pub(super) fn hosted_test(
    path: &Path,
    profile: Profile,
    discover_database: Option<String>,
) -> Result<Json> {
    handle(
        path,
        Action::Test {
            profile: Some(profile),
            id: None,
            discover_database,
        },
    )
}

fn handle(default_client: &Path, action: Action) -> Result<Json> {
    match action {
        Action::List => {
            let store = load(&location(default_client)?)?;
            Ok(
                json!({"ok":true,"revision":store.revision,"connections":connections(default_client,&store)?}),
            )
        }
        Action::Save { profile, revision } => {
            let profile = normalize(profile)?;
            mutate(default_client, revision, |profiles| {
                profiles.retain(|existing| !existing.id.eq_ignore_ascii_case(&profile.id));
                profiles.push(profile);
                Ok(())
            })
        }
        Action::Remove { id, revision } => {
            let id = profile_id(&id)?;
            if id == "default" {
                return Err("The default connection cannot be removed".into());
            }
            mutate(default_client, revision, |profiles| {
                let before = profiles.len();
                profiles.retain(|profile| !profile.id.eq_ignore_ascii_case(&id));
                if before == profiles.len() {
                    return Err("Connection profile not found".into());
                }
                Ok(())
            })
        }
        Action::Test {
            profile,
            id,
            discover_database,
        } => {
            let profile = match (profile, id) {
                (Some(profile), None) => normalize(profile)?,
                (None, Some(id)) => selected(default_client, &id)?,
                _ => return Err("Test requires exactly one profile or profile ID".into()),
            };
            check_credential_files(&profile)?;
            let mut client = Client::connect(&profile.config)?;
            let Output::Capabilities(capabilities) =
                client.execute(None, db_client::request_id(), Operation::Capabilities)?
            else {
                return Err("Server did not return Studio capabilities".into());
            };
            if capabilities.studio_version != 4 {
                return Err("Connection profiles require Studio server protocol 4".into());
            }
            let Output::Databases(databases) =
                client.execute(None, db_client::request_id(), Operation::DatabaseList)?
            else {
                return Err("Database discovery failed".into());
            };
            let database = if let Some(requested) = discover_database {
                if !databases.iter().any(|d| d.name == requested) {
                    return Err("Selected database is unavailable".into());
                }
                requested
            } else {
                databases
                    .iter()
                    .find(|d| d.name == profile.default_database)
                    .or_else(|| databases.iter().find(|d| d.is_default))
                    .or_else(|| databases.first())
                    .ok_or("No accessible databases")?
                    .name
                    .clone()
            };
            client.execute(
                None,
                db_client::request_id(),
                Operation::DatabaseSelect {
                    name: database.clone(),
                },
            )?;
            let Output::Namespaces(namespaces) =
                client.execute(None, db_client::request_id(), Operation::NamespaceList)?
            else {
                return Err("Namespace discovery failed".into());
            };
            Ok(
                json!({"ok":true,"capabilities":capabilities,"databases":databases,"database":database,"namespaces":namespaces}),
            )
        }
    }
}

pub(super) fn run(default_client: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err("Connection request exceeds 1 MiB".into());
    }
    let value = db_core::parse_json(std::str::from_utf8(&bytes)?)?;
    let id = value
        .get("request_id")
        .and_then(Json::as_str)
        .ok_or("A request_id is required")?
        .to_owned();
    if id.is_empty()
        || id.len() > 128
        || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("Invalid request_id".into());
    }
    let result = serde_json::from_value::<Request>(value)
        .map_err(Into::into)
        .and_then(|request| {
            if request.request_id != id {
                return Err("Invalid request_id".into());
            }
            handle(default_client, request.action)
        });
    let mut response = match result {
        Ok(response) => response,
        Err(error) => json!({"ok":false,"error":error.to_string()}),
    };
    response["request_id"] = json!(id);
    let bytes = serde_json::to_vec(&response)?;
    if bytes.len() > MAX_BYTES {
        return Err("Connection response exceeds 1 MiB".into());
    }
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&bytes)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, Profile) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.json");
        let config = ClientConfig {
            address: "localhost:6432".into(),
            server_name: "localhost".into(),
            ca_cert: dir.path().join("ca.pem"),
            client_cert: dir.path().join("client.pem"),
            client_key: dir.path().join("client.key"),
            timeout_ms: 30_000,
        };
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        fs::write(
            &config.client_key,
            b"-----BEGIN PRIVATE KEY-----\nnever-return-key-material\n",
        )
        .unwrap();
        let profile = Profile {
            id: "00000000-0000-4000-8000-000000000001".into(),
            name: "Development server".into(),
            config,
            default_database: "default".into(),
            default_namespace: "public".into(),
        };
        (dir, path, profile)
    }

    #[test]
    fn legacy_default_is_dynamic_and_missing_context_fields_are_explicit() {
        let (_dir, path, profile) = fixture();
        let listed = handle(&path, Action::List).unwrap();
        assert_eq!(listed["revision"], 0);
        assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
        assert_eq!(listed["connections"][0]["id"], "default");
        assert_eq!(
            defaults(&path, "default").unwrap(),
            ("default".into(), "public".into())
        );
        assert_eq!(resolve(&path, "default").unwrap().address, "localhost:6432");
        assert!(!listed.to_string().contains("never-return-key-material"));
        let mut config = profile.config.clone();
        config.address = "localhost:7432".into();
        fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
        assert_eq!(resolve(&path, "default").unwrap().address, "localhost:7432");
        let decoded: Profile = serde_json::from_value(
            json!({"id":profile.id,"name":profile.name,"config":profile.config}),
        )
        .unwrap();
        assert_eq!(decoded.default_database, "default");
        assert_eq!(decoded.default_namespace, "public");
    }

    #[test]
    fn saves_are_atomic_revision_checked_private_and_removal_only_changes_metadata() {
        let (_dir, path, mut profile) = fixture();
        profile.config.ca_cert = "relative-ca.pem".into();
        let saved = handle(
            &path,
            Action::Save {
                profile: profile.clone(),
                revision: 0,
            },
        )
        .unwrap();
        assert_eq!(saved["revision"], 1);
        let resolved = resolve(&path, &profile.id).unwrap();
        assert_eq!(
            resolved.ca_cert,
            std::path::absolute("relative-ca.pem").unwrap()
        );
        let store_path = location(&path).unwrap();
        let original = fs::read(&store_path).unwrap();
        profile.name = "Edited".into();
        assert!(
            handle(
                &path,
                Action::Save {
                    profile: profile.clone(),
                    revision: 0
                }
            )
            .is_err()
        );
        assert_eq!(fs::read(&store_path).unwrap(), original);
        assert_eq!(
            handle(
                &path,
                Action::Save {
                    profile: profile.clone(),
                    revision: 1
                }
            )
            .unwrap()["revision"],
            2
        );
        let listed = handle(&path, Action::List).unwrap();
        assert_eq!(listed["connections"].as_array().unwrap().len(), 2);
        assert_eq!(selected(&path, &profile.id).unwrap().name, "Edited");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for file in [
                &store_path,
                &store_path.with_file_name(".studio-connections.lock"),
            ] {
                assert_eq!(
                    fs::metadata(file).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        assert!(
            handle(
                &path,
                Action::Remove {
                    id: "default".into(),
                    revision: 2
                }
            )
            .is_err()
        );
        assert_eq!(
            handle(
                &path,
                Action::Remove {
                    id: profile.id,
                    revision: 2
                }
            )
            .unwrap()["revision"],
            3
        );
        assert!(profile.config.client_key.exists());
        assert_eq!(
            handle(&path, Action::List).unwrap()["connections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn saved_default_overrides_legacy_without_removing_or_editing_legacy_file() {
        let (_dir, path, mut profile) = fixture();
        let original = fs::read(&path).unwrap();
        profile.id = "default".into();
        profile.name = "Selected remote".into();
        profile.config.address = "remote.example:7432".into();
        profile.default_database = "analytics".into();
        profile.default_namespace = "reports".into();
        handle(
            &path,
            Action::Save {
                profile,
                revision: 0,
            },
        )
        .unwrap();
        assert_eq!(
            resolve(&path, "default").unwrap().address,
            "remote.example:7432"
        );
        assert_eq!(
            defaults(&path, "default").unwrap(),
            ("analytics".into(), "reports".into())
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            handle(&path, Action::List).unwrap()["connections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn concurrent_editors_cannot_both_publish_the_same_base_revision() {
        let (_dir, path, profile) = fixture();
        let editors: Vec<_> = (0..4)
            .map(|i| {
                let path = path.clone();
                let mut profile = profile.clone();
                profile.name = format!("Editor {i}");
                std::thread::spawn(move || {
                    handle(
                        &path,
                        Action::Save {
                            profile,
                            revision: 0,
                        },
                    )
                    .is_ok()
                })
            })
            .collect();
        assert_eq!(
            editors
                .into_iter()
                .map(|editor| editor.join().unwrap())
                .filter(|saved| *saved)
                .count(),
            1
        );
        assert_eq!(load(&location(&path).unwrap()).unwrap().revision, 1);
    }

    #[test]
    fn testing_an_invalid_unsaved_connection_does_not_persist_or_expose_credentials() {
        let (_dir, path, profile) = fixture();
        let error = handle(
            &path,
            Action::Test {
                profile: Some(profile),
                id: None,
                discover_database: None,
            },
        )
        .unwrap_err();
        assert!(!error.to_string().contains("never-return-key-material"));
        assert!(!location(&path).unwrap().exists());
        assert_eq!(handle(&path, Action::List).unwrap()["revision"], 0);
    }

    #[test]
    fn validation_rejects_invalid_identifiers_contexts_paths_names_and_timeouts() {
        let (dir, _path, profile) = fixture();
        let mut invalid = Vec::new();
        let mut p = profile.clone();
        p.id = "not-a-uuid".into();
        invalid.push(p);
        let mut p = profile.clone();
        p.name = "x".repeat(129);
        invalid.push(p);
        let mut p = profile.clone();
        p.default_database.clear();
        invalid.push(p);
        let mut p = profile.clone();
        p.default_namespace = "bad\nnamespace".into();
        invalid.push(p);
        let mut p = profile.clone();
        p.config.address = "local host:6432".into();
        invalid.push(p);
        let mut p = profile.clone();
        p.config.timeout_ms = 0;
        invalid.push(p);
        let mut p = profile.clone();
        p.config.timeout_ms = 600_001;
        invalid.push(p);
        let mut p = profile.clone();
        p.config.client_key = PathBuf::new();
        invalid.push(p);
        let mut p = profile.clone();
        p.config.client_key = "x".repeat(4097).into();
        invalid.push(p);
        let mut p = profile;
        p.config.client_key = dir.path().to_path_buf();
        invalid.push(p);
        for profile in invalid {
            assert!(normalize(profile).is_err());
        }
    }

    #[test]
    fn store_rejects_duplicate_ids_profile_overflow_versions_and_oversized_files() {
        let (_dir, path, profile) = fixture();
        let store_path = location(&path).unwrap();
        let duplicate = Store {
            version: 1,
            revision: 0,
            connections: vec![profile.clone(), profile.clone()],
        };
        assert!(validate_store(&duplicate).is_err());
        let profiles = (0..32)
            .map(|id| Profile {
                id: format!("00000000-0000-4000-8000-{id:012x}"),
                ..profile.clone()
            })
            .collect();
        assert!(
            validate_store(&Store {
                version: 1,
                revision: 0,
                connections: profiles
            })
            .is_err()
        );
        let mut profiles: Vec<_> = (0..31)
            .map(|id| Profile {
                id: format!("00000000-0000-4000-8000-{id:012x}"),
                ..profile.clone()
            })
            .collect();
        assert!(
            validate_store(&Store {
                version: 1,
                revision: 0,
                connections: profiles.clone()
            })
            .is_ok()
        );
        profiles.push(Profile {
            id: "default".into(),
            ..profile
        });
        assert!(
            validate_store(&Store {
                version: 1,
                revision: 0,
                connections: profiles
            })
            .is_ok()
        );
        fs::write(
            &store_path,
            br#"{"version":2,"revision":0,"connections":[]}"#,
        )
        .unwrap();
        assert!(load(&store_path).is_err());
        fs::write(&store_path, vec![b' '; MAX_BYTES + 1]).unwrap();
        assert!(load(&store_path).is_err());
        fs::write(
            &store_path,
            br#"{"version":1,"version":1,"revision":0,"connections":[]}"#,
        )
        .unwrap();
        assert!(load(&store_path).is_err());
    }

    #[test]
    fn unknown_directory_sync_requires_reconciliation_instead_of_replaying_old_revision() {
        let (_dir, path, profile) = fixture();
        let store_path = location(&path).unwrap();
        let store = Store {
            version: 1,
            revision: 1,
            connections: vec![profile.clone()],
        };
        let error =
            write_store(&store_path, &store, |_| Err(io::Error::other("fault"))).unwrap_err();
        assert!(error.to_string().contains("outcome unknown"));
        assert_eq!(load(&store_path).unwrap().revision, 1);
        assert!(
            handle(
                &path,
                Action::Save {
                    profile,
                    revision: 0
                }
            )
            .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_store_lock_legacy_config_and_credential_files_are_rejected() {
        use std::os::unix::fs::symlink;
        let (dir, path, profile) = fixture();
        let target = dir.path().join("target.json");
        fs::write(&target, b"{}").unwrap();
        let store_path = location(&path).unwrap();
        symlink(&target, &store_path).unwrap();
        assert!(load(&store_path).is_err());
        fs::remove_file(&store_path).unwrap();
        let lock_path = store_path.with_file_name(".studio-connections.lock");
        symlink(&target, &lock_path).unwrap();
        assert!(
            handle(
                &path,
                Action::Save {
                    profile: profile.clone(),
                    revision: 0
                }
            )
            .is_err()
        );
        fs::remove_file(&lock_path).unwrap();
        let alias = dir.path().join("alias.json");
        symlink(&path, &alias).unwrap();
        assert!(handle(&alias, Action::List).is_err());
        let key_alias = dir.path().join("key-link");
        symlink(&profile.config.client_key, &key_alias).unwrap();
        let mut profile = profile;
        profile.config.client_key = key_alias;
        assert!(normalize(profile).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"{}");
    }
}
