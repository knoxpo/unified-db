use super::Result;
use db_client::ClientConfig;
use db_server::{Identity, ServerConfig};
use fs2::FileExt;
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use time::{Duration, OffsetDateTime};

pub(super) struct Profile {
    pub root: PathBuf,
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(format!("Expected a regular config file: {}", path.display()).into());
    }
    let mut bytes = String::new();
    File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut bytes)?;
    Ok(serde_json::from_value(db_core::parse_json(&bytes)?)?)
}

impl Profile {
    pub fn at(root: &Path) -> Result<Self> {
        Ok(Self {
            root: std::path::absolute(root)?,
        })
    }
    pub fn client_path(&self) -> PathBuf {
        self.root.join("client.json")
    }
    pub fn server_path(&self) -> PathBuf {
        self.root.join("server.json")
    }
    pub fn client(&self) -> Result<ClientConfig> {
        read_json(&self.client_path())
    }
    pub fn server(&self) -> Result<ServerConfig> {
        read_json(&self.server_path())
    }

    pub fn validate(&self) -> Result<()> {
        if !fs::symlink_metadata(&self.root)?.file_type().is_dir() {
            return Err("Local database home must be a directory, not a symlink".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(&self.root)?.permissions().mode() & 0o077 != 0 {
                return Err(format!(
                    "Local database home must be private: chmod 700 '{}'",
                    self.root.display()
                )
                .into());
            }
        }
        let config = self.server()?;
        let client = self.client()?;
        crate::read_key(&config.key_file)?;
        for path in [
            &config.tls_cert,
            &config.tls_key,
            &config.client_ca,
            &client.ca_cert,
            &client.client_cert,
            &client.client_key,
        ] {
            if !fs::symlink_metadata(path)?.file_type().is_file() {
                return Err("Missing or invalid TLS file".into());
            }
        }
        Ok(())
    }

    pub fn ensure(&self, port: Option<u16>) -> Result<bool> {
        let parent = self
            .root
            .parent()
            .ok_or("Database home needs a parent directory")?;
        fs::create_dir_all(parent)?;
        let name = self
            .root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Database home needs a UTF-8 name")?;
        let lock_path = parent.join(format!(".{name}.init.lock"));
        let lock = super::lock_file(&lock_path)?;
        lock.try_lock_exclusive()
            .map_err(|_| "Another process is initializing this local database")?;
        match fs::symlink_metadata(&self.root) {
            Ok(_) => {
                self.validate().map_err(|error| format!("Existing local database setup is incomplete or invalid; files were preserved: {error}"))?;
                if let Some(port) = port
                    && self
                        .server()?
                        .listen
                        .parse::<std::net::SocketAddr>()?
                        .port()
                        != port
                {
                    return Err("--port selects a new profile's port. Existing profiles keep their saved settings; use another --home or edit the saved configuration".into());
                }
                return Ok(false);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let staging = tempfile::Builder::new()
            .prefix(".unified-db-init-")
            .tempdir_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
        }
        for name in ["certs", "keys", "logs", "backups"] {
            private_directory(&staging.path().join(name))?;
        }
        let mut key = [0; 32];
        getrandom::getrandom(&mut key).map_err(|_| "Encryption-key entropy unavailable")?;
        write(&staging.path().join("keys/database.key"), &key)?;
        let now = OffsetDateTime::now_utc();
        let mut ca = CertificateParams::new(Vec::<String>::new())?;
        ca.distinguished_name
            .push(DnType::CommonName, "Unified DB local CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        ca.not_before = now - Duration::minutes(5);
        ca.not_after = now + Duration::days(365 * 5);
        let ca_key = KeyPair::generate()?;
        let ca_certificate = ca.self_signed(&ca_key)?;
        write(
            &staging.path().join("certs/ca.pem"),
            ca_certificate.pem().as_bytes(),
        )?;
        write(
            &staging.path().join("certs/ca.key"),
            ca_key.serialize_pem().as_bytes(),
        )?;
        let issuer = Issuer::from_params(&ca, &ca_key);
        let mut client_fingerprint = String::new();
        for (name, usage) in [
            ("server", ExtendedKeyUsagePurpose::ServerAuth),
            ("client", ExtendedKeyUsagePurpose::ClientAuth),
        ] {
            let mut params = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()])?;
            params
                .distinguished_name
                .push(DnType::CommonName, format!("Unified DB local {name}"));
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![usage];
            params.not_before = now - Duration::minutes(5);
            params.not_after = now + Duration::days(365);
            let key = KeyPair::generate()?;
            let certificate = params.signed_by(&key, &issuer)?;
            write(
                &staging.path().join(format!("certs/{name}.pem")),
                certificate.pem().as_bytes(),
            )?;
            write(
                &staging.path().join(format!("certs/{name}.key")),
                key.serialize_pem().as_bytes(),
            )?;
            if name == "client" {
                client_fingerprint = db_server::fingerprint(certificate.der().as_ref());
            }
        }
        let address = format!("127.0.0.1:{}", port.unwrap_or(6432));
        let certs = self.root.join("certs");
        let server = ServerConfig {
            listen: address.clone(),
            data_dir: self.root.join("database"),
            key_file: self.root.join("keys/database.key"),
            tls_cert: certs.join("server.pem"),
            tls_key: certs.join("server.key"),
            client_ca: certs.join("ca.pem"),
            identities: BTreeMap::from([(
                client_fingerprint,
                Identity {
                    principal: "local-operator".into(),
                    tenant: "local".into(),
                    admin: true,
                },
            )]),
            max_connections: 64,
            socket_timeout_ms: 30_000,
            max_inflight_bytes: 64 * 1024 * 1024,
            user_access: None,
            request_capacity: None,
            backup_root: Some(self.root.join("backups")),
            limits: db_core::Limits::default(),
        };
        let client = ClientConfig {
            address,
            server_name: "localhost".into(),
            ca_cert: certs.join("ca.pem"),
            client_cert: certs.join("client.pem"),
            client_key: certs.join("client.key"),
            timeout_ms: 30_000,
        };
        write(
            &staging.path().join("server.json"),
            &serde_json::to_vec_pretty(&server)?,
        )?;
        write(
            &staging.path().join("client.json"),
            &serde_json::to_vec_pretty(&client)?,
        )?;
        for name in ["certs", "keys", "logs", "backups"] {
            File::open(staging.path().join(name))?.sync_all()?;
        }
        File::open(staging.path())?.sync_all()?;
        fs::rename(staging.path(), &self.root)?;
        File::open(parent)?.sync_all().map_err(|_| "Initialization outcome unknown after directory sync failure; inspect the existing profile before retrying")?;
        Ok(true)
    }
}

fn private_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path)?;
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = crate::private_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_is_private_idempotent_and_never_replaces_keys() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::at(&directory.path().join("home")).unwrap();
        assert!(profile.ensure(Some(7432)).unwrap());
        profile.validate().unwrap();
        let key = fs::read(profile.root.join("keys/database.key")).unwrap();
        assert_eq!(key.len(), 32);
        assert!(!profile.ensure(None).unwrap());
        assert_eq!(
            fs::read(profile.root.join("keys/database.key")).unwrap(),
            key
        );
        assert_eq!(profile.client().unwrap().address, "127.0.0.1:7432");
        assert!(profile.ensure(Some(8432)).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&profile.root).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(profile.root.join("certs/client.key"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn partial_existing_profile_is_preserved_instead_of_regenerated() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::at(&directory.path().join("home")).unwrap();
        private_directory(&profile.root).unwrap();
        fs::write(profile.root.join("existing-data"), b"preserve").unwrap();
        assert!(profile.ensure(None).is_err());
        assert_eq!(
            fs::read(profile.root.join("existing-data")).unwrap(),
            b"preserve"
        );
        assert!(!profile.root.join("keys").exists());
    }

    #[test]
    fn a_missing_encryption_key_never_triggers_automatic_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let profile = Profile::at(&directory.path().join("home")).unwrap();
        profile.ensure(None).unwrap();
        let config = fs::read(profile.server_path()).unwrap();
        fs::remove_file(profile.root.join("keys/database.key")).unwrap();
        assert!(profile.ensure(None).is_err());
        assert!(!profile.root.join("keys/database.key").exists());
        assert_eq!(fs::read(profile.server_path()).unwrap(), config);
    }
}
