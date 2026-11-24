//! Versioned, length-bounded external protocol. Effective identities are never client fields.
use crate::*;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
pub const VERSION: u16 = 6;
/// Requests one connection may have in flight. The server stops reading past this many, so a
/// client that writes more before reading replies can stall.
pub const MAX_IN_FLIGHT: usize = 32;
pub const MAX_FRAME: usize = 16 * 1024 * 1024;
/// Transport envelopes have their own bound; typed JSON values still use 1 MiB.
pub fn parse_protocol_json(text: &str) -> Result<serde_json::Value> {
    crate::json::parse_json_bounded(text, MAX_FRAME)
}
/// A value that must not reach logs or panic messages: it prints as `[redacted]`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);
impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub version: u16,
    pub request_id: String,
    pub transaction: Option<u64>,
    /// How long after the server receives the request it may still be started. Past that it
    /// is refused with `Busy` and none of it runs. Work already started is not interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    pub operation: Operation,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Operation {
    /// The first request on a user-access connection, and valid nowhere else.
    Login {
        username: String,
        password: Secret,
    },
    PreviewStorageCleanup {
        connection: String,
    },
    ApplyStorageCleanup {
        preview: StorageCleanupPreview,
        backups_released: bool,
    },
    StorageConnections,
    SaveStorageConnection(StorageConnection),
    ValidateStorageConnection(StorageConnection),
    RemoveStorageConnection {
        name: String,
    },
    BindStorageConnection {
        table: String,
        field: String,
        connection: Option<String>,
    },
    FileAccess {
        table: String,
        key: Key,
        field: String,
    },
    Begin,
    Catalog,
    Capabilities,
    DatabaseList,
    PreviewDatabaseChange {
        name: String,
        action: HierarchyAction,
    },
    ApplyDatabaseChange {
        name: String,
        action: HierarchyAction,
        expected_token: String,
    },
    PreviewNamespaceChange {
        name: String,
        action: HierarchyAction,
    },
    ApplyNamespaceChange {
        name: String,
        action: HierarchyAction,
        expected_token: String,
    },
    DatabaseOutcome {
        id: String,
    },
    DatabaseCreate {
        name: String,
    },
    DatabaseSelect {
        name: String,
    },
    NamespaceList,
    NamespaceCreate {
        name: String,
    },
    NamespaceSelect {
        name: String,
    },
    Expire {
        table: String,
        key: Key,
        ttl_ms: Option<u64>,
    },
    Ttl {
        table: String,
        key: Key,
    },
    AdminCatalog,
    CompileExpression {
        source: String,
        columns: Vec<String>,
    },
    RoleChange(RoleChange),
    EffectiveAccess {
        principal: String,
        tenant: String,
        resource: String,
    },
    CheckPolicy {
        check: PolicyCheck,
    },
    PreviewMigration(SchemaMigration),
    ApplyMigration(SchemaMigration),
    Telemetry,
    GraphCatalog,
    GraphExplore {
        table: String,
        start: Key,
        hops: usize,
        inbound: bool,
    },
    Patch {
        table: String,
        key: Key,
        changes: Row,
    },
    CreateJsonIndex {
        table: String,
        index: JsonPathIndex,
    },
    DropIndex {
        table: String,
        name: String,
    },
    RebuildIndexes {
        table: String,
    },
    RegisterJsonSchema {
        name: String,
        version: u64,
        schema: serde_json::Value,
    },
    MigrateJsonSchema {
        table: String,
        field: String,
        name: String,
        version: u64,
    },
    DropRoutine {
        name: String,
        cascade: bool,
    },
    DropTrigger {
        name: String,
    },
    Sql {
        query: String,
        params: Vec<Value>,
    },
    Get {
        table: String,
        key: Key,
    },
    Scan {
        table: String,
    },
    Insert {
        table: String,
        row: Row,
    },
    Put {
        table: String,
        row: Row,
    },
    Delete {
        table: String,
        key: Key,
    },
    AtomicBatch {
        operations: Vec<Operation>,
    },
    PatchJson {
        table: String,
        key: Key,
        field: String,
        path: String,
        replacement: Option<Value>,
    },
    Range {
        table: String,
        start: Option<Key>,
        end: Option<Key>,
        limit: usize,
    },
    Cas {
        table: String,
        key: Key,
        expected: Option<VersionToken>,
        row: Row,
    },
    Search {
        table: String,
        index: String,
        query: String,
        limit: usize,
    },
    /// Text search with filters, facets, ordering, paging and highlights.
    SearchRequest(crate::SearchRequest),
    /// The most frequent indexed terms that start with a typed prefix.
    SearchSuggest {
        table: String,
        index: String,
        #[serde(default)]
        field: Option<String>,
        prefix: String,
        limit: usize,
    },
    Traverse {
        table: String,
        start: Key,
        hops: usize,
        inbound: bool,
    },
    CreateTable(Table),
    CreateIndex {
        table: String,
        index: OrderedIndex,
    },
    CreateSearchIndex {
        table: String,
        index: SearchIndex,
    },
    ReplaceSearchIndex {
        table: String,
        index: SearchIndex,
    },
    /// Replaces an index's query-time settings without rebuilding its postings.
    UpdateSearchSettings {
        table: String,
        index: String,
        settings: SearchSettings,
    },
    Grant {
        principal: String,
        tenant: String,
        table: String,
        policy: AccessPolicy,
    },
    RegisterRoutine(Routine),
    RegisterTrigger(Trigger),
    Call {
        routine: String,
        args: Vec<Value>,
    },
    Savepoint,
    RollbackTo {
        savepoint: u64,
    },
    Commit,
    Rollback,
    Outcome {
        id: String,
    },
    Status,
    Metrics,
    Checkpoint,
    Backup {
        destination: String,
    },
    RotateKey {
        key_file: String,
    },
    CopyBegin {
        source: String,
        destination: String,
        chunk_rows: usize,
    },
    CopyNext {
        job: u64,
    },
    CopyCancel {
        job: u64,
    },
    Cancel,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub version: u16,
    pub request_id: String,
    pub result: std::result::Result<Output, Error>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Output {
    StorageCleanupPreview(StorageCleanupPreview),
    StorageConnections(Vec<StorageConnection>),
    FileAccess(FileAccess),
    Ok,
    Catalog(Vec<TableInfo>),
    Capabilities(Capabilities),
    Databases(Vec<DatabaseInfo>),
    Namespaces(Vec<String>),
    AdminCatalog(AdminCatalog),
    Definition(serde_json::Value),
    EffectiveAccess(EffectiveAccess),
    PolicyDecision(PolicyDecision),
    MigrationPreview(MigrationPreview),
    HierarchyPreview(HierarchyPreview),
    Telemetry(ResourceSample),
    GraphView(GraphView),
    GraphCatalog(Vec<GraphDefinition>),
    Transaction(u64),
    Savepoint(u64),
    Value(Value),
    Rows {
        columns: Vec<String>,
        rows: Vec<Vec<Value>>,
        affected: u64,
    },
    Record {
        row: Option<Row>,
        version: Option<VersionToken>,
    },
    Records(Vec<Row>),
    Search(Vec<WireSearchHit>),
    SearchResponse(WireSearchResponse),
    Suggestions(Vec<crate::SearchSuggestion>),
    Receipt(CommitReceipt),
    Outcome(Option<CommitReceipt>),
    Status(DatabaseStatus),
    CopyStarted(u64),
    CopyProgress(CopyProgress),
}
/// Public discovery contains only readable columns, never constraints or policy expressions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableInfo {
    #[serde(default = "crate::public_namespace")]
    pub namespace: String,
    pub name: String,
    pub columns: Vec<ColumnInfo>,
    pub primary_key: Vec<String>,
    pub storage: StoragePolicy,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireSearchHit {
    pub key: Key,
    pub row: Row,
    pub score: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireSearchResponseHit {
    pub key: Key,
    pub row: Row,
    pub score: f64,
    #[serde(default)]
    pub highlights: Vec<crate::SearchHighlight>,
    #[serde(default)]
    pub snippets: Vec<crate::SearchSnippet>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireSearchResponse {
    pub hits: Vec<WireSearchResponseHit>,
    /// Matches after filters, before paging.
    pub total: u64,
    pub facets: Vec<crate::FacetResult>,
    #[serde(default)]
    pub stats: Vec<crate::FieldStats>,
}
pub fn read_frame<T: for<'de> Deserialize<'de>>(reader: &mut impl Read) -> std::io::Result<T> {
    let mut length = [0; 4];
    reader.read_exact(&mut length)?;
    let len = u32::from_be_bytes(length) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame length",
        ));
    }
    let mut data = vec![0; len];
    reader.read_exact(&mut data)?;
    decode_payload(&data)
}
/// Decodes one frame's payload. Every reader of protocol frames, the server's included, uses
/// this: a JSON object with a repeated key is refused rather than read as one of its values.
pub fn decode_payload<T: for<'de> Deserialize<'de>>(data: &[u8]) -> std::io::Result<T> {
    crate::json::check_unique_json(data).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid protocol JSON")
    })?;
    serde_json::from_slice(data)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid protocol frame"))
}
pub fn write_frame<T: Serialize>(writer: &mut impl Write, value: &T) -> std::io::Result<()> {
    struct Bounded(Vec<u8>);
    impl Write for Bounded {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if self.0.len().saturating_add(b.len()) > MAX_FRAME + 4 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "frame limit",
                ));
            }
            self.0.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Length prefix and body leave in one write: one TLS record, one packet for small frames.
    let mut bytes = Bounded(vec![0; 4]);
    serde_json::to_writer(&mut bytes, value).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "frame encoding or limit")
    })?;
    let length = (bytes.0.len() - 4) as u32;
    bytes.0[..4].copy_from_slice(&length.to_be_bytes());
    writer.write_all(&bytes.0)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_whose_object_repeats_a_key_is_refused_by_every_reader() {
        let repeated = br#"{"version":6,"version":1,"request_id":"r","transaction":null,"operation":"Status"}"#;
        assert!(decode_payload::<Request>(repeated).is_err());
        let mut framed = (repeated.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(repeated);
        assert!(read_frame::<Request>(&mut std::io::Cursor::new(framed)).is_err());
        let once = br#"{"version":6,"request_id":"r","transaction":null,"operation":"Status"}"#;
        decode_payload::<Request>(once).unwrap();
    }
}
