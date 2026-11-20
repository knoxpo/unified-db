//! S3 transport. Credentials are host environment aliases, never catalog values.
use aws_sdk_s3::{
    Client,
    config::{Credentials, Region, retry::RetryConfig, timeout::TimeoutConfig},
    presigning::PresigningConfig,
    primitives::ByteStream,
};
use db_core::{Error, ObjectReference, ObjectStorage, Result, StorageConnection};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

pub(crate) struct S3Storage {
    runtime: tokio::runtime::Runtime,
    credentials: BTreeMap<String, Credentials>,
    clients: Mutex<BTreeMap<String, Client>>,
}
impl S3Storage {
    pub(crate) fn new() -> std::io::Result<Self> {
        // Only explicitly named UNIFIED_DB_S3_<ALIAS>_* variables are credentials.
        let mut credentials = BTreeMap::new();
        for (name, value) in std::env::vars() {
            if let Some(alias) = name
                .strip_prefix("UNIFIED_DB_S3_")
                .and_then(|s| s.strip_suffix("_ACCESS_KEY_ID"))
                && let Ok(secret) =
                    std::env::var(format!("UNIFIED_DB_S3_{alias}_SECRET_ACCESS_KEY"))
            {
                let token = std::env::var(format!("UNIFIED_DB_S3_{alias}_SESSION_TOKEN")).ok();
                credentials.insert(
                    alias.into(),
                    Credentials::new(value, secret, token, None, "unified-db-host"),
                );
            }
        }
        Ok(Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
            credentials,
            clients: Mutex::new(BTreeMap::new()),
        })
    }
    fn client(&self, connection: &StorageConnection) -> Result<Client> {
        connection.validate()?;
        let key = serde_json::to_string(connection).map_err(|_| Error::StorageUnavailable)?;
        let mut clients = self.clients.lock().map_err(|_| Error::StorageUnavailable)?;
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        if clients.len() >= 1024 {
            clients.clear();
        }
        let credentials = self
            .credentials
            .get(&connection.credential_alias)
            .ok_or(Error::Denied)?
            .clone();
        let _entered = self.runtime.enter();
        let config = aws_sdk_s3::config::Builder::new()
            .behavior_version_latest()
            .region(Region::new(connection.region.clone()))
            .credentials_provider(credentials)
            .endpoint_url(&connection.endpoint)
            .force_path_style(connection.path_style)
            .retry_config(RetryConfig::disabled())
            .timeout_config(
                TimeoutConfig::builder()
                    .operation_timeout(Duration::from_secs(20))
                    .build(),
            )
            .build();
        let client = Client::from_conf(config);
        clients.insert(key, client.clone());
        Ok(client)
    }
}
impl ObjectStorage for S3Storage {
    fn validate(&self, connection: &StorageConnection) -> Result<()> {
        let client = self.client(connection)?;
        self.runtime
            .block_on(client.head_bucket().bucket(&connection.bucket).send())
            .map(|_| ())
            .map_err(|_| Error::StorageUnavailable)
    }
    fn put(
        &self,
        connection: &StorageConnection,
        object: &ObjectReference,
        bytes: &[u8],
    ) -> Result<()> {
        let client = self.client(connection)?;
        let response = self.runtime.block_on(
            client
                .put_object()
                .bucket(&connection.bucket)
                .key(&object.key)
                .if_none_match("*")
                .content_type(&object.content_type)
                .metadata(
                    "sha256",
                    object
                        .sha256
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                )
                .body(ByteStream::from(bytes.to_vec()))
                .send(),
        );
        match response {
            Ok(_) => Ok(()),
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|response| response.status().as_u16() < 500) =>
            {
                Err(Error::StorageUnavailable)
            }
            Err(_) => Err(Error::UploadUnknown),
        }
    }
    fn sign_get(&self, connection: &StorageConnection, object: &ObjectReference) -> Result<String> {
        let client = self.client(connection)?;
        let config = PresigningConfig::expires_in(Duration::from_secs(db_core::FILE_URL_SECONDS))
            .map_err(|_| Error::StorageUnavailable)?;
        self.runtime
            .block_on(
                client
                    .get_object()
                    .bucket(&connection.bucket)
                    .key(&object.key)
                    .presigned(config),
            )
            .map(|request| request.uri().to_string())
            .map_err(|_| Error::StorageUnavailable)
    }
    fn list(&self, connection: &StorageConnection, prefix: &str) -> Result<Vec<String>> {
        let client = self.client(connection)?;
        let result = self
            .runtime
            .block_on(
                client
                    .list_objects_v2()
                    .bucket(&connection.bucket)
                    .prefix(prefix)
                    .max_keys(1000)
                    .send(),
            )
            .map_err(|_| Error::StorageUnavailable)?;
        if result.is_truncated() == Some(true) {
            return Err(Error::ResourceLimit(
                "cleanup listing exceeds 1000 objects".into(),
            ));
        }
        result
            .contents()
            .iter()
            .map(|object| {
                object
                    .key()
                    .map(str::to_owned)
                    .ok_or(Error::StorageUnavailable)
            })
            .collect()
    }
    fn delete(&self, connection: &StorageConnection, key: &str) -> Result<()> {
        let client = self.client(connection)?;
        match self.runtime.block_on(
            client
                .delete_object()
                .bucket(&connection.bucket)
                .key(key)
                .send(),
        ) {
            Ok(_) => Ok(()),
            Err(error)
                if error
                    .raw_response()
                    .is_some_and(|response| response.status().as_u16() < 500) =>
            {
                Err(Error::StorageUnavailable)
            }
            Err(_) => Err(Error::UploadUnknown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    fn storage() -> S3Storage {
        let mut storage = S3Storage::new().unwrap();
        storage.credentials.insert(
            "TEST".into(),
            Credentials::new("test-key", "test-secret", None, None, "test"),
        );
        storage
    }
    fn connection(endpoint: String) -> StorageConnection {
        StorageConnection {
            name: "test".into(),
            endpoint,
            bucket: "private".into(),
            region: "us-east-1".into(),
            prefix: "db".into(),
            path_style: true,
            credential_alias: "TEST".into(),
            enabled: true,
        }
    }
    fn object() -> ObjectReference {
        ObjectReference {
            connection: "test".into(),
            tenant: "tenant".into(),
            key: "db/object".into(),
            sha256: [1; 32],
            byte_length: 4,
            content_type: "application/octet-stream".into(),
        }
    }
    fn endpoint(responses: Vec<Option<&'static str>>) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0; 4096];
                loop {
                    let n = stream.read(&mut buffer).unwrap();
                    if n == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..n]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length: ")
                                    .and_then(|n| n.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break;
                        }
                    }
                    assert!(bytes.len() < 65536);
                }
                requests.push(String::from_utf8_lossy(&bytes).to_string());
                if let Some(body) = response {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/xml\r\n\r\n{body}", body.len()).unwrap();
                }
            }
            requests
        });
        (url, thread)
    }
    #[test]
    fn s3_requests_are_signed_conditional_bounded_and_do_not_publish_credentials() {
        let (url, thread) = endpoint(vec![
            Some(""),
            Some(""),
            Some(
                "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>db/object</Key></Contents></ListBucketResult>",
            ),
            Some(""),
        ]);
        let connection = connection(url);
        let storage = storage();
        storage.validate(&connection).unwrap();
        storage.put(&connection, &object(), b"data").unwrap();
        let signed = storage.sign_get(&connection, &object()).unwrap();
        assert!(signed.contains("X-Amz-Expires=300"));
        assert!(!signed.contains("test-secret"));
        assert_eq!(storage.list(&connection, "db/").unwrap(), vec!["db/object"]);
        storage.delete(&connection, "db/object").unwrap();
        let requests = thread.join().unwrap();
        assert!(requests[0].starts_with("HEAD /private"));
        assert!(requests[1].starts_with("PUT /private/db/object"));
        assert!(requests[1].to_lowercase().contains("if-none-match: *"));
        assert!(requests[1].contains("AWS4-HMAC-SHA256"));
        assert!(requests[3].starts_with("DELETE /private/db/object"));
        assert!(
            !serde_json::to_string(&connection)
                .unwrap()
                .contains("test-secret")
        );
    }
    #[test]
    fn a_lost_put_response_is_unknown_and_not_retried() {
        let (url, thread) = endpoint(vec![None]);
        assert_eq!(
            storage().put(&connection(url), &object(), b"data"),
            Err(Error::UploadUnknown)
        );
        assert_eq!(thread.join().unwrap().len(), 1);
    }
}
