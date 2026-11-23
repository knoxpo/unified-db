//! Bounded file values and the trusted host's object-storage boundary.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const FILE_URL_SECONDS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileValue {
    Inline(Vec<u8>),
    // Keep rare metadata out of every primitive Value slot; serde remains unchanged.
    Remote(Box<ObjectReference>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectReference {
    pub connection: String,
    pub tenant: String,
    pub key: String,
    pub sha256: [u8; 32],
    pub byte_length: u64,
    pub content_type: String,
}

#[cfg(test)]
mod value_layout_tests {
    use super::*;

    #[test]
    fn remote_file_keeps_values_compact_and_preserves_legacy_serialization() {
        assert!(std::mem::size_of::<crate::Value>() <= 64);
        let expected = serde_json::json!({"File":{"Remote":{
            "connection":"store", "tenant":"tenant", "key":"object",
            "sha256":vec![7u8;32], "byte_length":42, "content_type":"application/octet-stream"
        }}});
        let value: crate::Value = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(serde_json::to_value(&value).unwrap(), expected);
        let mut copy = value.clone();
        if let crate::Value::File(FileValue::Remote(reference)) = &mut copy {
            reference.tenant = "other".into();
        } else {
            panic!("remote file expected");
        }
        assert_ne!(copy, value);
        assert_eq!(serde_json::to_value(&value).unwrap(), expected);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConnection {
    pub name: String,
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub prefix: String,
    pub path_style: bool,
    pub credential_alias: String,
    pub enabled: bool,
}
impl StorageConnection {
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty()
            || self.name.len() > 128
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            || self.bucket.is_empty()
            || self.bucket.len() > 255
            || self.region.is_empty()
            || self.region.len() > 128
            || self.credential_alias.is_empty()
            || self.credential_alias.len() > 128
            || self.prefix.len() > 256
            || self.prefix.contains("..")
            || self.prefix.chars().any(char::is_control)
            || self.endpoint.len() > 2048
            || !(self.endpoint.starts_with("https://")
                || self.endpoint.starts_with("http://127.0.0.1:"))
            || self.endpoint.contains('@')
            || self.endpoint.contains('?')
            || self.endpoint.contains('#')
            || self.endpoint.chars().any(char::is_control)
        {
            return Err(Error::Validation("invalid storage connection".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FileAccess {
    Inline(Vec<u8>),
    SignedUrl { url: String, expires_unix: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageCleanupPreview {
    pub connection: String,
    pub token: [u8; 32],
    pub objects: Vec<String>,
}

/// Implementations must never log credentials or payloads. An uncertain PUT must
/// return UploadUnknown, never a definite abort or an automatically retried PUT.
pub trait ObjectStorage: Send + Sync {
    fn validate(&self, connection: &StorageConnection) -> Result<()>;
    fn put(
        &self,
        connection: &StorageConnection,
        object: &ObjectReference,
        bytes: &[u8],
    ) -> Result<()>;
    fn sign_get(&self, connection: &StorageConnection, object: &ObjectReference) -> Result<String>;
    /// Return at most 1000 keys, or a ResourceLimit error; never truncate a preview.
    fn list(&self, _connection: &StorageConnection, _prefix: &str) -> Result<Vec<String>> {
        Err(Error::Unsupported("storage cleanup".into()))
    }
    fn delete(&self, _connection: &StorageConnection, _key: &str) -> Result<()> {
        Err(Error::Unsupported("storage cleanup".into()))
    }
}
