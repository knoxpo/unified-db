use super::Result;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(super) const MAX_TEXT: usize = 1024 * 1024;

pub(super) struct Config {
    pub path: PathBuf,
    pub values: Value,
    original: Vec<u8>,
    saved: Value,
    pub unknown: bool,
}

fn read(path: &Path) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err("Config must be a regular file, not a symlink".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_TEXT {
        return Err("Config exceeds the 1 MiB editor limit".into());
    }
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> Result<Value> {
    let values = db_core::parse_json(std::str::from_utf8(bytes)?)?;
    if values.as_object().is_none_or(|object| object.is_empty()) {
        return Err("Config must be a nonempty JSON object".into());
    }
    Ok(values)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)?;
        let original = read(&path)?;
        let values = parse(&original)?;
        Ok(Self {
            path,
            saved: values.clone(),
            values,
            original,
            unknown: false,
        })
    }

    pub fn dirty(&self) -> bool {
        self.values != self.saved
    }

    pub fn reload(&mut self) -> Result<()> {
        *self = Self::load(&self.path)?;
        Ok(())
    }

    pub fn save(&mut self) -> Result<()> {
        self.save_with_sync(|parent| File::open(parent)?.sync_all())
    }

    fn save_with_sync(&mut self, sync: impl FnOnce(&Path) -> io::Result<()>) -> Result<()> {
        if self.unknown {
            return Err("Previous save outcome unknown; reload and inspect before retrying".into());
        }
        let mut bytes = serde_json::to_vec_pretty(&self.values)?;
        bytes.push(b'\n');
        parse(&bytes)?;
        let parent = self
            .path
            .parent()
            .ok_or("Config needs a parent directory")?;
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
        if read(&self.path)? != self.original {
            return Err("Config changed outside the UI; reload before saving".into());
        }
        temporary.persist(&self.path)?;
        self.unknown = true;
        sync(parent).map_err(|error| {
            io::Error::new(
                error.kind(),
                "Config save outcome unknown; reload and inspect before retrying",
            )
        })?;
        self.original = bytes;
        self.saved = self.values.clone();
        self.unknown = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (tempfile::TempDir, Config) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.json");
        fs::write(&path, br#"{"address":"localhost:6432","identities":{"abc":{"admin":true}},"large":18446744073709551615}"#).unwrap();
        let config = Config::load(&path).unwrap();
        (directory, config)
    }

    #[test]
    fn save_preserves_nested_values_and_exact_numbers() {
        let (_directory, mut config) = fixture();
        config.values["address"] = json!("localhost:6433");
        config.save().unwrap();
        let restored = Config::load(&config.path).unwrap();
        assert_eq!(restored.values, config.values);
        assert_eq!(restored.values["large"].as_u64(), Some(u64::MAX));
        assert_eq!(restored.values["identities"], json!({"abc":{"admin":true}}));
        assert!(!config.dirty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&config.path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn external_changes_are_not_overwritten_and_failed_reload_preserves_baseline() {
        let (_directory, mut config) = fixture();
        let original = config.original.clone();
        fs::write(&config.path, br#"{"a":1,"a":2}"#).unwrap();
        assert!(config.reload().is_err());
        assert_eq!(config.original, original);
        assert!(config.save().is_err());
        assert_eq!(fs::read(&config.path).unwrap(), br#"{"a":1,"a":2}"#);
        assert_eq!(
            fs::read_dir(config.path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn ambiguous_directory_sync_blocks_saves_until_reload() {
        let (_directory, mut config) = fixture();
        config.values["address"] = json!("changed");
        assert!(
            config
                .save_with_sync(|_| Err(io::Error::other("fault")))
                .is_err()
        );
        assert!(config.unknown);
        assert_eq!(
            Config::load(&config.path).unwrap().values["address"],
            "changed"
        );
        assert!(config.save().is_err());
        config.reload().unwrap();
        assert!(!config.unknown);
        assert!(!config.dirty());
    }

    #[test]
    fn invalid_duplicate_and_oversized_json_are_rejected() {
        let (_directory, config) = fixture();
        for bytes in [b"[]".as_slice(), b"{\"a\":NaN}", b"{\"a\":1,\"a\":2}"] {
            fs::write(&config.path, bytes).unwrap();
            assert!(Config::load(&config.path).is_err());
        }
        fs::write(&config.path, vec![b' '; MAX_TEXT + 1]).unwrap();
        assert!(Config::load(&config.path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_loaded_or_replaced() {
        let (directory, mut config) = fixture();
        let link = directory.path().join("link.json");
        std::os::unix::fs::symlink(&config.path, &link).unwrap();
        assert!(Config::load(&link).is_err());
        let original = fs::read(&config.path).unwrap();
        fs::remove_file(&config.path).unwrap();
        fs::write(directory.path().join("target.json"), &original).unwrap();
        std::os::unix::fs::symlink(directory.path().join("target.json"), &config.path).unwrap();
        assert!(config.save().is_err());
        assert_eq!(
            fs::read(directory.path().join("target.json")).unwrap(),
            original
        );
    }
}
